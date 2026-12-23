//! The SSH bridge: a model that works elsewhere (a cloud environment on the server) runs
//! commands on hosts only this computer reaches, through this computer's own `ssh` with its
//! config, keys and network. The person opens it, sees everything that goes through it, and
//! ends one command, the bridge of one chat, or all of it. Nothing runs while it is closed,
//! and it is closed whenever the app starts.

use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::protocol::BridgePolicy;
use crate::tools::code::{middle_out, valid_prefix};
use crate::tools::{ToolOutput, wsl::quiet};

/// Commands the log keeps, and how much of each one's output.
const KEPT_ENTRIES: usize = 200;
const KEPT_OUTPUT: usize = 60_000;
/// What the model gets of an output at most (its beginning and its end).
const MAX_OUTPUT_CHARS: usize = 30_000;
/// Output kept while a command runs, and how much of it is passed on live.
const MAX_BYTES: usize = 600_000;
const MAX_LIVE_BYTES: usize = 200_000;
const DEFAULT_TIMEOUT: u64 = 120;

/// How one thing that went through the bridge stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// the person is asked
    Asking,
    Running,
    /// it ended, with this exit code (255: often ssh's own, the connection failed)
    Exited(i32),
    Failed,
    TimedOut,
    Declined,
    /// ended here, or its answer was stopped
    Ended,
}

impl Status {
    pub fn active(self) -> bool {
        matches!(self, Status::Asking | Status::Running)
    }
}

/// One command (or request) that came through the bridge.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: String,
    pub chat: String,
    /// `user@host:port`; empty: about this computer itself (its list of hosts)
    pub host: String,
    pub command: String,
    /// what the command got as its input
    pub stdin: String,
    pub started: SystemTime,
    pub took: Option<Duration>,
    pub status: Status,
    pub output: String,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    open: bool,
    entries: VecDeque<Entry>,
    /// chats whose bridge the person ended
    ended: HashSet<String>,
}

/// The bridge of this computer.
#[derive(Default)]
pub struct SshBridge {
    state: Mutex<State>,
}

/// Where a command goes.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    /// `host` or `user@host`, as ssh takes it
    pub host: String,
    pub port: Option<u16>,
}

impl Target {
    /// Reads `host` and `port` of a call. A host is only ever a name: nothing ssh could take
    /// for an option.
    pub fn of(input: &Value) -> Result<Target, String> {
        let host = input["host"].as_str().unwrap_or_default().trim();
        let (user, name) = host.rsplit_once('@').map_or((None, host), |(u, n)| (Some(u), n));
        let plain = |s: &str, more: &str| !s.is_empty() && !s.starts_with('-') && s.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c));
        if host.len() > 300 || !plain(name, "._-:%") || user.is_some_and(|u| !plain(u, "._-")) {
            return Err("Give `host` as a host name, an address or an alias of the ssh config, optionally with user@ before it.".into());
        }
        let port = match &input["port"] {
            Value::Null => None,
            v => Some(v.as_u64().and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).ok_or("`port` is a number from 1 to 65535.")?),
        };
        Ok(Target { host: host.to_string(), port })
    }

    pub fn label(&self) -> String {
        match self.port {
            Some(p) => format!("{}:{p}", self.host),
            None => self.host.clone(),
        }
    }
}

impl SshBridge {
    pub fn is_open(&self) -> bool {
        self.lock().open
    }

    /// Lets commands through (again, also for chats whose bridge was ended).
    pub fn open(&self) {
        let mut s = self.lock();
        s.open = true;
        s.ended.clear();
    }

    /// Ends everything that runs and lets nothing more through.
    pub fn close(&self) {
        let mut s = self.lock();
        s.open = false;
        s.entries.iter().filter(|e| e.status.active()).for_each(|e| e.cancel.store(true, Ordering::SeqCst));
    }

    /// Ends the bridge of one chat: what it runs, and whatever it asks for from now on.
    pub fn end_chat(&self, chat: &str) {
        let mut s = self.lock();
        s.ended.insert(chat.to_string());
        s.entries.iter().filter(|e| e.chat == chat && e.status.active()).for_each(|e| e.cancel.store(true, Ordering::SeqCst));
    }

