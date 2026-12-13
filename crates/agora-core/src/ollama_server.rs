//! Starting the [Ollama](https://ollama.com) of this computer when it isn't running, the way the
//! local model servers are started: `ollama serve` in a process group of its own (no console
//! window on Windows), its output in `<data dir>/logs/ollama.log`.
//!
//! Only an Ollama this app started is ever stopped by it. One that answers already (the tray
//! app, a service, `ollama serve` in a terminal) is used as it runs. One the app started that
//! ends by itself is started once more; ending again within [`RESTART_WINDOW`], it is given up
//! (until Start in the settings).

use std::ffi::OsStr;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::local_servers::{Proc, STOP_GRACE, spawn_detached};
use crate::ollama::Sharing;

/// How often `/api/tags` is asked while Ollama starts.
const POLL: Duration = Duration::from_millis(500);
/// How long a starting Ollama gets to answer.
pub const START_TIMEOUT: Duration = Duration::from_secs(30);
/// An Ollama that ends again this soon after it was restarted isn't started again.
pub const RESTART_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Lines of the log that go with an error.
const TAIL: usize = 15;
/// Lines of the log the settings show.
const LOG_LINES: usize = 200;

/// Where the Ollama of this computer is in its life, as far as this app knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    NotInstalled,
    Stopped,
    Starting,
    Running,
    Failed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::NotInstalled => "not installed",
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Running => "running",
            State::Failed => "failed",
        }
    }
}

/// The Ollama as the settings and `agora-agent` show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub state: State,
    /// started by this app (only then the app stops it)
    pub ours: bool,
    /// the `ollama` program, if one was found
    pub binary: Option<PathBuf>,
    /// why it doesn't run
    pub message: Option<String>,
}

struct Inner {
    state: State,
    proc: Option<Arc<Proc>>,
    binary: Option<PathBuf>,
    message: Option<String>,
    /// when an Ollama of this app that had ended was started again
    last_restart: Option<Instant>,
    /// not started again by itself (until Start by hand)
    gave_up: bool,
}

type Lookup = Box<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Starts and stops the Ollama of this computer. Dropping it stops an Ollama it started.
pub struct Supervisor {
    inner: Mutex<Inner>,
    /// one start at a time
    starting: Mutex<()>,
    log_path: PathBuf,
    timeout: Duration,
    lookup: Lookup,
}

impl Supervisor {
    /// `log_path`: where Ollama's output goes (`<data dir>/logs/ollama.log`).
    pub fn new(log_path: PathBuf) -> Supervisor {
        Supervisor::with(log_path, START_TIMEOUT, Box::new(find_binary))
    }

