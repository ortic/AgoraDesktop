//! Code development in a dev container. A project folder is mounted at `/workspace` in a
//! container of its own; every file and command tool acts inside it (`docker exec`), so a model
//! sees and changes the project and nothing else on the computer.
//!
//! The container comes from the project's `.devcontainer/devcontainer.json` (`image`,
//! `containerEnv`, `remoteUser`, `postCreateCommand`) or, without one, from the image the
//! organization set as default. Only images the organization allows are started.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::checkpoints::{Before, Checkpoints};
use super::{CallCtx, ToolOutput};
use crate::protocol::CodePolicy;

const MOUNT: &str = "/workspace";
/// Folders never listed or searched.
const SKIPPED: &[&str] = &[".git", "node_modules", "target", "dist", "build", ".venv", "venv", "__pycache__", ".next", ".cache", "vendor"];
const MAX_FILE_BYTES: usize = 2_000_000;
const MAX_OUTPUT_CHARS: usize = 30_000;
/// How long a command is waited for before the model gets its output so far.
const DEFAULT_CHECK_SECS: u64 = 30;
/// The largest image or PDF a model is shown.
const MAX_MEDIA_BYTES: usize = 4_500_000;
/// The project's instructions for models: the first of these at its root.
pub const INSTRUCTION_FILES: &[&str] = &["AGENTS.md", "CLAUDE.md"];
/// Where a project keeps its notes for models between sessions.
pub const MEMORY_FILE: &str = ".agora/memory.md";
const MAX_INSTRUCTION_BYTES: usize = 24_000;
const MAX_MEMORY_BYTES: usize = 8_000;

/// The text of `name` in `folder`, when it is a file that really lies inside the folder (a link
/// out of the project isn't followed) — at most `max` bytes of it.
fn read_inside(folder: &Path, name: &str, max: usize) -> Option<String> {
    let path = folder.join(name).canonicalize().ok()?;
    if !path.starts_with(folder) || !path.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).ok()?.take(max as u64).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// What a project's devcontainer.json asks for (the part this app honours).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DevContainer {
    pub image: Option<String>,
    pub env: Vec<(String, String)>,
    pub user: Option<String>,
    pub post_create: Option<String>,
    /// a `build` section is there: not supported, the image must be named
    pub builds: bool,
}

/// Reads `.devcontainer/devcontainer.json` or `.devcontainer.json` (JSON with comments).
pub fn read_devcontainer(folder: &Path) -> Option<DevContainer> {
    let text = [folder.join(".devcontainer/devcontainer.json"), folder.join(".devcontainer.json")].iter().find_map(|p| std::fs::read_to_string(p).ok())?;
    let v: Value = serde_json::from_str(&strip_json_comments(&text)).ok()?;
    let command = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(a.iter().filter_map(Value::as_str).map(shell_quote).collect::<Vec<_>>().join(" ")),
        _ => None,
    };
    Some(DevContainer {
        image: v["image"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        env: v["containerEnv"].as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect()).unwrap_or_default(),
        user: v["remoteUser"].as_str().or(v["containerUser"].as_str()).map(String::from),
        post_create: command(&v["postCreateCommand"]).filter(|s| !s.trim().is_empty()),
        builds: v["build"].is_object() || v["dockerComposeFile"].is_string() || v["dockerComposeFile"].is_array(),
    })
}