    /// Lets a chat whose bridge was ended use it again.
    pub fn allow_chat(&self, chat: &str) {
        self.lock().ended.remove(chat);
    }

    /// Ends one command.
    pub fn end(&self, id: &str) {
        self.lock().entries.iter().filter(|e| e.id == id).for_each(|e| e.cancel.store(true, Ordering::SeqCst));
    }

    /// Shows the log (newest first) and the chats whose bridge was ended to `f`. Don't call
    /// the bridge from within it.
    pub fn read<T>(&self, f: impl FnOnce(&VecDeque<Entry>, &HashSet<String>) -> T) -> T {
        let s = self.lock();
        f(&s.entries, &s.ended)
    }

    /// How many commands run (or wait for the person) now.
    pub fn active(&self) -> usize {
        self.lock().entries.iter().filter(|e| e.status.active()).count()
    }

    /// Forgets what has ended.
    pub fn clear_log(&self) {
        self.lock().entries.retain(|e| e.status.active());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("ssh bridge")
    }

    /// Notes a request; refused when the bridge is closed (altogether or for the chat).
    /// The flag it gives back is set when the person ends it.
    pub fn begin(&self, id: &str, chat: &str, host: &str, command: &str, stdin: &str) -> Result<Arc<AtomicBool>, ToolOutput> {
        let mut s = self.lock();
        if !s.open {
            return Err(ToolOutput::denied(
                "The SSH bridge is closed on the user's computer. Don't retry: if you need it, ask the user to open it in Agora Desktop (This computer → SSH bridge).",
            ));
        }
        if s.ended.contains(chat) {
            return Err(ToolOutput::denied(
                "The user ended the SSH bridge for this chat. Don't retry and don't look for a way around it: ask them how to go on.",
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        s.entries.push_front(Entry {
            id: id.into(),
            chat: chat.into(),
            host: host.into(),
            command: command.into(),
            stdin: stdin.into(),
            started: SystemTime::now(),
            took: None,
            status: Status::Asking,
            output: String::new(),
            cancel: cancel.clone(),
        });
        // (what still runs stays in the log however long it is)
        while s.entries.len() > KEPT_ENTRIES
            && let Some(at) = s.entries.iter().rposition(|e| !e.status.active())
        {
            s.entries.remove(at);
        }
        Ok(cancel)
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Entry)) {
        if let Some(e) = self.lock().entries.iter_mut().find(|e| e.id == id) {
            f(e);
        }
    }

    /// The person said yes (or needn't be asked).
    pub fn running(&self, id: &str) {
        self.change(id, |e| {
            e.status = Status::Running;
            // (the time it took is the command's, not the person's)
            e.started = SystemTime::now();
        });
    }

    pub fn append(&self, id: &str, text: &str) {
        self.change(id, |e| {
            e.output.push_str(text);
            if e.output.len() > KEPT_OUTPUT {
                let mut cut = e.output.len() - KEPT_OUTPUT * 3 / 4;
                while !e.output.is_char_boundary(cut) {
                    cut += 1;
                }
                e.output.replace_range(..cut, "[… earlier output left out …]\n");
            }
        });
    }

    pub fn finish(&self, id: &str, status: Status) {
        self.change(id, |e| {
            e.status = status;
            e.took = e.started.elapsed().ok();
        });
    }

    /// Runs a command on a host and gives the model its output. `begin` came before.
    pub fn ssh(&self, id: &str, target: &Target, input: &Value, longest: u64, stops: [&AtomicBool; 2], progress: &dyn Fn(&str)) -> ToolOutput {
        // ended while the person was asked: nothing starts
        if stops.iter().any(|s| s.load(Ordering::SeqCst)) {
            self.finish(id, Status::Ended);
            return ToolOutput::denied("Ended by the user before it ran.");
        }
        self.running(id);
        let limit = input["timeoutSecs"].as_u64().unwrap_or(DEFAULT_TIMEOUT).clamp(1, longest.max(5));
        let cmd = ssh_command(target, input["command"].as_str().unwrap_or_default());
        let done = exec(cmd, input["stdin"].as_str(), Duration::from_secs(limit), &stops, &|text| {
            self.append(id, text);
            progress(text);
        });
        let done = match done {
            Ok(d) => d,
            Err(e) => {
                let e = if e.kind() == std::io::ErrorKind::NotFound {
                    "ssh isn't installed on the user's computer (or not on its PATH). Windows has it as the optional feature \"OpenSSH Client\".".to_string()
                } else {
                    format!("ssh can't be started on the user's computer: {e}")
                };
                self.append(id, &e);
                self.finish(id, Status::Failed);
                return ToolOutput::error(e);
            }
        };
        let mut text = middle_out(&done.output, MAX_OUTPUT_CHARS);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        let (status, note, ok) = match done.end {
            End::Stopped => (Status::Ended, "[Ended by the user. The command may go on on the host.]".to_string(), false),
            End::TimedOut => (
                Status::TimedOut,
                format!("[The connection was ended after {limit} seconds; the command may go on on the host. Give a longer timeoutSecs if it needs it.]"),
                false,
            ),
            // ssh's own failure, or a command that exits with 255
            End::Exit(255) => (Status::Exited(255), format!("[exit code 255]{}", hint(&done.output)), true),
            End::Exit(c) => (Status::Exited(c), format!("[exit code {c}]"), true),
            End::Lost => (Status::Failed, "[ssh ended without an exit code.]".to_string(), false),
        };
        self.finish(id, status);
        text.push_str(&note);
        if ok { ToolOutput::ok(text) } else { ToolOutput::error(text) }
    }

    /// What `bridge_hosts` answers: the hosts this computer knows and the policy allows.
    pub fn hosts(&self, id: &str, policy: &BridgePolicy, stops: [&AtomicBool; 2]) -> ToolOutput {
        self.running(id);
        let ssh_dir = home().map(|h| h.join(".ssh"));
        let mut lines: Vec<String> = Vec::new();
        let aliases = ssh_dir.map(|d| config_hosts(&d, &d.join("config"), 0)).unwrap_or_default();
        for h in aliases.iter().filter(|h| policy.host_allowed(h)) {
            if !lines.contains(h) {
                lines.push(h.clone());
            }
        }
        let mut text =
            if lines.is_empty() { "The ssh config has no (allowed) hosts.\n".to_string() } else { format!("Of the ssh config:\n{}\n", lines.join("\n")) };
        let tailnet: Vec<String> = tailscale_hosts(&stops).into_iter().filter(|(name, _)| policy.host_allowed(name)).map(|(_, line)| line).collect();
        if !tailnet.is_empty() {
            text.push_str(&format!("\nMachines of the Tailscale network:\n{}\n", tailnet.join("\n")));
        }
        text.push_str("\nOther hosts this computer reaches work too");
        text.push_str(if policy.hosts.iter().any(|h| !h.trim().is_empty()) { ", as far as the organization allows them." } else { "." });
        self.append(id, &text);
        self.finish(id, Status::Exited(0));
        ToolOutput::ok(text)
    }
}

/// What to do about a connection that failed, for the messages ssh is known for.
fn hint(output: &str) -> &'static str {
    if output.contains("Host key verification failed") {
        " The user's computer doesn't know this host's key, or it changed. Ask the user to connect once themselves with ssh and check the key; don't try to turn the check off."
    } else if output.contains("Permission denied (") {
        " No key of the user's computer was accepted. Nothing can be typed here: a key with a passphrase must be in their SSH agent. Check the user name, or ask them."
    } else {
        ""
    }
}

fn home() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf())
}

