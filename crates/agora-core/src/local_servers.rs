//! Local model servers the app starts and stops itself: anything that speaks OpenAI's API for
//! chat, speech, images or video (llama-server, a Python server of a TTS or image model, …).
//! Each is one `[[local_servers]]` entry of `config.toml`; the server of Agora only ever names a
//! model, never a command.
//!
//! A server runs while someone uses its model: a request for a stopped one starts it (if it fits
//! in the GPU memory budget, after stopping idle ones, least recently used first), and it is
//! stopped after it was idle for a while. A server is never stopped in the middle of a request.

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a server does, i.e. which of OpenAI's endpoints it answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Chat,
    Speech,
    Image,
    Video,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Chat, Kind::Speech, Kind::Image, Kind::Video];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Chat => "chat",
            Kind::Speech => "speech",
            Kind::Image => "image",
            Kind::Video => "video",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Whether `method path` (relative to the server's `base_url`) may be passed to a server of
    /// this kind. Everything else is refused before the local server is contacted.
    pub fn allows(self, method: &str, path: &str) -> bool {
        if path.len() > 500 || path.chars().any(|c| c.is_control() || c.is_whitespace() || c == '#' || c == '\\') {
            return false;
        }
        let (path, _query) = path.split_once('?').unwrap_or((path, ""));
        let Some(rest) = path.strip_prefix('/') else { return false };
        let seg: Vec<&str> = rest.split('/').collect();
        let id = |s: &str| !s.is_empty() && s.len() <= 200 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        match (self, method, seg.as_slice()) {
            (Kind::Chat, "POST", ["chat", "completions"]) => true,
            (Kind::Speech, "POST", ["audio", "speech"]) | (Kind::Speech, "GET", ["audio", "voices"]) => true,
            (Kind::Image, "POST", ["images", "generations"]) => true,
            (Kind::Video, "POST", ["videos"]) => true,
            (Kind::Video, "GET", ["videos", job]) | (Kind::Video, "GET", ["videos", job, "content"]) => id(job),
            _ => false,
        }
    }
}

/// One `[[local_servers]]` entry of `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    /// short name, unique on this computer
    pub id: String,
    pub kind: Kind,
    /// the model name the server answers to
    pub model: String,
    pub command: String,
    pub args: Vec<String>,
    pub cwd: String,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// where it listens, e.g. `http://127.0.0.1:8080/v1` (loopback only)
    pub base_url: String,
    /// answers 200 once the model is loaded
    pub health: String,
    /// sent as `Authorization: Bearer` (the key never leaves this computer)
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_file: String,
    /// GPU memory it needs while working
    pub gpu_gb: f64,
    /// 0: never stop it
    pub idle_stop_minutes: u64,
    pub start_timeout_seconds: u64,
    /// chat only: told to the server
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<u64>,
    /// requests in flight at once; more wait
    pub concurrency: u32,
    /// offered to the people of the server
    pub shared: bool,
    /// never stopped for being idle
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        ServerConfig {
            id: String::new(),
            kind: Kind::Chat,
            model: String::new(),
            command: String::new(),
            args: vec![],
            cwd: String::new(),
            env: BTreeMap::new(),
            base_url: String::new(),
            health: String::new(),
            api_key_file: String::new(),
            gpu_gb: 0.0,
            idle_stop_minutes: 10,
            start_timeout_seconds: 600,
            context_length: None,
            concurrency: 1,
            shared: false,
            pinned: false,
        }
    }
}

pub(crate) fn loopback(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    matches!(u.scheme(), "http" | "https")
        && match u.host() {
            Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        }
}

impl ServerConfig {
    /// What is wrong with the entry, if anything.
    pub fn check(&self) -> Result<(), String> {
        let name = if self.id.is_empty() { "a local server" } else { &self.id };
        let fail = |what: &str| Err(format!("{name}: {what}"));
        if self.id.trim().is_empty() || self.id.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return fail("needs an id without spaces");
        }
        if self.model.trim().is_empty() {
            return fail("needs a model name");
        }
        if self.command.trim().is_empty() {
            return fail("needs a command");
        }
        if !loopback(&self.base_url) {
            return fail("base_url must be an http address on this computer (127.0.0.1 or localhost)");
        }
        if !loopback(&self.health) {
            return fail("health must be an http address on this computer (127.0.0.1 or localhost)");
        }
        if !(self.gpu_gb >= 0.0 && self.gpu_gb.is_finite()) {
            return fail("gpu_gb must be 0 or more");
        }
        if self.concurrency == 0 {
            return fail("concurrency must be at least 1");
        }
        Ok(())
    }

    /// The key from `api_key_file`, if one is set and readable.
    pub fn api_key(&self) -> Option<String> {
        if self.api_key_file.is_empty() {
            return None;
        }
        let path = Path::new(&self.api_key_file);
        let path = if path.is_relative() && !self.cwd.is_empty() { Path::new(&self.cwd).join(path) } else { path.to_path_buf() };
        std::fs::read_to_string(path).ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty())
    }

    /// The program: a relative path with a folder in it is taken from `cwd`.
    fn program(&self) -> std::path::PathBuf {
        let p = Path::new(&self.command);
        if p.is_relative() && (self.command.contains('/') || self.command.contains('\\')) && !self.cwd.is_empty() {
            Path::new(&self.cwd).join(p)
        } else {
            p.to_path_buf()
        }
    }

    /// Whether two entries run the same process (so a running one can stay as it is).
    fn same_process(&self, o: &ServerConfig) -> bool {
        let strip = |c: &ServerConfig| ServerConfig { shared: false, pinned: false, idle_stop_minutes: 0, ..c.clone() };
        strip(self) == strip(o)
    }
}