/// Removes `//` and `/* */` comments and trailing commas outside strings.
pub fn strip_json_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = ' ';
                for c in chars.by_ref() {
                    if prev == '*' && c == '/' {
                        break;
                    }
                    prev = c;
                }
            }
            ',' => {
                // a comma before a closing bracket (after whitespace and comments) is dropped
                let rest: String = chars.clone().collect();
                let next = strip_json_comments_peek(&rest);
                if !matches!(next, Some('}') | Some(']')) {
                    out.push(c);
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// The first character of `rest` that isn't whitespace or part of a comment.
fn strip_json_comments_peek(rest: &str) -> Option<char> {
    let mut s = rest.trim_start();
    loop {
        if let Some(r) = s.strip_prefix("//") {
            s = r.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(r) = s.strip_prefix("/*") {
            s = r.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else {
            return s.chars().next();
        }
    }
}

pub fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

/// A project folder and its container.
#[derive(Debug, Clone, PartialEq)]
pub struct Workspace {
    pub folder: PathBuf,
    pub name: String,
    pub image: String,
    pub container: String,
    pub dev: DevContainer,
    /// the user commands run as in the container (`None`: the image's default)
    user: Option<String>,
    /// Linux, and the container's user is root: what it creates in the project is handed to
    /// this user and group of the computer afterwards
    owner: Option<(u32, u32)>,
    started: bool,
    /// where what files held before a model changed them is kept (undo)
    pub checkpoints: Option<PathBuf>,
}

impl Workspace {
    /// Describes the project in `folder` under `policy`; nothing is started yet.
    pub fn open(folder: &Path, policy: &CodePolicy) -> Result<Workspace, String> {
        let folder = folder.canonicalize().map_err(|e| format!("{}: {e}", folder.display()))?;
        if !folder.is_dir() {
            return Err(format!("{} isn't a folder", folder.display()));
        }
        let dev = read_devcontainer(&folder).unwrap_or_default();
        let image = match &dev.image {
            Some(i) => i.clone(),
            None if dev.builds && policy.images.iter().any(|p| !p.trim().is_empty()) => {
                return Err("this project builds its own dev container image; your organization only allows listed images. Name an allowed `image` in devcontainer.json.".into());
            }
            None => policy.default_image.clone(),
        };
        if !policy.image_allowed(&image) {
            return Err(format!("the image {image} isn't among the ones your organization allows for dev containers"));
        }
        let name = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "project".into());
        let digest = Sha256::digest(folder.to_string_lossy().as_bytes());
        let hash: String = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
        let slug: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).take(24).collect();
        Ok(Workspace {
            folder,
            name,
            image,
            container: format!("agora-{}-{hash}", slug.trim_matches('-')),
            user: dev.user.clone(),
            owner: None,
            dev,
            started: false,
            checkpoints: None,
        })
    }

    /// A few lines for the model: what kind of project this is.
    pub fn summary(&self) -> String {
        let marks = [
            ("Cargo.toml", "Rust (Cargo)"),
            ("package.json", "Node.js (package.json)"),
            ("pyproject.toml", "Python (pyproject.toml)"),
            ("requirements.txt", "Python (requirements.txt)"),
            ("go.mod", "Go"),
            ("pom.xml", "Java (Maven)"),
            ("build.gradle", "Java/Kotlin (Gradle)"),
            ("composer.json", "PHP (Composer)"),
            ("Gemfile", "Ruby"),
            ("Makefile", "Makefile"),
            ("Dockerfile", "Dockerfile"),
        ];
        let mut found: Vec<&str> = marks.iter().filter(|(f, _)| self.folder.join(f).exists()).map(|(_, what)| *what).collect();
        if self.folder.join(".git").exists() {
            found.push("a git repository");
        }
        let docs: Vec<&str> = ["README.md", "CONTRIBUTING.md"].into_iter().filter(|f| self.folder.join(f).exists()).collect();
        let mut s = if found.is_empty() { String::new() } else { format!("Found at the root: {}.", found.join(", ")) };
        if !docs.is_empty() {
            s.push_str(&format!(" Read {} first for how the project works.", docs.join(", ")));
        }
        s.trim().to_string()
    }

    /// The instructions for models: the project's (AGENTS.md, else CLAUDE.md) and the person's
    /// own for every project (`personal`, a file of the app).
    pub fn instructions(&self, personal: Option<&Path>) -> Option<String> {
        let mut parts = Vec::new();
        if let Some(text) = personal.and_then(|p| std::fs::read_to_string(p).ok()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
            parts.push(format!(
                "# The user's own instructions (for all their projects)\n\n{}",
                text.chars().take(MAX_INSTRUCTION_BYTES / 3).collect::<String>()
            ));
        }
        if let Some((name, text)) = INSTRUCTION_FILES.iter().find_map(|n| read_inside(&self.folder, n, MAX_INSTRUCTION_BYTES).map(|t| (n, t))) {
            parts.push(format!("# {name} (at the project root)\n\n{text}"));
        }
        (!parts.is_empty()).then(|| parts.join("\n\n"))
    }

    /// The project's notes from earlier sessions.
    pub fn memory(&self) -> Option<String> {
        read_inside(&self.folder, MEMORY_FILE, MAX_MEMORY_BYTES)
    }

    fn kept(&self) -> Option<Checkpoints> {
        self.checkpoints.clone().map(Checkpoints::new)
    }

    /// Keeps what `path` holds now, before the answer `ctx` belongs to changes it.
    fn keep(&self, path: &str, ctx: &CallCtx) {
        let Some(cp) = self.kept().filter(|_| !ctx.message.is_empty()) else { return };
        let script = format!("[ -e \"$1\" ] || exit 4; [ -f \"$1\" ] || exit 5; head -c {} -- \"$1\"", MAX_FILE_BYTES + 1);
        let before = self.sh(&script, &[path], None);
        let before = match &before {
            Ok((_, _, 4)) => Before::Missing,
            Ok((bytes, _, 0)) if bytes.len() <= MAX_FILE_BYTES => Before::Content(bytes),
            _ => Before::Unknown,
        };
        if let Err(e) = cp.record(ctx.chat, ctx.message, path, before) {
            tracing::warn!("the earlier content of {path} couldn't be kept for undo: {e}");
        }
    }

    /// The answers of `chat` that changed files here.
    pub fn changed(&self, chat: &str) -> Vec<super::checkpoints::Changed> {
        self.kept().map(|cp| cp.changed(chat)).unwrap_or_default()
    }

    /// The chat and answer that changed files here last.
    pub fn last_changed(&self) -> Option<(String, String)> {
        self.kept().and_then(|cp| cp.latest())
    }

    /// Puts the files back as they were before the answer `message` (and the later answers of
    /// its chat) changed them. Returns a line per file. The container must be running.
    pub fn undo(&self, chat: &str, message: &str) -> Result<Vec<String>, String> {
        let cp = self.kept().ok_or("Nothing was kept for this project.")?;
        let plan = cp.plan(chat, message);
        if plan.is_empty() {
            return Err("There are no file changes to undo for this answer.".into());
        }
        let mut lines = Vec::new();
        for r in plan {
            match (r.content, r.lost) {
                (Some(bytes), _) => {
                    self.write_bytes(&r.path, &bytes)?;
                    lines.push(format!("Restored {}", r.path));
                }
                (None, false) => {
                    let (_, err, code) = self.sh("rm -f -- \"$1\"", &[&r.path], None)?;
                    if code != 0 {
                        return Err(format!("{}: {}", r.path, clean_error(&err, "can't be removed")));
                    }
                    lines.push(format!("Removed {} (it was new)", r.path));
                }
                (None, true) => lines.push(format!("Left {} as it is (its earlier content wasn't kept)", r.path)),
            }
        }
        cp.forget(chat, message);
        self.fix_owner();
        Ok(lines)
    }

    /// Makes sure the container runs (creates or restarts it). `progress` gets status lines.
    pub fn ensure(&mut self, policy: &CodePolicy, progress: &dyn Fn(&str)) -> Result<(), String> {
        if !policy.image_allowed(&self.image) {
            return Err(format!("the image {} isn't allowed any more", self.image));
        }
        if self.started && self.running()? == Some(true) {
            return Ok(());
        }
        let wanted_network = if policy.network { "on" } else { "off" };
        let existing = docker(&["inspect", "-f", "{{.State.Running}}|{{.Config.Image}}|{{index .Config.Labels \"agora.network\"}}", &self.container]);
        match existing {
            Ok(out) => {
                let mut it = out.trim().split('|');
                let (running, image, network) = (it.next() == Some("true"), it.next().unwrap_or_default(), it.next().unwrap_or_default());
                if image != self.image || network != wanted_network {
                    progress("The container's settings changed: creating it again…\n");
                    docker(&["rm", "-f", &self.container])?;
                    self.create(policy, progress)?;
                } else if !running {
                    progress("Starting the dev container…\n");
                    docker(&["start", &self.container])?;
                }
            }
            Err(e) if e.contains("No such object") || e.contains("no such object") => self.create(policy, progress)?,
            Err(e) => return Err(e),
        }
        self.started = true;
        self.choose_user();
        Ok(())
    }

    fn running(&self) -> Result<Option<bool>, String> {
        match docker(&["inspect", "-f", "{{.State.Running}}", &self.container]) {
            Ok(o) => Ok(Some(o.trim() == "true")),
            Err(e) if e.to_lowercase().contains("no such object") => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn create(&mut self, policy: &CodePolicy, progress: &dyn Fn(&str)) -> Result<(), String> {
        if docker(&["image", "inspect", "-f", "{{.Id}}", &self.image]).is_err() {
            progress(&format!("Pulling {}…\n", self.image));
            docker(&["pull", "-q", &self.image])?;
        }
        progress(&format!("Creating the dev container ({})…\n", self.image));
        let mount = format!("{}:{MOUNT}", super::wsl::mount_source(&self.folder)?);
        let mut args: Vec<String> =
            ["run", "-d", "--name", &self.container, "--label", "agora.desktop=1", "--init", "-v", &mount, "-w", MOUNT].iter().map(|s| s.to_string()).collect();
        args.extend(["--label".to_string(), format!("agora.network={}", if policy.network { "on" } else { "off" })]);
        args.extend(["--label".to_string(), format!("agora.folder={}", self.folder.display())]);
        if !policy.network {
            args.extend(["--network".into(), "none".into()]);
        }
        for (k, v) in &self.dev.env {
            args.extend(["-e".into(), format!("{k}={v}")]);
        }
        args.extend([
            "--entrypoint".into(),
            "sh".into(),
            self.image.clone(),
            "-c".into(),
            "trap 'exit 0' TERM INT; while :; do sleep 3600 & wait $!; done".into(),
        ]);
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        docker(&refs)?;
        self.started = true;
        self.choose_user();
        if let Some(cmd) = self.dev.post_create.clone() {
            progress(&format!("Running the project's setup: {cmd}\n"));
            let out = self.exec(&cmd, Duration::from_secs(900), &AtomicBool::new(false), "setup", progress);
            if out.exit != Some(0) {
                progress(&format!("The setup command ended with {}.\n", out.exit.map_or("no exit code".into(), |c| format!("exit code {c}"))));
            }
        }
        Ok(())
    }

    /// Commands run as the project's `remoteUser`; without one, as the container's user with
    /// this computer's user id when there is one (so files created in the project belong to the
    /// person, not to root), else as the image's default user.
    fn choose_user(&mut self) {
        self.owner = None;
        if self.dev.user.is_some() {
            self.user = self.dev.user.clone();
            return;
        }
        self.user = None;
        // who the project's files belong to: the person here, or their user inside WSL
        let wsl = super::wsl::get();
        let owner = match &wsl {
            Some(w) => super::wsl::owner(w),
            None => host_owner(),
        };
        if let Some((uid, gid)) = owner
            && uid != 0
        {
            if let Ok(out) = docker(&["exec", &self.container, "sh", "-c", &format!("getent passwd {uid} | cut -d: -f1")])
                && !out.trim().is_empty()
            {
                self.user = Some(out.trim().to_string());
            } else if (cfg!(target_os = "linux") || wsl.is_some()) && docker(&["exec", &self.container, "id", "-u"]).is_ok_and(|o| o.trim() == "0") {
                self.owner = Some((uid, gid));
            }
        }
    }

    /// Hands what root created in the project to the person (see `owner`).
    fn fix_owner(&self) {
        if let Some((uid, gid)) = self.owner {
            let _ = self.sh(&format!("find {MOUNT} -xdev -user 0 -exec chown -h {uid}:{gid} {{}} + 2>/dev/null; true"), &[], None);
        }
    }

    fn exec_args(&self, interactive: bool) -> Vec<String> {
        let mut args = vec!["exec".to_string()];
        if interactive {
            args.push("-i".into());
        }
        if let Some(u) = &self.user {
            args.extend(["-u".into(), u.clone()]);
        }
        args.extend(["-w".into(), MOUNT.into(), self.container.clone()]);
        args
    }

    /// Runs `sh -c script` in the container with `stdin`, returns (stdout bytes, stderr, exit).
    fn sh(&self, script: &str, extra: &[&str], stdin: Option<&[u8]>) -> Result<(Vec<u8>, String, i32), String> {
        let mut args = self.exec_args(stdin.is_some());
        args.extend(["sh".into(), "-c".into(), script.into(), "sh".into()]);
        args.extend(extra.iter().map(|s| s.to_string()));
        let mut child = docker_command()
            .args(&args)
            .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("docker can't be started: {e}"))?;
        if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
            let data = data.to_vec();
            std::thread::spawn(move || {
                let _ = pipe.write_all(&data);
            });
        }
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        Ok((out.stdout, String::from_utf8_lossy(&out.stderr).trim().to_string(), out.status.code().unwrap_or(-1)))
    }

    /// Runs a command line (bash where the image has it) and streams its output.
    pub fn exec(&self, command: &str, timeout: Duration, cancel: &AtomicBool, call_id: &str, progress: &dyn Fn(&str)) -> Exec {
        let pid_file = format!("/tmp/.agora-call-{}", call_id.chars().filter(|c| c.is_ascii_alphanumeric()).take(40).collect::<String>());
        // `timeout` (coreutils, busybox) ends the command and its children; its pid lets a
        // cancelled call end it from outside
        let script = format!(
            "echo $$ > {pid_file}; sh=sh; command -v bash >/dev/null 2>&1 && sh='bash -l'; \
             if command -v timeout >/dev/null 2>&1; then exec timeout -k 5 {secs} $sh -c \"$1\"; else exec $sh -c \"$1\"; fi",
            secs = timeout.as_secs().max(1)
        );
        let mut args = self.exec_args(false);
        args.extend(["sh".into(), "-c".into(), script, "sh".into(), command.into()]);
        let mut child = match docker_command().args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => return Exec { output: format!("docker can't be started: {e}"), exit: None, timed_out: false, cancelled: false },
        };
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        for pipe in [child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>), child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>)]
            .into_iter()
            .flatten()
        {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let mut pipe = pipe;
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
        let mut sent = 0usize;
        let (mut timed_out, mut cancelled) = (false, false);
        let stop = |this: &Workspace| {
            let _ = this.sh(&format!("kill -TERM $(cat {pid_file}) 2>/dev/null; sleep 1; kill -KILL $(cat {pid_file}) 2>/dev/null; true"), &[], None);
        };
        loop {
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(chunk) => bytes.extend(chunk),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            // whole characters only, a few times a second
            let upto = valid_prefix(&bytes);
            if upto > sent {
                progress(&String::from_utf8_lossy(&bytes[sent..upto]));
                sent = upto;
            }
            if cancel.load(Ordering::SeqCst) && !cancelled {
                cancelled = true;
                stop(self);
                let _ = child.kill();
            } else if started.elapsed() > timeout + Duration::from_secs(10) && !timed_out {
                // `timeout` in the container should have ended it by now
                timed_out = true;
                stop(self);
                let _ = child.kill();
            }
        }
        let exit = child.wait().ok().and_then(|s| s.code());
        let _ = self.sh(&format!("rm -f {pid_file}"), &[], None);
        // 124: what `timeout` exits with
        if exit == Some(124) && started.elapsed() >= timeout {
            timed_out = true;
        }
        Exec { output: String::from_utf8_lossy(&bytes).to_string(), exit, timed_out, cancelled }
    }

    /// Stops the container (it stays, with what was installed in it).
    pub fn stop(&mut self) -> Result<(), String> {
        self.started = false;
        docker(&["stop", "-t", "2", &self.container]).map(|_| ())
    }

    /// Removes the container; the project folder stays as it is.
    pub fn remove(&mut self) -> Result<(), String> {
        self.started = false;
        docker(&["rm", "-f", &self.container]).map(|_| ())
    }

    // ---- the tools ----

    pub fn run_tool(&self, tool: &str, input: &Value, policy: &CodePolicy, ctx: &CallCtx) -> ToolOutput {
        let text = |key: &str| input[key].as_str().unwrap_or_default();
        if tool == "read_file"
            && let Some(kind) = crate::api::media_type(text("path"))
        {
            return self.read_media(&rel(text("path")), kind);
        }
        let result = match tool {
            "collect_files" => self.collect_files(input),
            "command_output" => match pattern(text("until")) {
                Ok(re) => self.command_output(text("id"), input["waitSecs"].as_u64().unwrap_or(0).min(120), re.as_ref(), ctx),
                Err(e) => Err(e),
            },
            "stop_command" => self.stop_command(text("id")),
            "list_files" => self.list_files(text("path"), input["depth"].as_u64().unwrap_or(2)),
            "read_file" => self.read_file(text("path"), input["offset"].as_u64().unwrap_or(1), input["limit"].as_u64().unwrap_or(800)),
            "write_file" => self.write_file(text("path"), text("content"), ctx),
            "edit_file" => self.edit_file(text("path"), text("old"), text("new"), input["replaceAll"].as_bool().unwrap_or(false), ctx),
            "search_files" => self.search_files(text("pattern"), text("path"), text("glob")),
            "run_command" => {
                let command = text("command").trim();
                if command.is_empty() {
                    return ToolOutput::error("The command is empty.");
                }
                let until = match pattern(text("until")) {
                    Ok(re) => re,
                    Err(e) => return ToolOutput::error(e),
                };
                let limit = input["timeoutSecs"].as_u64().unwrap_or(120).clamp(1, policy.command_timeout_secs.max(5));
                let check_after = input["checkAfterSecs"].as_u64().unwrap_or(DEFAULT_CHECK_SECS).clamp(1, limit);
                return self.run_command(command, limit, check_after, until.as_ref(), input["background"].as_bool().unwrap_or(false), ctx);
            }
            other => Err(format!("Unknown tool {other}.")),
        };
        if matches!(tool, "write_file" | "edit_file") {
            self.fix_owner();
        }
        match result {
            Ok(content) => ToolOutput::ok(content),
            Err(e) => ToolOutput::error(e),
        }
    }

    fn list_files(&self, path: &str, depth: u64) -> Result<String, String> {
        let path = rel(path);
        let depth = depth.clamp(1, 6).to_string();
        let prune = SKIPPED.iter().map(|n| format!("-name {n}")).collect::<Vec<_>>().join(" -o ");
        // directories get a trailing slash; plain `find` where -printf is missing (busybox)
        let script = format!(
            "cd -- \"$1\" || exit 2; (find . -mindepth 1 -maxdepth \"$2\" \\( {prune} \\) -prune -o \\( -type d -printf '%P/\\n' -o -printf '%P\\n' \\) 2>/dev/null \
             || find . -mindepth 1 -maxdepth \"$2\" \\( {prune} \\) -prune -o -print | sed 's|^\\./||') | sort | head -n 1501"
        );
        let (out, err, code) = self.sh(&script, &[&path, &depth], None)?;
        if code == 2 {
            return Err(format!("{path}: {}", if err.is_empty() { "no such folder" } else { &err }));
        }
        let text = String::from_utf8_lossy(&out);
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        if lines.is_empty() {
            return Ok("(empty)".into());
        }
        let mut s = lines.iter().take(1500).copied().collect::<Vec<_>>().join("\n");
        if lines.len() > 1500 {
            s.push_str("\n[More files than shown: list a subfolder or use a smaller depth.]");
        }
        Ok(s)
    }

    fn read_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        let (out, err, code) =
            self.sh(&format!("[ -d \"$1\" ] && {{ echo 'is a folder' >&2; exit 3; }}; head -c {} -- \"$1\"", MAX_FILE_BYTES + 1), &[path], None)?;
        if code != 0 {
            return Err(format!("{path}: {}", clean_error(&err, "can't be read")));
        }
        Ok(out)
    }

    fn read_file(&self, path: &str, offset: u64, limit: u64) -> Result<String, String> {
        let path = rel(path);
        let bytes = self.read_bytes(&path)?;
        if bytes.contains(&0) {
            return Err(format!("{path} is a binary file ({} bytes read)", bytes.len()));
        }
        let too_big = bytes.len() > MAX_FILE_BYTES;
        let text = String::from_utf8_lossy(&bytes);
        let total = text.lines().count();
        let first = offset.max(1) as usize;
        let limit = limit.clamp(1, 4000) as usize;
        let mut out = String::new();
        let mut chars = 0usize;
        let mut last = first.saturating_sub(1);
        for (i, line) in text.lines().enumerate().skip(first - 1).take(limit) {
            let line: String = if line.chars().count() > 2000 { line.chars().take(2000).collect::<String>() + " […]" } else { line.to_string() };
            chars += line.len() + 8;
            if chars > 120_000 {
                break;
            }
            out.push_str(&format!("{:>6}\t{line}\n", i + 1));
            last = i + 1;
        }
        if total == 0 {
            return Ok("(the file is empty)".into());
        }
        if first > total {
            return Err(format!("{path} has {total} lines"));
        }
        if last < total || too_big {
            out.push_str(&format!("[Lines {first}–{last} of {}{total}. Read on with offset {}.]", if too_big { "at least " } else { "" }, last + 1));
        }
        Ok(out)
    }

    fn write_bytes(&self, path: &str, content: &[u8]) -> Result<(), String> {
        let (_, err, code) = self.sh("mkdir -p -- \"$(dirname -- \"$1\")\" && cat > \"$1\"", &[path], Some(content))?;
        if code != 0 {
            return Err(format!("{path}: {}", clean_error(&err, "can't be written")));
        }
        Ok(())
    }

    fn write_file(&self, path: &str, content: &str, ctx: &CallCtx) -> Result<String, String> {
        let path = rel(path);
        if path == "." {
            return Err("Give the file's path.".into());
        }
        self.keep(&path, ctx);
        self.write_bytes(&path, content.as_bytes())?;
        Ok(format!("Wrote {path} ({} lines).", content.lines().count()))
    }

    fn edit_file(&self, path: &str, old: &str, new: &str, all: bool, ctx: &CallCtx) -> Result<String, String> {
        let path = rel(path);
        if old.is_empty() {
            return Err("`old` is empty: give the text to replace (or use write_file for a new file).".into());
        }
        if old == new {
            return Err("`old` and `new` are the same.".into());
        }
        let bytes = self.read_bytes(&path)?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(format!("{path} is too large to edit this way"));
        }
        let text = String::from_utf8(bytes).map_err(|_| format!("{path} isn't a text file (UTF-8)"))?;
        let count = text.matches(old).count();
        match count {
            0 => return Err(format!("`old` wasn't found in {path}. It must match the file exactly, whitespace included: read the file again.")),
            n if n > 1 && !all => return Err(format!("`old` occurs {n} times in {path}. Add surrounding lines to make it unique, or set replaceAll.")),
            _ => {}
        }
        let updated = if all { text.replace(old, new) } else { text.replacen(old, new, 1) };
        self.keep(&path, ctx);
        self.write_bytes(&path, updated.as_bytes())?;
        let line = text[..text.find(old).unwrap_or(0)].lines().count().max(1);
        Ok(if count > 1 { format!("Replaced {count} occurrences in {path}.") } else { format!("Edited {path} (around line {line}).") })
    }

    /// What a task is about, in one call: see [`super::collect`].
    fn collect_files(&self, input: &Value) -> Result<String, String> {
        use super::collect::{self, Request};
        let req = Request::from_input(input);
        if req.terms.is_empty() && req.paths.is_empty() {
            return Err("Give `terms` (identifiers, words, file names the task is about) or `paths`.".into());
        }
        // the files (git's view of the project where there is one), then per term the files that contain it
        let prune = SKIPPED.iter().map(|n| format!("-name {n}")).collect::<Vec<_>>().join(" -o ");
        let script = format!(
            "l=/tmp/.agora-files-$$; (git ls-files -co --exclude-standard 2>/dev/null || false) > $l; \
             [ -s $l ] || find . \\( {prune} \\) -prune -o -type f -size -2048k -print 2>/dev/null | sed 's|^\\./||' > $l; \
             echo '@@FILES'; head -n 30000 $l; \
             for t in \"$@\"; do echo '@@TERM'; head -n 30000 $l | tr '\\n' '\\0' | xargs -0 grep -HIcFi -e \"$t\" -- 2>/dev/null | grep -v ':0$' | head -n 3000; done; rm -f $l"
        );
        let terms: Vec<&str> = req.terms.iter().map(|(t, _)| t.as_str()).collect();
        let (out, err, code) = self.sh(&script, &terms, None)?;
        if code != 0 && out.is_empty() {
            return Err(clean_error(&err, "the project couldn't be searched"));
        }
        let text = String::from_utf8_lossy(&out);
        let mut sections = text.split("@@TERM\n");
        let files: Vec<String> = sections
            .next()
            .unwrap_or_default()
            .trim_start_matches("@@FILES\n")
            .lines()
            .filter(|l| !l.is_empty() && !SKIPPED.iter().any(|s| l.split('/').any(|part| part == *s)))
            .map(String::from)
            .collect();
        let counts: Vec<std::collections::HashMap<String, u32>> = sections
            .map(|s| {
                s.lines()
                    .filter_map(|l| l.rsplit_once(':'))
                    .filter_map(|(f, n)| Some((f.trim_start_matches("./").to_string(), n.trim().parse().ok()?)))
                    .collect()
            })
            .collect();
        let ranked = collect::rank(&req, &files, &counts);
        // the best ones are read in one go
        let wanted: Vec<&str> = ranked.iter().take(collect::MAX_READ).map(|r| r.path.as_str()).collect();
        let mut contents = std::collections::HashMap::new();
        if !wanted.is_empty() {
            let (out, _, _) = self.sh("for f in \"$@\"; do printf '\\036%s\\n' \"$f\"; head -c 150000 -- \"$f\" 2>/dev/null; done", &wanted, None)?;
            for piece in out.split(|b| *b == 0x1e).filter(|p| !p.is_empty()) {
                let end = piece.iter().position(|b| *b == b'\n').unwrap_or(piece.len());
                let body = piece.get(end + 1..).unwrap_or_default();
                if !body.contains(&0) {
                    contents.insert(String::from_utf8_lossy(&piece[..end]).to_string(), String::from_utf8_lossy(body).to_string());
                }
            }
        }
        Ok(collect::render(&req, &files, &ranked, &contents))
    }

    /// An image or a PDF, for the model to look at.
    fn read_media(&self, path: &str, kind: &str) -> ToolOutput {
        use base64::Engine;
        let script = format!("[ -f \"$1\" ] || {{ echo 'no such file' >&2; exit 3; }}; head -c {} -- \"$1\"", MAX_MEDIA_BYTES + 1);
        let bytes = match self.sh(&script, &[path], None) {
            Ok((out, _, 0)) => out,
            Ok((_, err, _)) => return ToolOutput::error(format!("{path}: {}", clean_error(&err, "can't be read"))),
            Err(e) => return ToolOutput::error(e),
        };
        if bytes.len() > MAX_MEDIA_BYTES {
            return ToolOutput::error(format!("{path} is too large to show (at most {} MB).", MAX_MEDIA_BYTES / 1_000_000));
        }
        if bytes.is_empty() {
            return ToolOutput::error(format!("{path} is empty."));
        }
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        let mut out = ToolOutput::ok(format!("{path} ({kind}, {} bytes) follows as a file.", bytes.len()));
        out.media.push(super::Media { name, media_type: kind.to_string(), data: base64::engine::general_purpose::STANDARD.encode(&bytes) });
        out
    }

    /// Starts `command` as a job of its own in the container: its output goes to a file there,
    /// so it can be read while the command runs and after this call is over. `limit`: the
    /// seconds after which it is stopped.
    fn start_job(&self, command: &str, limit: Option<u64>) -> Result<String, String> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() % 100_000).unwrap_or(0);
        let id = format!("bg{stamp}x{}", NEXT.fetch_add(1, Ordering::SeqCst));
        // a session of its own, so the whole command can be ended at once; `timeout` where the
        // image has it
        let script = "f=/tmp/.agora-bg-$2; rm -f \"$f.exit\"; sh=sh; command -v bash >/dev/null 2>&1 && sh='bash -l'; \
             lim=''; [ -n \"$3\" ] && command -v timeout >/dev/null 2>&1 && lim=\"timeout -k 5 $3\"; \
             run=nohup; command -v setsid >/dev/null 2>&1 && run=setsid; \
             $run sh -c 'f=$1; shift; \"$@\"; echo $? > \"$f.exit\"' sh \"$f\" $lim $sh -c \"$1\" > \"$f.log\" 2>&1 < /dev/null & echo $! > \"$f.pid\"";
        let limit = limit.map(|l| l.max(1).to_string()).unwrap_or_default();
        let (_, err, code) = self.sh(script, &[command, &id, &limit], None)?;
        if code != 0 {
            return Err(format!("The command couldn't be started: {}", clean_error(&err, "unknown error")));
        }
        Ok(id)
    }

    /// Reads what a job printed since the last read, for up to `wait`: until it ends, until
    /// the new output matches `until`, or until the call is cancelled.
    fn follow(&self, id: &str, wait: Duration, until: Option<&regex::Regex>, cancel: &AtomicBool, progress: &dyn Fn(&str)) -> Result<Followed, String> {
        static READ: std::sync::Mutex<Option<std::collections::HashMap<String, u64>>> = std::sync::Mutex::new(None);
        const CHUNK: usize = 200_000;
        const KEPT: usize = 600_000;
        let key = format!("{}/{id}", self.container);
        let mut offset = READ.lock().expect("offsets").get_or_insert_with(Default::default).get(&key).copied().unwrap_or(0);
        // the state first (read before the output, so nothing printed before the end is missed), then the new bytes
        let script = format!(
            "f=/tmp/.agora-bg-$1; [ -f \"$f.log\" ] || exit 4; \
             if [ -f \"$f.exit\" ]; then echo \"exit $(cat \"$f.exit\")\"; elif kill -0 \"$(cat \"$f.pid\")\" 2>/dev/null; then echo running; else echo ended; fi; \
             tail -c +\"$2\" \"$f.log\" | head -c {CHUNK}"
        );
        let started = Instant::now();
        let mut bytes: Vec<u8> = Vec::new();
        let mut shown = 0usize;
        let mut left_out = 0usize;
        let mut matched = false;
        let (state, cancelled) = loop {
            let (out, _, code) = self.sh(&script, &[id, &(offset + 1).to_string()], None)?;
            if code == 4 {
                return Err(format!("There is no command {id} (any more)."));
            }
            let line_end = out.iter().position(|b| *b == b'\n').unwrap_or(out.len());
            let state = String::from_utf8_lossy(&out[..line_end]).trim().to_string();
            let new = out.get(line_end + 1..).unwrap_or_default();
            offset += new.len() as u64;
            bytes.extend_from_slice(new);
            // whole characters only
            let upto = valid_prefix(&bytes);
            if upto > shown {
                let text = String::from_utf8_lossy(&bytes[shown..upto]);
                progress(&text);
                matched |= until.is_some_and(|re| re.is_match(&text));
                shown = upto;
            }
            // a very long output keeps its beginning and its end
            if bytes.len() > KEPT {
                let cut = bytes.len() - KEPT;
                bytes.drain(KEPT / 3..KEPT / 3 + cut);
                shown -= cut;
                left_out += cut;
            }
            let cancelled = cancel.load(Ordering::SeqCst);
            let more = new.len() == CHUNK;
            if !more && (state != "running" || matched || cancelled || started.elapsed() >= wait) {
                break (state, cancelled);
            }
            if !more {
                std::thread::sleep(Duration::from_millis(250));
            }
        };
        READ.lock().expect("offsets").get_or_insert_with(Default::default).insert(key, offset);
        let mut output = String::from_utf8_lossy(&bytes).to_string();
        if left_out > 0 {
            output = format!("[… {left_out} bytes in the middle left out …]\n{output}");
        }
        Ok(Followed {
            output: middle_out(&output, MAX_OUTPUT_CHARS),
            exit: state.strip_prefix("exit ").and_then(|c| c.trim().parse().ok()),
            running: state == "running",
            matched,
            cancelled,
        })
    }

    /// Runs a command and gives back what it printed. A command that is still running after
    /// `check_after` isn't waited for: the model gets the output so far, the command goes on
    /// (until `limit`), and `command_output` reads on.
    fn run_command(&self, command: &str, limit: u64, check_after: u64, until: Option<&regex::Regex>, background: bool, ctx: &CallCtx) -> ToolOutput {
        let id = match self.start_job(command, (!background).then_some(limit)) {
            Ok(id) => id,
            Err(e) => return ToolOutput::error(e),
        };
        if background {
            return ToolOutput::ok(format!(
                "Started in the background as {id}. Read what it prints with command_output (id \"{id}\"), end it with stop_command."
            ));
        }
        // a command that isn't checked on before its time limit is waited for until the limit has ended it
        let wait = if check_after >= limit { limit + 8 } else { check_after };
        let run = match self.follow(&id, Duration::from_secs(wait), until, ctx.cancel, ctx.progress) {
            Ok(r) => r,
            Err(e) => return ToolOutput::error(e),
        };
        self.fix_owner();
        let mut text = run.output.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if run.cancelled && run.running {
            let _ = self.stop_command(&id);
            text.push_str("[Stopped by the user.]");
            return ToolOutput::error(text);
        }
        if run.running {
            text.push_str(&format!(
                "[Still running as {id}{}. It goes on (it is stopped {limit} seconds after its start); read on with command_output (id \"{id}\", with waitSecs and until as needed) or end it with stop_command.]",
                if run.matched { ": the output matched `until`" } else { "" }
            ));
            return ToolOutput::ok(text);
        }
        match run.exit {
            // what `timeout` exits with
            Some(124) => {
                text.push_str(&format!("[Stopped after {limit} seconds. Give a longer timeoutSecs if the command needs it, or run it in the background.]"));
                ToolOutput::error(text)
            }
            // a failing command is a result the model works with, not a failure of the tool
            Some(c) => {
                text.push_str(&format!("[exit code {c}]"));
                ToolOutput::ok(text)
            }
            None => {
                text.push_str("[The command ended without an exit code.]");
                ToolOutput::error(text)
            }
        }
    }

    /// What a command printed since the model last saw its output, and how it stands.
    fn command_output(&self, id: &str, wait_secs: u64, until: Option<&regex::Regex>, ctx: &CallCtx) -> Result<String, String> {
        let id = background_id(id)?;
        let run = self.follow(&id, Duration::from_secs(wait_secs), until, ctx.cancel, ctx.progress)?;
        let mut text = run.output.clone();
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if run.output.is_empty() {
            text.push_str("[No new output.]\n");
        }
        text.push_str(&match (run.exit, run.running) {
            (Some(124), _) => "[ended: stopped at its time limit]".to_string(),
            (Some(code), _) => format!("[ended with exit code {code}]"),
            (None, true) if run.matched => "[still running: the output matched `until`]".to_string(),
            (None, true) => "[still running]".to_string(),
            (None, false) => "[ended]".to_string(),
        });
        Ok(text)
    }

    fn stop_command(&self, id: &str) -> Result<String, String> {
        let id = background_id(id)?;
        // everything in the command's session (field 6 of /proc/<pid>/stat), whatever process groups it made
        let script = "f=/tmp/.agora-bg-$1; [ -f \"$f.pid\" ] || exit 4; p=$(cat \"$f.pid\"); kill -0 \"$p\" 2>/dev/null || exit 5; \
             for sig in TERM KILL; do for s in /proc/[0-9]*/stat; do set -- $(cat \"$s\" 2>/dev/null); [ \"$6\" = \"$p\" ] && kill -$sig \"$1\" 2>/dev/null; done; \
             kill -$sig \"$p\" 2>/dev/null; [ $sig = TERM ] && sleep 1; done; true";
        match self.sh(script, &[&id], None)?.2 {
            4 => Err(format!("There is no command {id}.")),
            5 => Ok(format!("{id} had already ended.")),
            _ => Ok(format!("Stopped {id}.")),
        }
    }

    fn search_files(&self, pattern: &str, path: &str, glob: &str) -> Result<String, String> {
        if pattern.is_empty() {
            return Err("The pattern is empty.".into());
        }
        let path = rel(path);
        let excludes = SKIPPED.iter().map(|n| format!("--exclude-dir={n}")).collect::<Vec<_>>().join(" ");
        let script = format!(
            "if [ -n \"$3\" ]; then grep -rnIE {excludes} --include=\"$3\" -e \"$1\" -- \"$2\"; else grep -rnIE {excludes} -e \"$1\" -- \"$2\"; fi 2>&1 | head -n 201"
        );
        let (out, _, _) = self.sh(&script, &[pattern, &path, glob], None)?;
        let text = String::from_utf8_lossy(&out);
        let lines: Vec<String> = text
            .lines()
            .map(|l| l.strip_prefix("./").unwrap_or(l))
            .map(|l| if l.chars().count() > 300 { l.chars().take(300).collect::<String>() + " […]" } else { l.to_string() })
            .collect();
        if lines.is_empty() {
            return Ok("No matches.".into());
        }
        let mut s = lines.iter().take(200).cloned().collect::<Vec<_>>().join("\n");
        if lines.len() > 200 {
            s.push_str("\n[More matches than shown: narrow the pattern or the path.]");
        }
        Ok(s)
    }
}