/// `ssh` as this computer has it, never asking for anything. The person's config applies,
/// except for what would let the host reach back (agent, forwarded ports) or get in the way.
fn ssh_command(target: &Target, command: &str) -> Command {
    let mut c = quiet(Command::new("ssh"));
    c.arg("-T");
    for option in [
        "BatchMode=yes",
        "ConnectTimeout=20",
        "ForwardAgent=no",
        "ForwardX11=no",
        "ClearAllForwardings=yes",
        "PermitLocalCommand=no",
        "RemoteCommand=none",
        // a master connection in the background would outlive the bridge
        "ControlMaster=no",
        "ControlPath=none",
    ] {
        c.args(["-o", option]);
    }
    if let Some(p) = target.port {
        c.args(["-p", &p.to_string()]);
    }
    c.args(["--", &target.host, command]);
    c
}

enum End {
    Exit(i32),
    TimedOut,
    Stopped,
    Lost,
}

struct Done {
    output: String,
    end: End,
}

/// Runs a program with its output as it comes, until it ends, one of `stops` is set or the
/// time is up.
fn exec(mut cmd: Command, stdin: Option<&str>, limit: Duration, stops: &[&AtomicBool], progress: &dyn Fn(&str)) -> std::io::Result<Done> {
    cmd.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() }).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    if let (Some(text), Some(mut pipe)) = (stdin.map(|s| s.as_bytes().to_vec()), child.stdin.take()) {
        std::thread::spawn(move || {
            let _ = pipe.write_all(&text);
        });
    }
    // (bounded: a command that prints faster than it is read waits)
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let pipes = [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)];
    for mut pipe in pipes.into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let started = Instant::now();
    let mut bytes: Vec<u8> = Vec::new();
    // of `bytes`: passed on so far; of all output: how much that was
    let (mut shown, mut live, mut left_out) = (0usize, 0usize, 0usize);
    let mut told = Instant::now() - Duration::from_secs(1);
    let mut heard = Instant::now();
    let mut exited = None;
    let end = loop {
        let mut over = false;
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                bytes.extend(chunk);
                heard = Instant::now();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => over = true,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if stops.iter().any(|s| s.load(Ordering::SeqCst)) {
            break End::Stopped;
        }
        if started.elapsed() > limit {
            break End::TimedOut;
        }
        // a few times a second, whole characters only
        if over || told.elapsed() > Duration::from_millis(150) {
            let upto = if over { bytes.len() } else { shown + valid_prefix(&bytes[shown..]) };
            if upto > shown && live < MAX_LIVE_BYTES {
                progress(&String::from_utf8_lossy(&bytes[shown..upto]));
                live += upto - shown;
                if live >= MAX_LIVE_BYTES {
                    progress("\n[… more output, not shown …]\n");
                }
                told = Instant::now();
            }
            shown = upto.max(shown);
            // a very long output keeps its beginning and its end
            if bytes.len() > MAX_BYTES && shown > MAX_BYTES / 3 {
                let cut = (bytes.len() - MAX_BYTES).min(shown - MAX_BYTES / 3);
                bytes.drain(MAX_BYTES / 3..MAX_BYTES / 3 + cut);
                shown -= cut;
                left_out += cut;
            }
        }
        if exited.is_none() {
            exited = child.try_wait()?;
        }
        // a program ssh started (a ProxyCommand) may hold the pipes open after its end
        if let Some(status) = exited
            && (over || heard.elapsed() > Duration::from_millis(700))
        {
            break status.code().map_or(End::Lost, End::Exit);
        }
        if over {
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    if exited.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let mut output = String::from_utf8_lossy(&bytes).to_string();
    if left_out > 0 {
        output = format!("[… {left_out} bytes in the middle left out …]\n{output}");
    }
    Ok(Done { output, end })
}

/// The hosts an ssh config names (not its patterns), following `Include`.
fn config_hosts(ssh_dir: &Path, file: &Path, depth: usize) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(text) = std::fs::read_to_string(file) else { return out };
    for line in text.lines() {
        let line = line.trim();
        let Some((key, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else { continue };
        let words = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=').split_whitespace().map(|w| w.trim_matches('"'));
        match key.to_ascii_lowercase().as_str() {
            "host" => out.extend(words.filter(|w| !w.contains(['*', '?', '!'])).map(String::from)),
            "include" if depth < 8 => {
                for w in words {
                    let path = match w.strip_prefix("~/") {
                        Some(rest) => ssh_dir.parent().unwrap_or(ssh_dir).join(rest),
                        None => ssh_dir.join(w),
                    };
                    // patterns only in the file's name, as they are used (`conf.d/*`)
                    let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else { continue };
                    if !name.contains('*') {
                        out.extend(config_hosts(ssh_dir, &path, depth + 1));
                        continue;
                    }
                    let mut files: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
                    files.sort();
                    for f in files.iter().filter(|f| f.file_name().and_then(|n| n.to_str()).is_some_and(|n| crate::protocol::glob(name, n))) {
                        out.extend(config_hosts(ssh_dir, f, depth + 1));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The machines of this computer's tailnet: name, and a line about each. Empty without Tailscale.
fn tailscale_hosts(stops: &[&AtomicBool]) -> Vec<(String, String)> {
    let programs: &[&str] = if cfg!(target_os = "macos") { &["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale"] } else { &["tailscale"] };
    for program in programs {
        let mut cmd = quiet(Command::new(program));
        cmd.args(["status", "--json"]);
        if let Ok(Done { output, end: End::Exit(0) }) = exec(cmd, None, Duration::from_secs(5), stops, &|_| {}) {
            return tailscale_peers(&output);
        }
    }
    vec![]
}

fn tailscale_peers(status: &str) -> Vec<(String, String)> {
    // (a warning on stderr may stand around the JSON)
    let json = status.find('{').zip(status.rfind('}')).map(|(a, b)| &status[a..=b]).unwrap_or_default();
    let v: Value = serde_json::from_str(json).unwrap_or_default();
    let mut out: Vec<(String, String)> = v["Peer"]
        .as_object()
        .into_iter()
        .flat_map(|p| p.values())
        .filter_map(|p| {
            let name = p["DNSName"].as_str().map(|n| n.trim_end_matches('.')).filter(|n| !n.is_empty())?;
            let state = if p["Online"].as_bool() == Some(true) { "online" } else { "offline" };
            Some((name.to_string(), format!("{name}  ({}, {state})", p["OS"].as_str().unwrap_or("unknown"))))
        })
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn targets_are_names_not_options() {
        let t = |v: Value| Target::of(&v);
        assert_eq!(t(json!({ "host": " root@web-1.example.ts.net ", "port": 2222 })).unwrap().label(), "root@web-1.example.ts.net:2222");
        assert_eq!(t(json!({ "host": "fe80::1%eth0" })).unwrap().port, None);
        for bad in ["", "-oProxyCommand=x", "root@-oProxyCommand=x", "-l@host", "a b", "a;b", "a@b@c", "$(x)", "@host", "root@"] {
            assert!(t(json!({ "host": bad })).is_err(), "{bad} was taken");
        }
        assert!(t(json!({ "host": "a", "port": 0 })).is_err());
        assert!(t(json!({ "host": "a", "port": "22" })).is_err());
        let args: Vec<String> =
            ssh_command(&t(json!({ "host": "a", "port": 22 })).unwrap(), "ls -l").get_args().map(|a| a.to_string_lossy().to_string()).collect();
        assert!(args.contains(&"BatchMode=yes".into()) && args.contains(&"ForwardAgent=no".into()));
        assert_eq!(&args[args.len() - 5..], ["-p", "22", "--", "a", "ls -l"]);
    }

    #[test]
    fn closed_ended_and_open_again() {
        let b = SshBridge::default();
        assert_eq!(b.begin("1", "c", "h", "ls", "").unwrap_err().status, "denied");
        b.open();
        let one = b.begin("1", "c", "h", "ls", "").unwrap();
        let two = b.begin("2", "d", "h", "ls", "").unwrap();
        b.end_chat("c");
        assert!(one.load(Ordering::SeqCst) && !two.load(Ordering::SeqCst));
        assert!(b.begin("3", "c", "h", "ls", "").unwrap_err().content.contains("this chat"));
        assert!(b.begin("4", "d", "h", "ls", "").is_ok());
        b.allow_chat("c");
        assert!(b.begin("5", "c", "h", "ls", "").is_ok());
        b.finish("1", Status::Ended);
        b.close();
        assert!(two.load(Ordering::SeqCst));
        assert!(b.begin("6", "d", "h", "ls", "").is_err());
        b.clear_log();
        assert_eq!(b.read(|e, _| e.iter().map(|e| e.id.clone()).collect::<Vec<_>>()), ["5", "4", "2"]);
        // long outputs keep their end
        b.append("2", &"ä".repeat(KEPT_OUTPUT));
        b.append("2", "the end");
        b.read(|e, _| assert!(e.back().unwrap().output.len() < KEPT_OUTPUT && e.back().unwrap().output.ends_with("the end")));
    }

    #[test]
    fn known_hosts_of_the_config_and_the_tailnet() {
        let dir = std::env::temp_dir().join(format!("agora-ssh-config-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        std::fs::write(dir.join("config"), "Include conf.d/*.conf\nHost web db\n  HostName 10.0.0.1\nHost *.internal !x\nhost=\"nas\"\n").unwrap();
        std::fs::write(dir.join("conf.d/a.conf"), "Host extra\n").unwrap();
        std::fs::write(dir.join("conf.d/a.bak"), "Host old\n").unwrap();
        assert_eq!(config_hosts(&dir, &dir.join("config"), 0), ["extra", "web", "db", "nas"]);
        // a file that includes itself ends
        std::fs::write(dir.join("config"), "Include config\nHost a\n").unwrap();
        assert!(config_hosts(&dir, &dir.join("config"), 0).len() < 20);
        let _ = std::fs::remove_dir_all(&dir);
        let peers = tailscale_peers(
            r##"# a warning
{"Peer":{"k1":{"DNSName":"web.t1.ts.net.","OS":"linux","Online":true},"k2":{"DNSName":"","OS":"x"},"k3":{"DNSName":"db.t1.ts.net.","OS":"linux"}}}"##,
        );
        assert_eq!(peers.iter().map(|p| p.1.as_str()).collect::<Vec<_>>(), ["db.t1.ts.net  (linux, offline)", "web.t1.ts.net  (linux, online)"]);
        assert!(tailscale_peers("nothing").is_empty());
    }

    #[cfg(unix)]
    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    #[cfg(unix)]
    #[test]
    fn output_input_time_limit_and_end() {
        let no = AtomicBool::new(false);
        let seen = Mutex::new(String::new());
        let live = |t: &str| seen.lock().unwrap().push_str(t);
        let d = exec(sh("cat; echo oops >&2; exit 3"), Some("grüezi\n"), Duration::from_secs(10), &[&no], &live).unwrap();
        assert!(matches!(d.end, End::Exit(3)));
        assert!(d.output.contains("grüezi\n") && d.output.contains("oops\n"), "{}", d.output);
        assert_eq!(*seen.lock().unwrap(), d.output);
        // a child that keeps the pipes open doesn't keep the call
        let t = Instant::now();
        let d = exec(sh("echo hi; sleep 20 & exit 0"), None, Duration::from_secs(15), &[&no], &|_| {}).unwrap();
        assert!(matches!(d.end, End::Exit(0)) && d.output == "hi\n" && t.elapsed() < Duration::from_secs(5));
        let d = exec(sh("echo start; exec sleep 20"), None, Duration::from_secs(1), &[&no], &|_| {}).unwrap();
        assert!(matches!(d.end, End::TimedOut) && d.output == "start\n");
        // ended by the person, also while it prints without a pause
        let end = Arc::new(AtomicBool::new(false));
        let setter = end.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            setter.store(true, Ordering::SeqCst);
        });
        let live = Mutex::new(0usize);
        let t = Instant::now();
        let d = exec(sh("exec yes"), None, Duration::from_secs(15), &[&no, &end], &|t| *live.lock().unwrap() += t.len()).unwrap();
        assert!(matches!(d.end, End::Stopped) && t.elapsed() < Duration::from_secs(5));
        assert!(d.output.len() < MAX_BYTES * 3, "{}", d.output.len());
    }
}