/// Checks every entry, and that ids and models are each used once.
pub fn check_all(servers: &[ServerConfig]) -> Result<(), String> {
    for (i, s) in servers.iter().enumerate() {
        s.check()?;
        if servers[..i].iter().any(|o| o.id == s.id) {
            return Err(format!("{}: the id is used twice", s.id));
        }
        if servers[..i].iter().any(|o| o.model == s.model) {
            return Err(format!("{}: the model {} is served twice", s.id, s.model));
        }
    }
    Ok(())
}

/// Where a server is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Stopped,
    Starting,
    Ready,
    /// ready and answering someone
    Working,
    Failed,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Ready => "ready",
            State::Working => "working",
            State::Failed => "failed",
        }
    }
}

/// A server as the settings and `agora-agent servers` show it.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
    pub id: String,
    pub model: String,
    pub kind: Kind,
    pub state: State,
    pub gpu_gb: f64,
    pub shared: bool,
    pub pinned: bool,
    /// runs, but not as a child of this app (it was running already)
    pub external: bool,
    pub in_flight: u32,
    pub requests_last_hour: usize,
    pub context_length: Option<u64>,
    /// why the last start failed
    pub error: Option<String>,
}

/// Lines of a server's output kept for "Log".
const LOG_LINES: usize = 200;
/// How often `health` is asked while a server starts.
const HEALTH_EVERY: Duration = Duration::from_secs(2);
/// How long a stopped server gets before it is killed.
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(15);

/// A started process with its whole tree.
pub(crate) struct Proc {
    child: Mutex<Child>,
    pub(crate) pid: u32,
}

impl Proc {
    pub(crate) fn exited(&self) -> Option<String> {
        match self.child.lock().expect("child").try_wait() {
            Ok(Some(status)) => Some(status.to_string()),
            Ok(None) => None,
            Err(e) => Some(e.to_string()),
        }
    }