/// What following a command's output gave.
struct Followed {
    /// what it printed since the last read
    output: String,
    exit: Option<i32>,
    running: bool,
    /// the new output matched the pattern that was waited for
    matched: bool,
    cancelled: bool,
}

/// The pattern a model waits for in a command's output (`None` when it gave none).
fn pattern(text: &str) -> Result<Option<regex::Regex>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    regex::RegexBuilder::new(text).size_limit(1_000_000).build().map(Some).map_err(|e| format!("`until` isn't a valid regular expression: {e}"))
}

/// An id as `run_command` gives it to background commands (it becomes part of a file name).
fn background_id(id: &str) -> Result<String, String> {
    let id = id.trim();
    if id.is_empty() || id.len() > 40 || !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Give the id run_command returned for the background command.".into());
    }
    Ok(id.to_string())
}

/// How a command ended.
pub struct Exec {
    pub output: String,
    pub exit: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
}

/// Keeps the beginning and the end of a long output.
pub fn middle_out(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let head: String = s.chars().take(max / 3).collect();
    let tail: String = s.chars().skip(n - (max - max / 3)).collect();
    format!("{head}\n[… {} characters left out …]\n{tail}", n - max)
}

/// The length of the longest prefix that is whole UTF-8 characters.
pub(crate) fn valid_prefix(bytes: &[u8]) -> usize {
    match std::str::from_utf8(bytes) {
        Ok(_) => bytes.len(),
        Err(e) if bytes.len() - e.valid_up_to() < 4 && e.error_len().is_none() => e.valid_up_to(),
        Err(_) => bytes.len(),
    }
}