    fn with(log_path: PathBuf, timeout: Duration, lookup: Lookup) -> Supervisor {
        Supervisor {
            inner: Mutex::new(Inner { state: State::Stopped, proc: None, binary: None, message: None, last_restart: None, gave_up: false }),
            starting: Mutex::new(()),
            log_path,
            timeout,
            lookup,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("ollama")
    }

    /// Makes sure Ollama answers at `sharing.url`: uses one that runs, else starts it if
    /// `sharing.autostart` (and Ollama is on this computer). The error says why it doesn't run.
    pub fn ensure(&self, sharing: &Sharing) -> Result<(), String> {
        self.ensure_with(sharing, sharing.autostart, false)
    }

    /// Starts Ollama by hand (Start in the settings): also when autostart is off or the app gave
    /// it up.
    pub fn start(&self, sharing: &Sharing) -> Result<(), String> {
        {
            let mut g = self.lock();
            g.gave_up = false;
            g.last_restart = None;
        }
        self.ensure_with(sharing, true, true)
    }

    fn ensure_with(&self, sharing: &Sharing, autostart: bool, by_hand: bool) -> Result<(), String> {
        let _one = self.starting.lock().expect("ollama start");
        let base = sharing.base();
        if answers(&base) {
            let mut g = self.lock();
            if g.proc.as_ref().is_some_and(|p| p.exited().is_some()) {
                // ours ended, and another one answers in its place
                g.proc = None;
            }
            g.state = State::Running;
            g.message = None;
            g.gave_up = false;
            return Ok(());
        }
        let not_running = format!("Ollama isn't running at {base}");
        let mut g = self.lock();
        if let Some(p) = g.proc.clone() {
            let Some(status) = p.exited() else {
                g.message = Some(format!("{not_running}: the Ollama this app started doesn't answer"));
                return Err(g.message.clone().unwrap_or_default());
            };
            g.proc = None;
            let ended = format!("Ollama ended ({status})");
            if !by_hand && autostart {
                if g.last_restart.is_some_and(|t| t.elapsed() < RESTART_WINDOW) {
                    let message = with_tail(
                        format!("{ended} again within 5 minutes of its restart, so it isn't started again (Start in the settings tries once more)"),
                        &self.tail(TAIL),
                    );
                    tracing::warn!("{message}");
                    self.note(&format!("[agora] {ended}; given up"));
                    g.state = State::Failed;
                    g.message = Some(message.clone());
                    g.gave_up = true;
                    return Err(message);
                }
                g.last_restart = Some(Instant::now());
                g.gave_up = false;
                self.note(&format!("[agora] {ended}; starting it once more"));
                tracing::warn!("{ended}; starting it once more");
            } else {
                g.state = State::Stopped;
                g.message = Some(with_tail(ended.clone(), &self.tail(TAIL)));
            }
        }
        if g.gave_up && !by_hand {
            return Err(g.message.clone().unwrap_or(not_running));
        }
        let binary = (self.lookup)(&sharing.ollama_path);
        g.binary = binary.clone();
        let Some(binary) = binary else {
            let message = not_installed(&sharing.ollama_path);
            g.state = State::NotInstalled;
            g.message = Some(message.clone());
            return Err(message);
        };
        if !autostart {
            let message = format!("{not_running}: start Ollama, or turn on ollama_autostart");
            g.state = State::Stopped;
            g.message = Some(message.clone());
            return Err(message);
        }
        if !crate::local_servers::loopback(&base) {
            let message = format!("{not_running} (an Ollama on another computer isn't started by this app)");
            g.state = State::Stopped;
            g.message = Some(message.clone());
            return Err(message);
        }
        g.state = State::Starting;
        g.message = None;
        drop(g);
        self.run(&binary, &base)
    }

    /// Runs `ollama serve` and waits until it answers.
    fn run(&self, binary: &Path, base: &str) -> Result<(), String> {
        let fail = |message: String| {
            let message = with_tail(message, &self.tail(TAIL));
            tracing::warn!("{message}");
            let mut g = self.lock();
            g.state = State::Failed;
            g.message = Some(message.clone());
            g.gave_up = true;
            Err(message)
        };
        let Some(host) = ollama_host(base) else { return fail(format!("{base} isn't an address Ollama can listen on")) };
        let log = self
            .log_path
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::OpenOptions::new().create(true).append(true).open(&self.log_path));
        let mut log = match log {
            Ok(l) => l,
            Err(e) => return fail(format!("{} can't be written: {e}", self.log_path.display())),
        };
        let _ = writeln!(log, "[agora] starting {} serve with OLLAMA_HOST={host}", binary.display());
        let (out, err) = match (log.try_clone(), log.try_clone()) {
            (Ok(o), Ok(e)) => (o, e),
            (Err(e), _) | (_, Err(e)) => return fail(format!("{} can't be written: {e}", self.log_path.display())),
        };
        let mut cmd = Command::new(binary);
        cmd.arg("serve").env("OLLAMA_HOST", &host).stdin(Stdio::null()).stdout(Stdio::from(out)).stderr(Stdio::from(err));
        let proc = match spawn_detached(&mut cmd) {
            Ok(child) => Arc::new(Proc::new(child)),
            Err(e) => return fail(format!("{} can't be started: {e}", binary.display())),
        };
        self.lock().proc = Some(proc.clone());
        let started = Instant::now();
        loop {
            if !self.lock().proc.as_ref().is_some_and(|p| Arc::ptr_eq(p, &proc)) {
                // stopped meanwhile
                proc.stop(Duration::ZERO);
                return Err("Ollama was stopped while it started".into());
            }
            if let Some(status) = proc.exited() {
                self.lock().proc = None;
                return fail(format!("Ollama ended while starting ({status})"));
            }
            if answers(base) {
                self.note(&format!("[agora] Ollama answers after {:.1} s", started.elapsed().as_secs_f64()));
                tracing::info!("started Ollama at {base}");
                let mut g = self.lock();
                g.state = State::Running;
                g.message = None;
                return Ok(());
            }
            if started.elapsed() > self.timeout {
                self.lock().proc = None;
                proc.stop(STOP_GRACE);
                return fail(format!("Ollama didn't answer at {base} within {} seconds", self.timeout.as_secs()));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Stops the Ollama this app started; one it didn't start is left alone. Whether there was
    /// one to stop.
    pub fn stop(&self) -> bool {
        let proc = {
            let mut g = self.lock();
            let p = g.proc.take();
            if p.is_some() {
                g.state = State::Stopped;
                g.message = None;
            }
            p
        };
        let Some(proc) = proc else { return false };
        self.note("[agora] stopping Ollama");
        proc.stop(STOP_GRACE);
        true
    }

    pub fn status(&self) -> Status {
        let g = self.lock();
        let mut status = Status { state: g.state, ours: g.proc.is_some(), binary: g.binary.clone(), message: g.message.clone() };
        if let Some(code) = g.proc.as_ref().and_then(|p| p.exited()) {
            status.state = State::Failed;
            status.message = Some(format!("Ollama ended ({code})"));
        }
        status
    }

    /// The last lines of `ollama.log`.
    pub fn log(&self) -> String {
        self.tail(LOG_LINES)
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }

    fn tail(&self, lines: usize) -> String {
        let Ok(mut f) = std::fs::File::open(&self.log_path) else { return String::new() };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let _ = f.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        let text = String::from_utf8_lossy(&buf);
        let all: Vec<&str> = text.lines().collect();
        all[all.len().saturating_sub(lines)..].join("\n")
    }

    /// A line of the app's own in the log.
    fn note(&self, line: &str) {
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(&self.log_path) {
            let _ = writeln!(f, "{line}");
        }
    }

    #[cfg(test)]
    fn pid(&self) -> Option<u32> {
        self.lock().proc.as_ref().map(|p| p.pid)
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn with_tail(message: String, tail: &str) -> String {
    if tail.trim().is_empty() { message } else { format!("{message}\nlast lines of ollama.log:\n{tail}") }
}

/// Whether Ollama answers `/api/tags` at `base`.
pub fn answers(base: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(3))).http_status_as_error(false).build().into();
    agent.get(format!("{base}/api/tags")).call().is_ok_and(|r| r.status().as_u16() == 200)
}

/// `OLLAMA_HOST` for an Ollama that is to listen at `url`: `127.0.0.1:11434`.
pub fn ollama_host(url: &str) -> Option<String> {
    let u = url::Url::parse(&crate::ollama::base(url)).ok()?;
    let host = u.host_str()?;
    let port = u.port_or_known_default()?;
    Some(format!("{host}:{port}"))
}

fn exe_name() -> &'static str {
    if cfg!(windows) { "ollama.exe" } else { "ollama" }
}

/// Where an installed Ollama usually is on this system.
fn usual_places() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        out.push(PathBuf::from(local).join("Programs").join("Ollama").join("ollama.exe"));
    }
    #[cfg(target_os = "macos")]
    out.push("/Applications/Ollama.app/Contents/Resources/ollama".into());
    #[cfg(all(unix, not(target_os = "macos")))]
    out.extend(["/usr/local/bin/ollama".into(), "/usr/bin/ollama".into()]);
    out
}