    /// A polite stop first, then the whole process tree is killed after [`STOP_GRACE`].
    pub(crate) fn stop(&self, grace: Duration) {
        if self.exited().is_none() {
            let polite = signal_tree(self.pid, false);
            let until = Instant::now() + if polite { grace } else { Duration::ZERO };
            while Instant::now() < until && self.exited().is_none() {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // children of a Python server may outlive it
        signal_tree(self.pid, true);
        let mut child = self.child.lock().expect("child");
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Asks (or forces) the process tree of `pid` to end; `false` when asking isn't possible.
pub(crate) fn signal_tree(pid: u32, force: bool) -> bool {
    #[cfg(unix)]
    let mut cmd = {
        // the server was started as the leader of its own process group
        let mut c = Command::new("kill");
        c.args([if force { "-KILL" } else { "-TERM" }, "--", &format!("-{pid}")]);
        c
    };
    #[cfg(windows)]
    let mut cmd = {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("taskkill");
        c.args(["/PID", &pid.to_string(), "/T"]);
        if force {
            c.arg("/F");
        }
        c.creation_flags(0x0800_0000);
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

#[derive(Debug, Clone, PartialEq)]
enum Phase {
    Stopped,
    Starting,
    Ready,
    Failed(String),
}

struct Slot {
    cfg: ServerConfig,
    phase: Phase,
    /// `None` while ready: a server that was running already (not ours to stop)
    proc: Option<Arc<Proc>>,
    /// counts the starts, so a start that ended is told apart from a later one
    attempt: u64,
    in_flight: u32,
    last_used: Instant,
    pinned: bool,
    log: Arc<Mutex<VecDeque<String>>>,
    served: VecDeque<Instant>,
}

impl Slot {
    fn new(cfg: ServerConfig) -> Slot {
        Slot {
            pinned: cfg.pinned,
            cfg,
            phase: Phase::Stopped,
            proc: None,
            attempt: 0,
            in_flight: 0,
            last_used: Instant::now(),
            log: Default::default(),
            served: VecDeque::new(),
        }
    }

    /// Holds GPU memory (starting or running).
    fn loaded(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Ready)
    }

    /// May be stopped to make room or for being idle.
    fn idle(&self) -> bool {
        self.phase == Phase::Ready && self.in_flight == 0 && self.proc.is_some()
    }

    fn info(&mut self) -> ServerInfo {
        let hour_ago = Instant::now().checked_sub(Duration::from_secs(3600));
        while self.served.front().is_some_and(|t| hour_ago.is_some_and(|h| *t < h)) {
            self.served.pop_front();
        }
        ServerInfo {
            id: self.cfg.id.clone(),
            model: self.cfg.model.clone(),
            kind: self.cfg.kind,
            state: match &self.phase {
                Phase::Stopped => State::Stopped,
                Phase::Starting => State::Starting,
                Phase::Ready if self.in_flight > 0 => State::Working,
                Phase::Ready => State::Ready,
                Phase::Failed(_) => State::Failed,
            },
            gpu_gb: self.cfg.gpu_gb,
            shared: self.cfg.shared,
            pinned: self.pinned,
            external: self.phase == Phase::Ready && self.proc.is_none(),
            in_flight: self.in_flight,
            requests_last_hour: self.served.len(),
            context_length: self.cfg.context_length,
            error: match &self.phase {
                Phase::Failed(e) => Some(e.clone()),
                _ => None,
            },
        }
    }

    fn log_tail(&self, n: usize) -> String {
        let log = self.log.lock().expect("log");
        log.iter().skip(log.len().saturating_sub(n)).cloned().collect::<Vec<_>>().join("\n")
    }

    /// Takes the process away (to be stopped outside the lock).
    fn unload(&mut self) -> Option<Arc<Proc>> {
        self.phase = Phase::Stopped;
        self.attempt += 1;
        self.proc.take()
    }
}

struct Inner {
    budget: f64,
    slots: Vec<Slot>,
}

impl Inner {
    fn find(&mut self, id: &str) -> Option<&mut Slot> {
        self.slots.iter_mut().find(|s| s.cfg.id == id)
    }

    fn used(&self) -> f64 {
        // a fold from +0: an empty float sum is -0, shown as "-0 GB"
        self.slots.iter().filter(|s| s.loaded()).map(|s| s.cfg.gpu_gb).fold(0.0, |a, b| a + b)
    }

    fn fits(&self, gb: f64) -> bool {
        self.budget <= 0.0 || self.used() + gb <= self.budget + 1e-9
    }

    /// The idle servers to stop, least recently used first, so that `gb` more fit; `None`
    /// when stopping every idle one isn't enough.
    fn make_room(&self, gb: f64, except: &str) -> Option<Vec<usize>> {
        if self.fits(gb) {
            return Some(vec![]);
        }
        let mut idle: Vec<usize> = (0..self.slots.len()).filter(|&i| self.slots[i].idle() && self.slots[i].cfg.id != except).collect();
        idle.sort_by_key(|&i| self.slots[i].last_used);
        let mut free = self.budget - self.used();
        let mut out = vec![];
        for i in idle {
            if free + 1e-9 >= gb {
                break;
            }
            free += self.slots[i].cfg.gpu_gb;
            out.push(i);
        }
        (free + 1e-9 >= gb).then_some(out)
    }
}

struct Shared {
    inner: Mutex<Inner>,
    changed: Condvar,
    closed: AtomicBool,
    events: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().expect("local servers")
    }

    fn notify(&self) {
        self.changed.notify_all();
        let cb = self.events.lock().expect("events").clone();
        if let Some(cb) = cb {
            cb();
        }
    }
}

/// The local servers of this computer and their processes. Dropping it stops every server it
/// started.
pub struct Manager {
    shared: Arc<Shared>,
}

/// A request's hold on a running server: while it lives, the server is neither stopped for
/// being idle nor to make room.
pub struct Lease {
    shared: Arc<Shared>,
    id: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub kind: Kind,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut g = self.shared.lock();
        if let Some(s) = g.find(&self.id) {
            s.in_flight = s.in_flight.saturating_sub(1);
            s.last_used = Instant::now();
        }
        drop(g);
        self.shared.notify();
    }
}

impl Default for Manager {
    fn default() -> Self {
        Manager::new()
    }
}

impl Manager {
    pub fn new() -> Manager {
        let shared = Arc::new(Shared {
            inner: Mutex::new(Inner { budget: 0.0, slots: vec![] }),
            changed: Condvar::new(),
            closed: AtomicBool::new(false),
            events: Mutex::new(None),
        });
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new().name("local-servers".into()).spawn(move || watch(weak)).expect("local servers thread");
        Manager { shared }
    }

    /// Called whenever a server's state changes (for the settings screen and the server).
    pub fn on_change(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.shared.events.lock().expect("events") = Some(Arc::new(f));
    }

    /// Takes a new budget and list (as saved in the settings). Servers that run and are
    /// configured the same go on running; the others are stopped.
    /// Entries that fail [`ServerConfig::check`], or repeat an id or model of an earlier one,
    /// are left out.
    pub fn configure(&self, budget_gb: f64, servers: &[ServerConfig]) {
        let mut kept: Vec<ServerConfig> = Vec::new();
        for c in servers {
            let problem = c
                .check()
                .err()
                .or_else(|| kept.iter().any(|k| k.id == c.id || k.model == c.model).then(|| format!("{}: its id or model is used by an earlier entry", c.id)));
            match problem {
                None => kept.push(c.clone()),
                Some(e) => tracing::warn!("local server left out: {e}"),
            }
        }
        let servers = kept;
        let servers = &servers[..];
        let mut stop = vec![];
        {
            let mut g = self.shared.lock();
            g.budget = budget_gb.max(0.0);
            let old = std::mem::take(&mut g.slots);
            for mut slot in old {
                match servers.iter().find(|c| c.id == slot.cfg.id) {
                    Some(c) if c.same_process(&slot.cfg) => {
                        slot.pinned = c.pinned || (slot.pinned && !slot.cfg.pinned);
                        slot.cfg = c.clone();
                        g.slots.push(slot);
                    }
                    _ => stop.extend(slot.unload()),
                }
            }
            for c in servers {
                if !g.slots.iter().any(|s| s.cfg.id == c.id) {
                    g.slots.push(Slot::new(c.clone()));
                }
            }
            g.slots.sort_by_key(|s| servers.iter().position(|c| c.id == s.cfg.id));
        }
        stop_all(stop);
        self.shared.notify();
    }

    pub fn list(&self) -> Vec<ServerInfo> {
        self.shared.lock().slots.iter_mut().map(Slot::info).collect()
    }

    /// `(used, budget)` in GB; a budget of 0 is no limit.
    pub fn budget(&self) -> (f64, f64) {
        let g = self.shared.lock();
        (g.used(), g.budget)
    }

    /// The configured server that answers to `model`.
    pub fn server_for(&self, model: &str) -> Option<ServerConfig> {
        self.shared.lock().slots.iter().find(|s| s.cfg.model == model).map(|s| s.cfg.clone())
    }

    /// The last lines of a server's output.
    pub fn log(&self, id: &str) -> String {
        self.shared.lock().find(id).map(|s| s.log_tail(LOG_LINES)).unwrap_or_default()
    }

    pub fn pin(&self, id: &str, pinned: bool) {
        if let Some(s) = self.shared.lock().find(id) {
            s.pinned = pinned;
        }
        self.shared.notify();
    }

    /// Starts a server by hand: stops idle ones if it doesn't fit, but never one that works.
    pub fn start(&self, id: &str) -> Result<(), String> {
        let shared = &self.shared;
        let mut g = shared.lock();
        let slot = g.find(id).ok_or(format!("no local server called {id}"))?;
        if slot.loaded() {
            return Ok(());
        }
        let gb = slot.cfg.gpu_gb;
        let Some(room) = g.make_room(gb, id) else {
            return Err(format!("{id} needs {gb} GB: {:.0} of {:.0} GB are used by servers that work or are pinned", g.used(), g.budget));
        };
        let stop: Vec<_> = room.into_iter().filter_map(|i| g.slots[i].unload()).collect();
        drop(g);
        stop_all(stop);
        let mut g = shared.lock();
        begin_start(shared, &mut g, id);
        drop(g);
        shared.notify();
        Ok(())
    }

    /// Waits until a server is ready; how long it took since it was asked to start.
    pub fn wait_ready(&self, id: &str, since: Instant) -> Result<Duration, String> {
        let mut g = self.shared.lock();
        loop {
            let s = g.find(id).ok_or(format!("no local server called {id}"))?;
            match &s.phase {
                Phase::Ready => return Ok(since.elapsed()),
                Phase::Failed(e) => return Err(e.clone()),
                Phase::Stopped => return Err(format!("{id} was stopped")),
                Phase::Starting => {}
            }
            g = self.shared.changed.wait_timeout(g, Duration::from_millis(500)).expect("local servers").0;
        }
    }

    pub fn stop(&self, id: &str) {
        let proc = self.shared.lock().find(id).and_then(Slot::unload);
        stop_all(proc.into_iter().collect());
        self.shared.notify();
    }

    /// Gets a running server for `model`, starting it if need be. `status` hears `queued`,
    /// `starting` and `running`, each when it begins. Fails when the server can't start, when
    /// the computer stays busy too long, or when `cancel` is set.
    pub fn acquire(&self, model: &str, cancel: &AtomicBool, status: &dyn Fn(&str)) -> Result<Lease, String> {
        let shared = &self.shared;
        let mut told = "";
        let mut tell = |s: &'static str| {
            if told != s {
                told = s;
                status(s);
            }
        };
        let mut waited_for: Option<u64> = None;
        let mut queued_since: Option<Instant> = None;
        let mut g = shared.lock();
        loop {
            if cancel.load(Ordering::SeqCst) || shared.closed.load(Ordering::SeqCst) {
                return Err("stopped".into());
            }
            let Some(i) = g.slots.iter().position(|s| s.cfg.model == model) else { return Err(format!("{model} isn't a local server of this computer")) };
            let id = g.slots[i].cfg.id.clone();
            let limit = Duration::from_secs(g.slots[i].cfg.start_timeout_seconds.max(30));
            let s = &mut g.slots[i];
            match s.phase.clone() {
                Phase::Ready if s.in_flight < s.cfg.concurrency.max(1) => {
                    s.in_flight += 1;
                    s.last_used = Instant::now();
                    s.served.push_back(Instant::now());
                    let lease = Lease { shared: shared.clone(), id, base_url: s.cfg.base_url.clone(), api_key: s.cfg.api_key(), kind: s.cfg.kind };
                    drop(g);
                    tell("running");
                    shared.notify();
                    return Ok(lease);
                }
                Phase::Ready => {
                    queued_since.get_or_insert_with(Instant::now);
                    tell("queued");
                }
                Phase::Starting => {
                    waited_for = Some(s.attempt);
                    queued_since = None;
                    tell("starting");
                }
                Phase::Failed(e) if waited_for == Some(s.attempt) => return Err(e),
                Phase::Stopped if waited_for == Some(s.attempt) => return Err(format!("{model} was stopped while it started")),
                Phase::Stopped | Phase::Failed(_) => {
                    let gb = s.cfg.gpu_gb;
                    match g.make_room(gb, &id) {
                        Some(room) => {
                            if !room.is_empty() {
                                let stop: Vec<_> = room.into_iter().filter_map(|i| g.slots[i].unload()).collect();
                                drop(g);
                                stop_all(stop);
                                g = shared.lock();
                                continue;
                            }
                            waited_for = Some(begin_start(shared, &mut g, &id));
                            queued_since = None;
                            drop(g);
                            tell("starting");
                            shared.notify();
                            g = shared.lock();
                            continue;
                        }
                        None => {
                            queued_since.get_or_insert_with(Instant::now);
                            tell("queued");
                        }
                    }
                }
            }
            if queued_since.is_some_and(|t| t.elapsed() > limit) {
                return Err(format!("computer busy: {model} found no room on {} in time", crate::device_name()));
            }
            g = shared.changed.wait_timeout(g, Duration::from_millis(500)).expect("local servers").0;
        }
    }

    /// Stops every server this app started (the app closes).
    pub fn stop_everything(&self) {
        let procs: Vec<_> = self.shared.lock().slots.iter_mut().filter_map(Slot::unload).collect();
        stop_all(procs);
        self.shared.notify();
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        self.stop_everything();
    }
}

/// Stops these processes, side by side.
fn stop_all(procs: Vec<Arc<Proc>>) {
    let threads: Vec<_> = procs.into_iter().map(|p| std::thread::spawn(move || p.stop(STOP_GRACE))).collect();
    for t in threads {
        let _ = t.join();
    }
}

fn http(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).build().into()
}

/// Whether the server's `health` answers 200 now.
pub fn healthy(cfg: &ServerConfig) -> bool {
    let mut req = http(Duration::from_secs(5)).get(cfg.health.as_str());
    if let Some(key) = cfg.api_key() {
        req = req.header("authorization", format!("Bearer {key}"));
    }
    req.call().is_ok_and(|r| r.status().as_u16() == 200)
}

/// Starts the process of `id` and a thread that waits for its health; returns the attempt.
fn begin_start(shared: &Arc<Shared>, g: &mut Inner, id: &str) -> u64 {
    let Some(s) = g.find(id) else { return 0 };
    s.attempt += 1;
    s.phase = Phase::Starting;
    s.last_used = Instant::now();
    let attempt = s.attempt;
    let cfg = s.cfg.clone();
    let log = s.log.clone();
    let weak = Arc::downgrade(shared);
    std::thread::Builder::new().name(format!("start {}", cfg.id)).spawn(move || run_start(weak, cfg, attempt, log)).expect("start thread");
    attempt
}

fn push_log(log: &Mutex<VecDeque<String>>, line: String) {
    let mut log = log.lock().expect("log");
    if log.len() >= LOG_LINES {
        log.pop_front();
    }
    log.push_back(line);
}

/// Starts `cmd` as the leader of a process group of its own (Unix) or without a console window
/// (Windows), so its whole tree can be stopped and Ctrl+C of a terminal doesn't reach it.
pub(crate) fn spawn_detached(cmd: &mut Command) -> std::io::Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn()
}