/// A path as the tools take it: relative to the project root (`.` when empty).
fn rel(path: &str) -> String {
    let p = path.trim();
    let p = p.strip_prefix("/workspace/").unwrap_or(if p == "/workspace" { "" } else { p });
    if p.is_empty() { ".".into() } else { p.to_string() }
}

fn clean_error(err: &str, fallback: &str) -> String {
    let e = err.lines().last().unwrap_or_default().trim();
    let e = e.rsplit_once(": ").map_or(e, |(_, m)| m);
    if e.is_empty() { fallback.to_string() } else { e.to_string() }
}

/// The user and group id of the person's home folder.
#[cfg(unix)]
fn host_owner() -> Option<(u32, u32)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(std::env::var_os("HOME")?).ok().map(|m| (m.uid(), m.gid()))
}

#[cfg(not(unix))]
fn host_owner() -> Option<(u32, u32)> {
    None
}

/// docker on this computer, or the one inside WSL when the app is set to run there.
fn docker_command() -> Command {
    let program = std::env::var("AGORA_DOCKER").unwrap_or_else(|_| "docker".into());
    match super::wsl::get() {
        Some(w) => super::wsl::command(&w, &program),
        None => super::wsl::quiet(Command::new(program)),
    }
}

/// Runs docker and returns its output, or what it said went wrong.
pub fn docker(args: &[&str]) -> Result<String, String> {
    let out = docker_command().args(args).stdin(Stdio::null()).output().map_err(|e| {
        if super::wsl::get().is_some() {
            format!("WSL can't be started ({e}). Install it with `wsl --install`, or turn off \"Run inside WSL\" in the settings.")
        } else if e.kind() == std::io::ErrorKind::NotFound {
            "Docker isn't installed (or not on the PATH). Dev containers need Docker Desktop, Docker Engine or Podman's docker command.".to_string()
        } else {
            format!("docker can't be started: {e}")
        }
    })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).to_string());
    }
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if err.contains("Cannot connect to the Docker daemon") || err.contains("docker daemon is not running") || err.contains("error during connect") {
        "Docker isn't running. Start Docker and try again.".into()
    } else if super::wsl::get().is_some() && (err.contains("docker: not found") || err.contains("No such file or directory") || err.contains("0x8007")) {
        // wsl.exe says so in its own words when the program doesn't exist in the distribution
        "Docker isn't installed inside WSL. Install Docker Engine in your distribution (or turn on Docker Desktop's WSL integration for it), or turn off \"Run inside WSL\" in the settings.".into()
    } else if err.is_empty() {
        format!("docker {} failed", args.first().unwrap_or(&""))
    } else {
        err
    })
}