/// The first of: `configured`, `ollama` in a folder of `path_var`, the `usual` places.
fn find_in(configured: &str, path_var: Option<&OsStr>, usual: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if !configured.trim().is_empty() {
        candidates.push(PathBuf::from(configured.trim()));
    }
    if let Some(p) = path_var {
        candidates.extend(std::env::split_paths(p).filter(|d| !d.as_os_str().is_empty()).map(|d| d.join(exe_name())));
    }
    candidates.extend(usual.iter().cloned());
    candidates.into_iter().find(|p| p.is_file())
}

/// The `ollama` program: `ollama_path`, else on `PATH`, else where installers put it.
pub fn find_binary(configured: &str) -> Option<PathBuf> {
    find_in(configured, std::env::var_os("PATH").as_deref(), &usual_places())
}

/// What is said when no `ollama` program was found.
pub fn not_installed(configured: &str) -> String {
    let mut places = Vec::new();
    if !configured.trim().is_empty() {
        places.push(configured.trim().to_string());
    }
    places.push("PATH".to_string());
    places.extend(usual_places().iter().map(|p| p.display().to_string()));
    format!("Ollama isn't installed (looked in {}). Install it from ollama.com or set ollama_path.", places.join(", "))
}

/// Whether `message` (of [`Supervisor::ensure`]) says Ollama isn't installed: information
/// rather than an error.
pub fn is_not_installed(message: &str) -> bool {
    message.starts_with("Ollama isn't installed")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agora-ollama-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_program_is_looked_for_in_order() {
        let dir = temp("lookup");
        let [configured, on_path, usual] = ["configured", "on-path", "usual"].map(|d| {
            std::fs::create_dir_all(dir.join(d)).unwrap();
            let f = dir.join(d).join(exe_name());
            std::fs::write(&f, "").unwrap();
            f
        });
        let path_var = std::env::join_paths([dir.join("empty"), dir.join("on-path")]).unwrap();
        let usual_list = vec![dir.join("missing").join(exe_name()), usual.clone()];
        let c = configured.display().to_string();
        assert_eq!(find_in(&c, Some(&path_var), &usual_list), Some(configured.clone()));
        // a configured program that isn't there: the next place
        assert_eq!(find_in("/no/such/ollama", Some(&path_var), &usual_list), Some(on_path.clone()));
        assert_eq!(find_in("", Some(&path_var), &usual_list), Some(on_path));
        assert_eq!(find_in("", None, &usual_list), Some(usual));
        assert_eq!(find_in("", None, &[]), None);
        let msg = not_installed("/opt/ollama");
        assert!(msg.starts_with("Ollama isn't installed (looked in /opt/ollama, PATH"), "{msg}");
        assert!(msg.ends_with("Install it from ollama.com or set ollama_path.") && is_not_installed(&msg));
    }

    #[test]
    fn ollama_host_comes_from_the_url() {
        assert_eq!(ollama_host("").as_deref(), Some("127.0.0.1:11434"));
        assert_eq!(ollama_host("http://localhost:11500/v1/").as_deref(), Some("localhost:11500"));
        assert_eq!(ollama_host("127.0.0.1:9000").as_deref(), Some("127.0.0.1:9000"));
        assert_eq!(ollama_host("http://[::1]:11434").as_deref(), Some("[::1]:11434"));
        assert_eq!(ollama_host("http://127.0.0.1").as_deref(), Some("127.0.0.1:80"));
    }

    #[cfg(unix)]
    fn fake_ollama(dir: &Path) -> Option<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        Command::new("python3").arg("--version").output().ok()?;
        let path = dir.join("ollama");
        std::fs::write(
            &path,
            r#"#!/usr/bin/env python3
import http.server, os, socketserver, sys
assert sys.argv[1:] == ["serve"], sys.argv
host, port = os.environ["OLLAMA_HOST"].rsplit(":", 1)
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        ok = self.path == "/api/tags"
        self.send_response(200 if ok else 404); self.send_header("content-type", "application/json"); self.end_headers()
        self.wfile.write(b'{"models":[]}' if ok else b"{}")
    def log_message(self, *a): print("request", self.path, flush=True)
print("fake ollama on", host, port, flush=True)
socketserver.TCPServer.allow_reuse_address = True
socketserver.TCPServer((host, int(port)), H).serve_forever()
"#,
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Some(path)
    }

    #[cfg(unix)]
    fn supervisor(dir: &Path) -> Supervisor {
        // only `ollama_path`: a real Ollama of the computer mustn't be found
        Supervisor::with(dir.join("logs").join("ollama.log"), Duration::from_secs(20), Box::new(|c: &str| Some(PathBuf::from(c)).filter(|p| p.is_file())))
    }

    #[cfg(unix)]
    fn sharing(port: u16, path: &Path) -> Sharing {
        Sharing { url: format!("http://127.0.0.1:{port}"), autostart: true, ollama_path: path.display().to_string(), ..Default::default() }
    }

    #[cfg(unix)]
    fn kill(sup: &Supervisor) {
        crate::local_servers::signal_tree(sup.pid().unwrap(), true);
        let until = Instant::now() + Duration::from_secs(10);
        while sup.status().state != State::Failed && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(unix)]
    #[test]
    fn ollama_is_started_when_needed_and_stopped_when_ours() {
        let dir = temp("life");
        let Some(fake) = fake_ollama(&dir) else { return };
        let [port] = crate::local_servers::tests::free_ports();
        let base = format!("http://127.0.0.1:{port}");

        // not installed: said so, nothing started
        let sup = supervisor(&dir);
        let missing = sharing(port, &dir.join("nowhere").join("ollama"));
        let e = sup.ensure(&missing).unwrap_err();
        assert!(is_not_installed(&e), "{e}");
        assert_eq!(sup.status().state, State::NotInstalled);
        // autostart off, but installed: the hint
        let off = Sharing { autostart: false, ..sharing(port, &fake) };
        assert!(sup.ensure(&off).unwrap_err().ends_with("start Ollama, or turn on ollama_autostart"));
        assert!(!answers(&base));

        // autostart: started, and stopped when the app ends
        sup.ensure(&sharing(port, &fake)).unwrap();
        let st = sup.status();
        assert_eq!((st.state, st.ours), (State::Running, true));
        assert!(answers(&base));
        let log = std::fs::read_to_string(dir.join("logs").join("ollama.log")).unwrap();
        assert!(log.contains(&format!("OLLAMA_HOST=127.0.0.1:{port}")) && log.contains("fake ollama on"), "{log}");
        drop(sup);
        assert!(!answers(&base));

        // one that runs already: used, never stopped
        let mut theirs = Command::new(&fake).arg("serve").env("OLLAMA_HOST", format!("127.0.0.1:{port}")).stdout(Stdio::null()).spawn().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !answers(&base) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        let sup = supervisor(&dir);
        sup.ensure(&sharing(port, &fake)).unwrap();
        let st = sup.status();
        assert_eq!((st.state, st.ours), (State::Running, false));
        assert!(!sup.stop());
        drop(sup);
        assert!(answers(&base), "the person's Ollama was stopped");
        let _ = theirs.kill();
        let _ = theirs.wait();
    }

    #[cfg(unix)]
    #[test]
    fn an_ollama_that_dies_is_restarted_once_then_given_up() {
        let dir = temp("restart");
        let Some(fake) = fake_ollama(&dir) else { return };
        let [port] = crate::local_servers::tests::free_ports();
        let base = format!("http://127.0.0.1:{port}");
        let sup = supervisor(&dir);
        let s = sharing(port, &fake);
        sup.ensure(&s).unwrap();
        let first = sup.pid();
        kill(&sup);
        // the check of the next minute: started once more
        sup.ensure(&s).unwrap();
        assert!(sup.pid().is_some() && sup.pid() != first);
        assert!(answers(&base));
        kill(&sup);
        // ended again soon: given up, not started again
        let e = sup.ensure(&s).unwrap_err();
        assert!(e.contains("again within 5 minutes"), "{e}");
        assert!(sup.ensure(&s).is_err());
        let st = sup.status();
        assert_eq!((st.state, st.ours), (State::Failed, false));
        assert!(!answers(&base));
        // Start by hand tries again
        sup.start(&s).unwrap();
        assert!(answers(&base));
        drop(sup);
        assert!(!answers(&base));
    }
}