impl Proc {
    pub(crate) fn new(child: Child) -> Proc {
        Proc { pid: child.id(), child: Mutex::new(child) }
    }
}

fn spawn(cfg: &ServerConfig, log: &Arc<Mutex<VecDeque<String>>>) -> Result<Proc, String> {
    let mut cmd = Command::new(cfg.program());
    cmd.args(&cfg.args).envs(&cfg.env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if !cfg.cwd.is_empty() {
        cmd.current_dir(&cfg.cwd);
    }
    let mut child = spawn_detached(&mut cmd).map_err(|e| format!("{} can't be started: {e}", cfg.program().display()))?;
    let outputs: [Option<Box<dyn Read + Send>>; 2] =
        [child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), child.stderr.take().map(|o| Box::new(o) as Box<dyn Read + Send>)];
    for out in outputs.into_iter().flatten() {
        let log = log.clone();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(out).split(b'\n') {
                let Ok(line) = line else { break };
                push_log(&log, String::from_utf8_lossy(&line).trim_end().to_string());
            }
        });
    }
    let pid = child.id();
    Ok(Proc { child: Mutex::new(child), pid })
}

/// Starts a server and waits for its health; the slot ends up ready or failed.
fn run_start(weak: Weak<Shared>, cfg: ServerConfig, attempt: u64, log: Arc<Mutex<VecDeque<String>>>) {
    let finish = |phase: Phase, proc: Option<Arc<Proc>>| {
        let Some(shared) = weak.upgrade() else { return proc };
        let mut g = shared.lock();
        match g.find(&cfg.id).filter(|s| s.attempt == attempt) {
            Some(s) => {
                s.phase = phase;
                s.proc = proc;
                s.last_used = Instant::now();
                drop(g);
                shared.notify();
                None
            }
            // stopped or reconfigured meanwhile
            None => proc,
        }
    };
    let fail = |e: String| {
        let tail = { log.lock().expect("log").iter().rev().take(15).rev().cloned().collect::<Vec<_>>().join("\n") };
        let message = if tail.is_empty() { e } else { format!("{e}\nlast lines of its output:\n{tail}") };
        tracing::warn!("local server {}: {message}", cfg.id);
        finish(Phase::Failed(message), None);
    };
    // one that runs already (started by hand, or by another app) is used as it is
    if healthy(&cfg) {
        push_log(&log, format!("[agora] {} answers already; using it as it runs", cfg.health));
        if let Some(stray) = finish(Phase::Ready, None) {
            stray.stop(STOP_GRACE);
        }
        return;
    }
    push_log(&log, format!("[agora] starting {} {}", cfg.program().display(), cfg.args.join(" ")));
    let proc = match spawn(&cfg, &log) {
        Ok(p) => Arc::new(p),
        Err(e) => return fail(e),
    };
    let started = Instant::now();
    let deadline = started + Duration::from_secs(cfg.start_timeout_seconds.max(1));
    loop {
        let still_ours = weak.upgrade().is_some_and(|s| !s.closed.load(Ordering::SeqCst) && s.lock().find(&cfg.id).is_some_and(|s| s.attempt == attempt));
        if !still_ours {
            proc.stop(STOP_GRACE);
            return;
        }
        if let Some(status) = proc.exited() {
            proc.stop(Duration::ZERO);
            return fail(format!("{} ended while starting ({status})", cfg.id));
        }
        if healthy(&cfg) {
            push_log(&log, format!("[agora] ready after {:.0} s", started.elapsed().as_secs_f64()));
            if let Some(stray) = finish(Phase::Ready, Some(proc)) {
                stray.stop(STOP_GRACE);
            }
            return;
        }
        if Instant::now() > deadline {
            proc.stop(STOP_GRACE);
            return fail(format!("{} wasn't ready after {} seconds", cfg.id, cfg.start_timeout_seconds));
        }
        std::thread::sleep(HEALTH_EVERY);
    }
}