/// Whether docker answers at all, and its version.
pub fn docker_version() -> Result<String, String> {
    docker(&["version", "--format", "{{.Server.Version}}"]).map(|v| v.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devcontainer_json_with_comments() {
        let text = r#"{
            // the image
            "image": "mcr.microsoft.com/devcontainers/rust:1", /* block */
            "containerEnv": { "A": "b // not a comment", },
            "postCreateCommand": ["cargo", "fetch", "--locked now"],
            "remoteUser": "vscode",
        }"#;
        let v: Value = serde_json::from_str(&strip_json_comments(text)).unwrap();
        assert_eq!(v["containerEnv"]["A"], "b // not a comment");
        let dir = std::env::temp_dir().join(format!("agora-dc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".devcontainer")).unwrap();
        std::fs::write(dir.join(".devcontainer/devcontainer.json"), text).unwrap();
        let dc = read_devcontainer(&dir).unwrap();
        assert_eq!(dc.image.as_deref(), Some("mcr.microsoft.com/devcontainers/rust:1"));
        assert_eq!(dc.post_create.as_deref(), Some("cargo fetch '--locked now'"));
        assert_eq!(dc.user.as_deref(), Some("vscode"));
        let policy = CodePolicy { images: vec!["node:*".into()], ..Default::default() };
        assert!(Workspace::open(&dir, &policy).unwrap_err().contains("isn't among"));
        let ws = Workspace::open(&dir, &CodePolicy::default()).unwrap();
        assert!(ws.container.starts_with("agora-agora-dc-"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn paths_and_output() {
        assert_eq!(rel(""), ".");
        assert_eq!(rel("/workspace/src/main.rs"), "src/main.rs");
        assert_eq!(rel("/workspace"), ".");
        assert_eq!(rel("/etc/hosts"), "/etc/hosts");
        let long = "a".repeat(100);
        let cut = middle_out(&long, 30);
        assert!(cut.starts_with("aaaaaaaaaa\n[… 70 characters left out …]\n") && cut.ends_with(&"a".repeat(20)));
        assert_eq!(valid_prefix("é".as_bytes()), 2);
        assert_eq!(valid_prefix(&"é".as_bytes()[..1]), 0);
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