/// Stops idle servers and notices ones that ended by themselves.
fn watch(weak: Weak<Shared>) {
    loop {
        std::thread::sleep(Duration::from_secs(2));
        let Some(shared) = weak.upgrade() else { return };
        if shared.closed.load(Ordering::SeqCst) {
            return;
        }
        let mut stop = vec![];
        let mut changed = false;
        {
            let mut g = shared.lock();
            for s in g.slots.iter_mut() {
                if s.phase != Phase::Ready {
                    continue;
                }
                if let Some(status) = s.proc.as_ref().and_then(|p| p.exited()) {
                    let tail = s.log_tail(15);
                    stop.extend(s.unload());
                    s.phase = Phase::Failed(format!("{} ended ({status})\nlast lines of its output:\n{tail}", s.cfg.id));
                    changed = true;
                } else if s.idle() && !s.pinned && s.cfg.idle_stop_minutes > 0 && s.last_used.elapsed() > Duration::from_secs(s.cfg.idle_stop_minutes * 60) {
                    push_log(&s.log, format!("[agora] stopped after {} idle minutes", s.cfg.idle_stop_minutes));
                    stop.extend(s.unload());
                    changed = true;
                }
            }
        }
        if changed {
            stop_all(stop);
            shared.notify();
        }
    }
}

/// What [`forward`] passes on.
pub enum Piece {
    Head {
        status: u16,
        headers: Value,
    },
    Chunk(Vec<u8>),
    /// the end; `Some` when the answer broke off
    End(Option<String>),
}

/// Biggest piece of an answer passed on at once (one WebSocket frame).
pub const MAX_CHUNK: usize = 256 * 1024;

/// Response headers that are passed back (the rest describe the local connection).
const PASSED_HEADERS: [&str; 3] = ["content-type", "content-disposition", "retry-after"];

/// Sends one request to a local server and passes its answer on as it arrives, in pieces of at
/// most [`MAX_CHUNK`]. Only `content-type` and `accept` of `headers` are sent; the key is
/// added here, from this computer.
#[allow(clippy::too_many_arguments)]
pub fn forward(
    base_url: &str,
    api_key: Option<&str>,
    method: &str,
    path: &str,
    headers: &Value,
    body: Option<Vec<u8>>,
    cancel: &AtomicBool,
    out: &dyn Fn(Piece),
) {
    let url = format!("{}{}", base_url.trim_end_matches('/'), path);
    let agent = ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(10))).http_status_as_error(false).build();
    let agent: ureq::Agent = agent.into();
    let header = |name: &str| headers.get(name).and_then(Value::as_str).map(String::from);
    let result = match method {
        "GET" => {
            let mut r = agent.get(url.as_str());
            if let Some(a) = header("accept") {
                r = r.header("accept", a);
            }
            if let Some(k) = api_key {
                r = r.header("authorization", format!("Bearer {k}"));
            }
            r.call()
        }
        "POST" => {
            let mut r = agent.post(url.as_str()).header("content-type", header("content-type").unwrap_or_else(|| "application/json".into()));
            if let Some(a) = header("accept") {
                r = r.header("accept", a);
            }
            if let Some(k) = api_key {
                r = r.header("authorization", format!("Bearer {k}"));
            }
            r.send(body.unwrap_or_default())
        }
        m => return out(Piece::End(Some(format!("{m} isn't passed to local servers")))),
    };
    let res = match result {
        Ok(r) => r,
        Err(e) => return out(Piece::End(Some(format!("the local server at {base_url} didn't answer: {e}")))),
    };
    let mut passed = serde_json::Map::new();
    for name in PASSED_HEADERS {
        if let Some(v) = res.headers().get(name).and_then(|v| v.to_str().ok()) {
            passed.insert(name.into(), v.into());
        }
    }
    out(Piece::Head { status: res.status().as_u16(), headers: Value::Object(passed) });
    // read on a thread of its own, so a cancel is noticed while the server is silent; that
    // thread ends (and closes the connection) with its next read
    let (tx, rx) = mpsc::sync_channel::<Result<Vec<u8>, String>>(16);
    std::thread::spawn(move || {
        let mut reader = res.into_body().into_reader();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let sent = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => tx.send(Ok(buf[..n].to_vec())),
                Err(e) => tx.send(Err(e.to_string())),
            };
            if sent.is_err() {
                break;
            }
        }
    });
    let error = loop {
        if cancel.load(Ordering::SeqCst) {
            break Some("stopped".to_string());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Ok(data)) => {
                for part in data.chunks(MAX_CHUNK) {
                    out(Piece::Chunk(part.to_vec()));
                }
            }
            Ok(Err(e)) => break Some(format!("the answer broke off: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
    };
    out(Piece::End(error));
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn allowed_paths_per_kind() {
        assert!(Kind::Chat.allows("POST", "/chat/completions"));
        assert!(!Kind::Chat.allows("GET", "/chat/completions"));
        assert!(!Kind::Chat.allows("POST", "/embeddings"));
        assert!(!Kind::Chat.allows("POST", "/audio/speech"));
        assert!(Kind::Speech.allows("POST", "/audio/speech"));
        assert!(Kind::Speech.allows("GET", "/audio/voices"));
        assert!(Kind::Image.allows("POST", "/images/generations"));
        assert!(Kind::Video.allows("POST", "/videos"));
        assert!(Kind::Video.allows("GET", "/videos/video_123"));
        assert!(Kind::Video.allows("GET", "/videos/video_123/content?variant=video"));
        assert!(!Kind::Video.allows("GET", "/videos/../../admin"));
        assert!(!Kind::Video.allows("GET", "/videos/a/b/c"));
        assert!(!Kind::Image.allows("POST", "images/generations"));
        assert!(!Kind::Image.allows("POST", "/images/generations\r\nx: y"));
    }

    fn server(id: &str, gb: f64) -> ServerConfig {
        ServerConfig {
            id: id.into(),
            model: format!("{id}-model"),
            command: "server".into(),
            base_url: "http://127.0.0.1:1/v1".into(),
            health: "http://127.0.0.1:1/health".into(),
            gpu_gb: gb,
            ..Default::default()
        }
    }

    #[test]
    fn config_entries_are_checked() {
        assert!(server("a", 1.0).check().is_ok());
        let mut s = server("a", 1.0);
        s.base_url = "http://100.65.189.99:8080/v1".into();
        assert!(s.check().unwrap_err().contains("base_url"));
        s.base_url = "http://localhost:8080/v1".into();
        assert!(s.check().is_ok());
        assert!(check_all(&[server("a", 1.0), server("a", 2.0)]).unwrap_err().contains("twice"));
        // the example of the design, as toml
        let cfg: crate::config::Config = toml::from_str(
            r#"
gpu_budget_gb = 60
[[local_servers]]
id = "qwen3-tts"
kind = "speech"
model = "qwen3-tts"
cwd = 'C:\work\local-ai\qwen3-tts'
command = '.venv\Scripts\python.exe'
args = ["server.py", "--host", "127.0.0.1", "--port", "8081"]
base_url = "http://127.0.0.1:8081/v1"
health = "http://127.0.0.1:8081/health"
gpu_gb = 6
idle_stop_minutes = 30
shared = true
"#,
        )
        .unwrap();
        let s = &cfg.local_servers[0];
        assert_eq!((s.kind, s.gpu_gb, s.idle_stop_minutes, s.concurrency, s.start_timeout_seconds), (Kind::Speech, 6.0, 30, 1, 600));
        check_all(&cfg.local_servers).unwrap();
        let back: crate::config::Config = toml::from_str(&toml::to_string_pretty(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
    }

    /// Slots in a given state, without processes.
    fn inner(budget: f64, slots: &[(&str, f64, Phase, u32, u64)]) -> Inner {
        let mut out = Inner { budget, slots: vec![] };
        for (id, gb, phase, in_flight, ago) in slots {
            let mut s = Slot::new(server(id, *gb));
            s.phase = phase.clone();
            s.in_flight = *in_flight;
            s.last_used = Instant::now() - Duration::from_secs(*ago);
            if *phase == Phase::Ready {
                let child =
                    Command::new(if cfg!(windows) { "cmd" } else { "true" }).args(if cfg!(windows) { &["/c", "exit"][..] } else { &[][..] }).spawn().unwrap();
                s.proc = Some(Arc::new(Proc { pid: child.id(), child: Mutex::new(child) }));
            }
            out.slots.push(s);
        }
        out
    }

    #[test]
    fn the_budget_stops_idle_servers_least_recently_used_first() {
        // the example of remo-rtx: Qwen4 idle, a picture asked for
        let g = inner(60.0, &[("qwen4", 41.0, Phase::Ready, 0, 10), ("tts", 6.0, Phase::Ready, 0, 5), ("image", 25.0, Phase::Stopped, 0, 0)]);
        assert_eq!(g.make_room(25.0, "image"), Some(vec![0]));
        // Qwen4 answers: the picture waits
        let g = inner(60.0, &[("qwen4", 41.0, Phase::Ready, 1, 10), ("tts", 6.0, Phase::Ready, 0, 5), ("image", 25.0, Phase::Stopped, 0, 0)]);
        assert_eq!(g.make_room(25.0, "image"), None);
        // TTS fits next to Qwen4
        let g = inner(60.0, &[("qwen4", 41.0, Phase::Ready, 1, 10), ("tts", 6.0, Phase::Stopped, 0, 5)]);
        assert_eq!(g.make_room(6.0, "tts"), Some(vec![]));
        // video next to an idle TTS and an idle picture model: the older one goes first, then more
        let g = inner(60.0, &[("tts", 6.0, Phase::Ready, 0, 100), ("image", 25.0, Phase::Ready, 0, 50), ("video", 44.0, Phase::Stopped, 0, 0)]);
        assert_eq!(g.make_room(44.0, "video"), Some(vec![0, 1]));
        // starting counts as loaded, and no budget is no limit
        let g = inner(60.0, &[("qwen4", 41.0, Phase::Starting, 0, 0)]);
        assert_eq!(g.make_room(25.0, "image"), None);
        assert!(inner(0.0, &[("qwen4", 41.0, Phase::Ready, 1, 0)]).fits(100.0));
    }

    /// A tiny local server: a shell script that serves `/health` and the chat endpoint.
    #[cfg(unix)]
    pub(crate) fn python_server(dir: &Path, port: u16) -> ServerConfig {
        let script = dir.join("server.py");
        std::fs::write(
            &script,
            r#"
import http.server, socketserver, sys, time
time.sleep(float(sys.argv[2]))
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200 if self.path == "/health" else 404); self.end_headers(); self.wfile.write(b"ok")
    def do_POST(self):
        n = int(self.headers.get("content-length", 0)); body = self.rfile.read(n)
        auth = self.headers.get("authorization", "")
        self.send_response(200); self.send_header("content-type", "audio/mpeg"); self.end_headers()
        self.wfile.write(b"ID3" + auth.encode() + b"|" + body)
    def log_message(self, *a): print("request", self.path, flush=True)
print("loading", flush=True)
# not http.server.HTTPServer: its bind looks up the host's name, which can hang for long on macOS
socketserver.TCPServer.allow_reuse_address = True
socketserver.TCPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
"#,
        )
        .unwrap();
        std::fs::write(dir.join("key.txt"), "local-secret\n").unwrap();
        ServerConfig {
            id: format!("fake{port}"),
            kind: Kind::Speech,
            model: format!("tts{port}"),
            command: "python3".into(),
            args: vec![script.display().to_string(), port.to_string(), "1".into()],
            cwd: dir.display().to_string(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            health: format!("http://127.0.0.1:{port}/health"),
            api_key_file: "key.txt".into(),
            gpu_gb: 6.0,
            start_timeout_seconds: 30,
            shared: true,
            ..Default::default()
        }
    }

    #[cfg(unix)]
    /// `n` different free ports (the listeners are held until all are chosen: macOS may give
    /// the same port to two binds in a row).
    pub(crate) fn free_ports<const N: usize>() -> [u16; N] {
        let held: Vec<_> = (0..N).map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap()).collect();
        std::array::from_fn(|i| held[i].local_addr().unwrap().port())
    }

    #[cfg(unix)]
    #[test]
    fn a_server_starts_on_demand_answers_and_stops() {
        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("agora-local-servers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [port] = free_ports();
        let cfg = python_server(&dir, port);
        let m = Manager::new();
        m.configure(10.0, std::slice::from_ref(&cfg));
        assert_eq!(m.list()[0].state, State::Stopped);
        let states = Mutex::new(vec![]);
        let lease = m.acquire(&cfg.model, &AtomicBool::new(false), &|s| states.lock().unwrap().push(s.to_string())).unwrap();
        assert_eq!(*states.lock().unwrap(), ["starting", "running"]);
        assert_eq!(m.list()[0].state, State::Working);
        assert_eq!(m.budget(), (6.0, 10.0));
        let got = Mutex::new((0u16, Vec::new(), None));
        forward(
            &lease.base_url,
            lease.api_key.as_deref(),
            "POST",
            "/audio/speech",
            &json_headers(),
            Some(b"{\"input\":\"Hoi\"}".to_vec()),
            &AtomicBool::new(false),
            &|p| {
                let mut g = got.lock().unwrap();
                match p {
                    Piece::Head { status, headers } => {
                        g.0 = status;
                        assert_eq!(headers["content-type"], "audio/mpeg");
                    }
                    Piece::Chunk(d) => g.1.extend(d),
                    Piece::End(e) => g.2 = e,
                }
            },
        );
        let (status, body, error) = got.into_inner().unwrap();
        assert_eq!((status, error), (200, None));
        assert_eq!(String::from_utf8(body).unwrap(), "ID3Bearer local-secret|{\"input\":\"Hoi\"}");
        drop(lease);
        assert_eq!(m.list()[0].state, State::Ready);
        assert_eq!(m.list()[0].requests_last_hour, 1);
        assert!(m.log(&cfg.id).contains("loading"));
        m.stop(&cfg.id);
        assert_eq!(m.list()[0].state, State::Stopped);
        assert!(!healthy(&cfg), "the process is gone");
        // a command that doesn't exist fails with a message, and the next request tries again
        // a second entry with the same id is left out
        m.configure(10.0, &[cfg.clone(), cfg.clone()]);
        assert_eq!(m.list().len(), 1);
        let mut broken = cfg.clone();
        broken.command = "/nonexistent/server".into();
        m.configure(10.0, &[broken.clone()]);
        let e = m.acquire(&broken.model, &AtomicBool::new(false), &|_| {}).err().unwrap();
        assert!(e.contains("can't be started"), "{e}");
        assert_eq!(m.list()[0].state, State::Failed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    fn json_headers() -> Value {
        serde_json::json!({ "content-type": "application/json" })
    }

    #[cfg(unix)]
    #[test]
    fn a_full_budget_makes_requests_wait_and_idle_servers_make_room() {
        if Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("agora-local-budget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [pa, pb] = free_ports();
        let a = python_server(&dir, pa);
        let b = python_server(&dir, pb);
        let m = Manager::new();
        m.configure(8.0, &[a.clone(), b.clone()]);
        let lease_a = m.acquire(&a.model, &AtomicBool::new(false), &|_| {}).unwrap();
        // b doesn't fit while a works: it is queued, then gets a's room once a is idle
        let states = Arc::new(Mutex::new(vec![]));
        let waiting = {
            let (m_model, heard) = (b.model.clone(), states.clone());
            let m = &m;
            std::thread::scope(|scope| {
                let t = scope
                    .spawn(move || m.acquire(&m_model, &AtomicBool::new(false), &|s| heard.lock().unwrap().push(s.to_string())).map(|l| l.base_url.clone()));
                std::thread::sleep(Duration::from_millis(1500));
                assert_eq!(*states.lock().unwrap(), ["queued"]);
                drop(lease_a);
                t.join().unwrap()
            })
        };
        assert_eq!(waiting.unwrap(), b.base_url);
        assert_eq!(*states.lock().unwrap(), ["queued", "starting", "running"]);
        let list = m.list();
        assert_eq!((list[0].state, list[1].state), (State::Stopped, State::Ready));
        drop(m);
        assert!(!healthy(&b), "dropping the manager stops its servers");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
