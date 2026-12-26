//! The app: what it knows ([`State`]), what happens in the background (worker threads that
//! talk to the server and report back as [`Event`]s), and the window's layout.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agora_core::api::{
    Attachment, ChatDetail, ChatSummary, Client, LoginStart, LoginState, Me, Message, Model, ProjectSummary, QueueChange, QueueInfo, SendMessage, User,
};
use agora_core::bridge::{Bridge, BridgeEvent};
use agora_core::commands::{self, Command};
use agora_core::config::{self, Config, Paths};
use agora_core::ollama::LocalModel;
use agora_core::protocol::{Call, Policy, Wanted, WorkspaceInfo};
use agora_core::tools::checkpoints::Changed;
use agora_core::tools::{ApprovalRequest, Approver, ConnectorState, Decision, Host, HostEvent};
use agora_core::update::{self, Release};
use serde_json::Value;

use crate::{account, markdown, theme};

/// What worker threads report to the window.
pub enum Event {
    LoginStarted(Result<LoginStart, String>),
    LoginDone(Result<(String, String, User), String>),
    /// Who is signed in and which models they may use; `Err(true)`: the sign-in isn't valid
    /// any more.
    Session(Result<(Me, Vec<Model>), (bool, String)>),
    Chats(Result<Vec<ChatSummary>, String>),
    /// time to load the chat list again
    ListDue,
    /// the list loaded again by itself, for this search and project
    ChatsPolled {
        search: String,
        project: String,
        chats: Option<Vec<ChatSummary>>,
    },
    Projects(Result<Vec<ProjectSummary>, String>),
    WslDistros(Result<Vec<String>, String>),
    /// The models of the Ollama on this computer, or why they can't be listed.
    OllamaModels(Result<Vec<LocalModel>, String>),
    /// A project was made here; with it, what couldn't be added of its files.
    ProjectCreated(Result<(ProjectSummary, Vec<String>), String>),
    /// Files chosen for the project being made.
    ProjectFiles(Vec<PathBuf>),
    /// a path chosen for the local server dialog
    ServerFormPath(crate::server_form::PathField, Option<PathBuf>),
    Chat(String, Result<ChatDetail, String>),
    /// A new chat got its id (its first message is on the way).
    ChatCreated(String),
    Stream {
        chat: String,
        event: Value,
    },
    StreamEnded {
        chat: String,
        error: Option<String>,
    },
    Bridge(BridgeEvent),
    Host(HostEvent),
    Approval(ApprovalRequest, Sender<Decision>),
    FolderPicked(Option<PathBuf>),
    Workspace(String, Result<WorkspaceInfo, String>),
    /// `running`, `stopped` or `removed`
    Container(Result<&'static str, String>),
    Notice(String),
    /// What the look for a new version found; `true`: asked for in the settings (otherwise
    /// at the start, where only a new version is worth telling).
    UpdateChecked(bool, Result<Option<Release>, String>),
    /// Bytes of the new version downloaded so far, and its size.
    UpdateProgress(u64, u64),
    /// The new version is in place (its version and the folder of its programs), or why not.
    UpdateInstalled(Result<(String, PathBuf), String>),
    /// The answers of a chat whose file changes can be undone.
    Changed(String, Vec<Changed>),
    /// Files chosen to go with the next message (or why one can't).
    Attached(Vec<Result<Attachment, String>>),
    /// File changes were undone (a line per file).
    Undone(Result<Vec<String>, String>),
    /// The open chat again from the server (after an answer, a branch, a waiting call).
    Refreshed(String, Result<ChatDetail, String>),
    /// the queue of a chat after a change (the text of a message given back when it failed)
    Queue(String, Result<QueueChange, String>, Option<String>),
    /// The chats with a tool call waiting for the person.
    Waiting(Vec<String>),
    /// What the composer offers besides the models: connected knowledge sources, tools of
    /// services, cloud environments (and the default one).
    Extras {
        sources: Vec<String>,
        mcp: Vec<String>,
        envs: Vec<(String, String)>,
        default_env: String,
    },
    /// A picture of a message, downloaded.
    Image(String, Result<Vec<u8>, String>),
    /// A page of the account window: what it shows.
    Account(account::Page, Result<Value, String>),
    /// A change made in the account window; then the page loads again.
    AccountDone(account::Page, Result<Value, String>),
    /// The chat changed on the server (renamed, pinned, moved, instructions).
    ChatUpdated(Result<agora_core::api::Chat, String>),
}

/// How a picture of a message is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum Picture {
    Loading,
    Ready(String),
    Failed(String),
}

/// What the answer stream is for.
enum Streamed {
    Send(SendMessage),
    /// the user message whose answer is written again
    Regenerate(String, SendMessage),
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Screen {
    #[default]
    SignIn,
    Main,
}

#[derive(Default)]
pub struct SignIn {
    pub server: String,
    pub busy: bool,
    /// the code to confirm in the browser
    pub pending: Option<LoginStart>,
    pub error: Option<String>,
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Connection {
    #[default]
    Connecting,
    Online,
    Offline(String),
}

/// The conversation on screen: the current branch, oldest message first.
#[derive(Default)]
pub struct OpenChat {
    /// `None`: a new chat nothing was sent in yet
    pub id: Option<String>,
    pub title: String,
    pub messages: Vec<Message>,
    /// the answer being written
    pub streaming: Option<String>,
    pub loading: bool,
    pub error: Option<String>,
    /// every message of the chat, all branches
    pub tree: Vec<Message>,
    /// the chat's own instructions
    pub system_prompt: String,
    pub project_id: Option<String>,
    pub pinned: bool,
    /// `/continue`: "continue" is sent whenever the answer stops, until then
    pub continue_until: Option<String>,
    /// `/schedule`: label, next, prompt
    pub schedule: Option<Value>,
    /// a sub-agent's chat: the chat that started it, and what the agent is (see `api::Chat::agent`)
    pub parent: Option<agora_core::api::ChatParent>,
    pub agent: Value,
    /// the answer being written waits for a free place on the server: how many are ahead
    pub queued: Option<u64>,
}

/// A tool call this computer ran (the side panel's activity list).
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub id: String,
    pub feature: String,
    pub summary: String,
    /// `running`, `ok`, `error` or `denied`
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum Container {
    #[default]
    Unknown,
    Starting,
    Running,
    Stopped,
    Failed(String),
}

/// Where updating the app itself stands.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum UpdateState {
    #[default]
    Unknown,
    Checking,
    /// this is the newest version
    Latest,
    Available(Release),
    /// bytes so far, size
    Downloading(u64, u64),
    /// installed into this folder: it runs from the next start
    Installed(String, PathBuf),
    Failed(String),
}

/// Everything the window draws.
#[derive(Default)]
pub struct State {
    /// a new version of the app, and look for one at the start
    pub update: UpdateState,
    pub update_check: bool,
    pub screen: Screen,
    pub signin: SignIn,
    pub server: String,
    pub me: Option<Me>,
    pub models: Vec<Model>,
    /// id of the model messages go to
    pub model: String,
    pub chats: Vec<ChatSummary>,
    /// the projects on the server the person can use
    pub projects: Vec<ProjectSummary>,
    /// id of the project whose chats are shown and new chats belong to; empty: all chats
    pub project: String,
    /// Windows: run dev containers (and connectors) inside WSL
    pub wsl: bool,
    pub wsl_distro: String,
    pub wsl_connectors: bool,
    /// the WSL distributions found, or why none
    pub wsl_distros: Option<Result<Vec<String>, String>>,
    /// where Ollama listens (empty: the usual place) and which of its models are shared
    pub ollama_url: String,
    pub shared_models: Vec<String>,
    /// start Ollama when it doesn't run
    pub ollama_autostart: bool,
    /// the models Ollama has, or why none
    pub ollama_models: Option<Result<Vec<LocalModel>, String>>,
    /// the address those were asked from
    pub ollama_asked: String,
    /// requests of other people the shared models are answering right now
    pub serving: usize,
    /// the model servers the app starts on demand, and the GPU memory they may use at once
    pub local_servers: Vec<agora_core::local_servers::ServerConfig>,
    pub gpu_budget_gb: f64,
    /// why a server couldn't be started by hand
    pub local_server_error: Option<String>,
    /// the dialog that adds or changes one
    pub server_form: Option<crate::server_form::ServerForm>,
    /// the server has projects (an older one doesn't)
    pub projects_known: bool,
    /// the project being made in the "New project" dialog
    pub new_project: Option<NewProject>,
    pub search: String,
    pub chat: OpenChat,
    pub input: String,
    pub focus_input: bool,
    pub web: bool,
    pub use_code: bool,
    /// work in the cloud environment on the server (instead of the dev container here)
    pub use_cloud: bool,
    pub use_browser: bool,
    pub use_connectors: HashSet<String>,
    pub connection: Connection,
    pub policy: Policy,
    pub workspace_path: String,
    pub workspace: Option<WorkspaceInfo>,
    pub workspace_error: Option<String>,
    pub recent_workspaces: Vec<String>,
    pub container: Container,
    pub container_log: VecDeque<String>,
    pub connectors: Vec<ConnectorState>,
    pub approvals: VecDeque<(ApprovalRequest, Sender<Decision>)>,
    pub activity: VecDeque<Activity>,
    pub notice: Option<String>,
    /// the chat a notice is about (its text, the chat's id): the notice links to it while it is shown
    pub notice_chat: Option<(String, String)>,
    pub settings_open: bool,
    pub confirm_delete: Option<(String, String)>,
    /// answers of the open chat whose file changes can be undone
    pub changed: Vec<Changed>,
    /// the answer whose file changes are about to be undone, and the files concerned
    pub confirm_undo: Option<(String, Vec<String>)>,
    pub undoing: bool,
    /// images and PDFs that go with the next message
    pub attachments: Vec<Attachment>,
    /// the slash commands usable now
    pub commands: Vec<Command>,
    pub help_open: bool,
    pub theme: String,
    pub browser_path: String,
    pub browser_headless: bool,
    pub side_open: bool,
    pub md: markdown::Cache,
    /// which chats the list shows: "", "unread", "pinned", "scheduled", "waiting"
    pub chat_filter: String,
    /// how the list is grouped (see `chat_list::GROUPINGS`), and the groups folded away
    pub chat_group: String,
    pub chat_folded: Vec<String>,
    /// chats with a tool call waiting for the person
    pub waiting: HashSet<String>,
    /// messages typed while an answer is written: sent together when it ends. Kept by the server
    /// (which sends them, also when the app is closed) when it can; otherwise here.
    pub queued: Vec<Queued>,
    /// what is queued waits to be sent by hand: the answer was stopped, or sending it failed
    pub held: bool,
    /// why it waits ("stopped", or what went wrong)
    pub held_why: Option<String>,
    /// the server keeps the open chat's queue (it gave one with the chat)
    pub server_queue: bool,
    /// a sent message being edited (a new branch): its id and text
    pub editing: Option<(String, String)>,
    /// search the connected knowledge sources
    pub knowledge: bool,
    /// use the tools of the person's services
    pub use_mcp: bool,
    /// how hard a thinking model thinks; `None`: the model's default
    pub effort: Option<String>,
    /// the cloud environment the chat works in (empty: the default)
    pub cloud_env: String,
    pub sources: Vec<String>,
    pub mcp_servers: Vec<String>,
    /// cloud environments: id and name
    pub cloud_envs: Vec<(String, String)>,
    pub default_env: String,
    /// the chat's instructions being edited
    pub instructions: Option<String>,
    /// a chat being renamed: id and title
    pub rename: Option<(String, String)>,
    pub pictures: HashMap<String, Picture>,
    /// the window that shows what went through the SSH bridge
    pub bridge_log_open: bool,
    /// the account window (usage, projects, cloud environments, devices, tokens, services)
    pub account: Option<account::Account>,
}

/// What the "New project" dialog holds.
#[derive(Default, Clone, PartialEq)]
pub struct NewProject {
    pub name: String,
    pub description: String,
    pub instructions: String,
    /// files to add: text of any kind, images, PDFs
    pub files: Vec<PathBuf>,
    pub busy: bool,
    pub error: Option<String>,
}

/// Asks in the window: the call's thread waits for the person's answer.
struct WindowApprover {
    tx: Mutex<Sender<Event>>,
    ctx: egui::Context,
}

impl Approver for WindowApprover {
    fn ask(&self, request: &ApprovalRequest, cancel: &AtomicBool) -> Decision {
        let (reply, answer) = mpsc::channel();
        if self.tx.lock().expect("approver").send(Event::Approval(request.clone(), reply)).is_err() {
            return Decision::Deny;
        }
        self.ctx.request_repaint();
        loop {
            match answer.recv_timeout(Duration::from_millis(150)) {
                Ok(d) => return d,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Decision::Deny,
                Err(mpsc::RecvTimeoutError::Timeout) if cancel.load(Ordering::SeqCst) => return Decision::Deny,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

pub struct App {
    paths: Option<Paths>,
    cfg: Config,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    ctx: egui::Context,
    client: Option<Client>,
    pub(crate) host: Arc<Host>,
    bridge: Option<Bridge>,
    /// ends the background polling of the signed-in session
    poll_stop: Arc<AtomicBool>,
    pub s: State,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, paths: Option<Paths>) -> App {
        let mut app = App::build(&cc.egui_ctx, paths);
        if app.cfg.signed_in()
            && let Some(paths) = &app.paths
            && let Some(token) = config::load_token(paths, &app.cfg.server)
        {
            app.connect(Client::new(&app.cfg.server, Some(token)));
        }
        update::clean_up();
        if !app.cfg.no_update_check {
            app.check_update(false);
        }
        app
    }

    /// The app without a server, showing `state` (screenshots).
    #[cfg(test)]
    pub fn with_state(cc: &eframe::CreationContext<'_>, state: State) -> App {
        let mut app = App::build(&cc.egui_ctx, None);
        app.s = state;
        app
    }

    fn build(ctx: &egui::Context, paths: Option<Paths>) -> App {
        theme::install(ctx);
        let cfg = paths.as_ref().map(Config::load).unwrap_or_default();
        agora_core::tools::wsl::set(cfg.wsl());
        theme::set_theme(ctx, &cfg.theme);
        let (tx, rx) = mpsc::channel();
        let approver = Arc::new(WindowApprover { tx: Mutex::new(tx.clone()), ctx: ctx.clone() });
        let host_paths = paths.clone().unwrap_or_else(|| {
            let dir = std::env::temp_dir().join("agora-desktop");
            Paths { config_dir: dir.join("config"), data_dir: dir.join("data") }
        });
        let host = {
            let (tx, ctx) = (Mutex::new(tx.clone()), ctx.clone());
            Arc::new(Host::new(host_paths, approver, move |e| {
                let _ = tx.lock().expect("host events").send(Event::Host(e));
                ctx.request_repaint();
            }))
        };
        host.set_browser(&cfg.browser_path, cfg.browser_headless);
        host.set_sharing(cfg.sharing());
        let s = State {
            ollama_url: cfg.ollama_url.clone(),
            shared_models: cfg.shared_models.clone(),
            ollama_autostart: cfg.ollama_autostart.0,
            local_servers: cfg.local_servers.clone(),
            gpu_budget_gb: cfg.gpu_budget_gb,
            update_check: !cfg.no_update_check,
            wsl: cfg.wsl,
            wsl_distro: cfg.wsl_distro.clone(),
            wsl_connectors: cfg.wsl_connectors,
            signin: SignIn { server: cfg.server.clone(), ..Default::default() },
            server: cfg.server.clone(),
            model: cfg.model.clone(),
            project: cfg.project.clone(),
            // the first chat belongs to it as well
            chat: OpenChat { project_id: Some(cfg.project.clone()).filter(|p| !p.is_empty()), ..Default::default() },
            chat_group: cfg.chat_group.clone(),
            chat_folded: cfg.chat_folded.clone(),
            workspace_path: cfg.workspace.clone(),
            recent_workspaces: cfg.recent_workspaces.clone(),
            theme: cfg.theme.clone(),
            browser_path: cfg.browser_path.clone(),
            browser_headless: cfg.browser_headless,
            use_code: true,
            use_browser: true,
            side_open: true,
            focus_input: true,
            ..Default::default()
        };
        App { paths, cfg, tx, rx, ctx: ctx.clone(), client: None, host, bridge: None, poll_stop: Arc::new(AtomicBool::new(false)), s }
    }

    pub fn client_ref(&self) -> Option<&Client> {
        self.client.as_ref()
    }

    pub fn ctx_ref(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn cfg_device_id(&self) -> String {
        self.cfg.device_id.clone()
    }

    /// Sends an event to the window from any thread.
    pub fn sender(&self) -> impl Fn(Event) + Send + 'static {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        move |e| {
            let _ = tx.send(e);
            ctx.request_repaint();
        }
    }

    /// Runs `work` on a thread; what it returns arrives as an event.
    pub(crate) fn spawn(&self, work: impl FnOnce() -> Event + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    pub(crate) fn save_config(&mut self) {
        self.cfg.chat_group = self.s.chat_group.clone();
        self.cfg.chat_folded = self.s.chat_folded.clone();
        self.cfg.model = self.s.model.clone();
        self.cfg.theme = self.s.theme.clone();
        self.cfg.browser_path = self.s.browser_path.clone();
        self.cfg.browser_headless = self.s.browser_headless;
        self.cfg.wsl = self.s.wsl;
        self.cfg.wsl_distro = self.s.wsl_distro.clone();
        self.cfg.wsl_connectors = self.s.wsl_connectors;
        self.cfg.ollama_url = self.s.ollama_url.trim().to_string();
        self.cfg.shared_models = self.s.shared_models.clone();
        self.cfg.ollama_autostart = agora_core::config::On(self.s.ollama_autostart);
        self.cfg.local_servers = self.s.local_servers.clone();
        self.cfg.gpu_budget_gb = self.s.gpu_budget_gb;
        self.cfg.no_update_check = !self.s.update_check;
        if let Some(paths) = &self.paths
            && let Err(e) = self.cfg.save(paths)
        {
            tracing::warn!("settings not saved: {e}");
        }
    }

    // ---- signing in and out ----

    pub fn start_login(&mut self) {
        let server = config::normalize_server(&self.s.signin.server);
        if server.is_empty() {
            self.s.signin.error = Some("Enter your organization's Agora address.".into());
            return;
        }
        self.s.signin.server = server.clone();
        self.s.signin.busy = true;
        self.s.signin.error = None;
        self.s.signin.pending = None;
        let cancel = Arc::new(AtomicBool::new(false));
        self.s.signin.cancel = Some(cancel.clone());
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let client = Client::new(&server, None);
            let send = |e: Event| {
                let _ = tx.send(e);
                ctx.request_repaint();
            };
            let start = match client.login_start(&agora_core::device_name()) {
                Ok(s) => s,
                Err(e) => return send(Event::LoginStarted(Err(e.to_string()))),
            };
            ctx.open_url(egui::OpenUrl::new_tab(&start.verify_url));
            send(Event::LoginStarted(Ok(start.clone())));
            let deadline = std::time::Instant::now() + Duration::from_secs(start.expires_in.max(60));
            loop {
                std::thread::sleep(Duration::from_secs(start.interval.clamp(1, 10)));
                if cancel.load(Ordering::SeqCst) {
                    return;
                }
                let done = match client.login_poll(&start.poll_token) {
                    Ok(LoginState::Pending) if std::time::Instant::now() < deadline => continue,
                    Ok(LoginState::Pending) | Ok(LoginState::Expired) => Err("The code expired before it was confirmed. Try again.".to_string()),
                    Ok(LoginState::Denied) => Err("The sign-in was refused in the browser.".to_string()),
                    Ok(LoginState::Approved { token, device_id, user }) => Ok((token, device_id, user)),
                    // the network may come back
                    Err(e) if e.status == 0 && std::time::Instant::now() < deadline => continue,
                    Err(e) => Err(e.to_string()),
                };
                return send(Event::LoginDone(done));
            }
        });
    }

    pub fn cancel_login(&mut self) {
        if let Some(c) = self.s.signin.cancel.take() {
            c.store(true, Ordering::SeqCst);
        }
        self.s.signin.busy = false;
        self.s.signin.pending = None;
    }

    /// Starts working with a server: loads the account and connects the bridge.
    fn connect(&mut self, client: Client) {
        self.s.screen = Screen::Main;
        self.s.server = client.server.clone();
        self.s.connection = Connection::Connecting;
        self.client = Some(client.clone());
        self.spawn({
            let client = client.clone();
            move || {
                let me = match client.me() {
                    Ok(me) if me.user.is_some() => me,
                    Ok(_) => return Event::Session(Err((true, "This device isn't signed in any more.".into()))),
                    Err(e) => return Event::Session(Err((e.unauthorized(), e.to_string()))),
                };
                match client.models() {
                    Ok(models) => Event::Session(Ok((me, models))),
                    Err(e) => Event::Session(Err((e.unauthorized(), e.to_string()))),
                }
            }
        });
        self.load_projects();
        self.load_chats();
        self.load_extras();
        self.start_polling(client.clone());
        let (tx, ctx) = (Mutex::new(self.tx.clone()), self.ctx.clone());
        self.bridge = Some(Bridge::start(client.ws_url(), client.token().unwrap_or_default().to_string(), self.host.clone(), move |e| {
            let _ = tx.lock().expect("bridge events").send(Event::Bridge(e));
            ctx.request_repaint();
        }));
    }

    /// Forgets the sign-in on this computer; `on_server` also signs the device out there.
    pub fn sign_out(&mut self, on_server: bool, message: Option<String>) {
        self.poll_stop.store(true, Ordering::SeqCst);
        self.bridge = None;
        self.host.shutdown();
        self.host.close_workspace();
        if let Some(client) = self.client.take()
            && on_server
        {
            let device = self.cfg.device_id.clone();
            std::thread::spawn(move || {
                let _ = client.sign_out(&device);
            });
        }
        if let Some(paths) = &self.paths {
            config::forget_token(paths, &self.cfg.server);
        }
        self.cfg.device_id.clear();
        self.save_config();
        let server = self.cfg.server.clone();
        let (theme, browser_path, browser_headless, recent) =
            (self.s.theme.clone(), self.s.browser_path.clone(), self.s.browser_headless, self.s.recent_workspaces.clone());
        self.s = State {
            signin: SignIn { server: server.clone(), error: message, ..Default::default() },
            server,
            theme,
            browser_path,
            browser_headless,
            recent_workspaces: recent,
            workspace_path: self.cfg.workspace.clone(),
            chat_group: self.cfg.chat_group.clone(),
            chat_folded: self.cfg.chat_folded.clone(),
            use_code: true,
            use_browser: true,
            side_open: true,
            ..Default::default()
        };
    }

    /// Every few seconds: which chats wait for the person, and the chat list again (answers being
    /// written, unread ones, sub-agents that started or ended).
    fn start_polling(&mut self, client: Client) {
        self.poll_stop.store(true, Ordering::SeqCst);
        let stop = Arc::new(AtomicBool::new(false));
        self.poll_stop = stop.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let mut tick = 0u32;
            while !stop.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_secs(5));
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Ok(chats) = client.waiting() {
                    let _ = tx.send(Event::Waiting(chats));
                    ctx.request_repaint();
                }
                tick += 1;
                if tick.is_multiple_of(2) {
                    let _ = tx.send(Event::ListDue);
                    ctx.request_repaint();
                }
            }
        });
    }

    /// Knowledge sources, tools of services and cloud environments, for the composer.
    pub fn load_extras(&mut self) {
        let Some(client) = self.client.clone() else { return };
        self.spawn(move || {
            let connected = |path: &str| -> Vec<String> {
                client
                    .get::<Vec<Value>>(path)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|c| c["connected"].as_bool().unwrap_or(false))
                    .map(|c| c["name"].as_str().unwrap_or_default().to_string())
                    .collect()
            };
            let (sources, mcp) = (connected("/connectors"), connected("/mcp-servers"));
            let cloud: Value = client.get("/cloud").unwrap_or_default();
            let envs = cloud["envs"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| (e["id"].as_str().unwrap_or_default().to_string(), e["name"].as_str().unwrap_or_default().to_string()))
                .collect();
            Event::Extras { sources, mcp, envs, default_env: cloud["defaultEnvId"].as_str().unwrap_or_default().to_string() }
        });
    }

    /// Downloads a picture of a message (an attachment, a made image) once.
    pub fn want_picture(&mut self, id: &str) {
        if id.is_empty() || self.s.pictures.contains_key(id) {
            return;
        }
        let Some(client) = self.client.clone() else { return };
        self.s.pictures.insert(id.to_string(), Picture::Loading);
        let id = id.to_string();
        self.spawn(move || Event::Image(id.clone(), client.bytes(&format!("/attachments/{id}")).map_err(|e| e.to_string())));
    }

    // ---- chats ----

    pub fn load_chats(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let (search, project) = (self.s.search.clone(), self.s.project.clone());
        self.spawn(move || Event::Chats(client.chats(&search, Some(&project)).map_err(|e| e.to_string())));
    }

    /// The list again by itself: nothing is said when that fails.
    fn poll_chats(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let (search, project) = (self.s.search.clone(), self.s.project.clone());
        self.spawn(move || {
            let chats = client.chats(&search, Some(&project)).ok();
            Event::ChatsPolled { search, project, chats }
        });
    }

    pub fn load_projects(&mut self) {
        let Some(client) = self.client.clone() else { return };
        self.spawn(move || Event::Projects(client.projects().map_err(|e| e.to_string())));
    }

    /// Makes the project of the "New project" dialog on the server, with its files.
    pub fn create_project(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let Some(p) = self.s.new_project.as_mut() else { return };
        if p.name.trim().is_empty() || p.busy {
            return;
        }
        p.busy = true;
        p.error = None;
        let p = p.clone();
        self.spawn(move || {
            Event::ProjectCreated(client.create_project(p.name.trim(), p.description.trim(), p.instructions.trim()).map_err(|e| e.to_string()).map(|made| {
                let failed = p.files.iter().filter_map(|f| client.add_project_file(&made.id, f).err()).collect();
                (made, failed)
            }))
        });
    }

    pub fn pick_project_files(&mut self) {
        self.spawn(move || Event::ProjectFiles(rfd::FileDialog::new().set_title("Files for the project").pick_files().unwrap_or_default()));
    }

    /// Shows the chats of a project (empty: all chats). New chats belong to it, and the folder
    /// last opened with it on this computer is opened again.
    pub fn choose_project(&mut self, id: &str) {
        if self.s.project == id {
            return;
        }
        self.s.project = id.to_string();
        self.cfg.project = id.to_string();
        self.save_config();
        if self.client.is_none() {
            return;
        }
        // what is typed for a chat not started yet stays
        let draft = if self.s.chat.id.is_none() { std::mem::take(&mut self.s.input) } else { String::new() };
        self.new_chat();
        self.s.input = draft;
        self.load_chats();
        match self.cfg.project_folders.get(id).cloned() {
            Some(folder) if folder != self.s.workspace_path && Path::new(&folder).is_dir() => self.open_workspace(&folder),
            Some(_) => {}
            // the folder that is open goes with a project that has none yet
            None if !id.is_empty() && self.s.workspace.is_some() => {
                self.cfg.project_folders.insert(id.to_string(), self.s.workspace_path.clone());
                self.save_config();
            }
            None => {}
        }
    }

    pub fn new_chat(&mut self) {
        let project = Some(self.s.project.clone()).filter(|p| !p.is_empty());
        self.s.chat = OpenChat { project_id: project, ..Default::default() };
        self.s.input.clear();
        self.s.editing = None;
        self.s.queued.clear();
        self.s.held = false;
        self.s.held_why = None;
        self.s.server_queue = false;
        self.s.focus_input = true;
    }

    /// A new chat in a project while the list goes on showing all chats. The folder that goes with
    /// the project on this computer is opened, as when the project is chosen.
    pub fn new_chat_in(&mut self, project: &str) {
        self.new_chat();
        self.s.chat.project_id = Some(project.to_string());
        if let Some(folder) = self.cfg.project_folders.get(project).cloned()
            && folder != self.s.workspace_path
            && Path::new(&folder).is_dir()
        {
            self.open_workspace(&folder);
        }
    }

    pub fn open_chat(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return };
        let title = self.s.chats.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_default();
        self.s.chat = OpenChat { id: Some(id.to_string()), title, loading: true, ..Default::default() };
        self.s.md.clear();
        self.s.changed.clear();
        self.load_changed();
        self.s.editing = None;
        self.s.queued.clear();
        self.s.held = false;
        self.s.held_why = None;
        self.s.server_queue = false;
        if let Some(c) = self.s.chats.iter_mut().find(|c| c.id == id) {
            c.unread = false;
        }
        let id = id.to_string();
        self.spawn(move || {
            let _ = client.mark_read(&id);
            Event::Chat(id.clone(), client.chat(&id).map_err(|e| e.to_string()))
        });
    }

    /// Loads the open chat again without leaving it.
    pub fn refresh_chat(&mut self) {
        let (Some(client), Some(id)) = (self.client.clone(), self.s.chat.id.clone()) else { return };
        self.spawn(move || {
            let _ = client.mark_read(&id);
            Event::Refreshed(id.clone(), client.chat(&id).map_err(|e| e.to_string()))
        });
    }

    /// Changes the open chat on the server (`title`, `pinned`, `systemPrompt`, `projectId`, …).
    pub fn update_chat(&mut self, id: &str, patch: Value) {
        let Some(client) = self.client.clone() else { return };
        let id = id.to_string();
        self.spawn(move || Event::ChatUpdated(client.update_chat(&id, &patch).map_err(|e| e.to_string())));
    }

    /// Merges `settings` into the open chat's settings on the server.
    fn patch_settings(&mut self, settings: Value) {
        if let Some(id) = self.s.chat.id.clone() {
            self.update_chat(&id, serde_json::json!({ "settings": settings }));
        }
    }

    /// What the composer's switches say, as a chat's settings.
    fn chat_settings(&self) -> Value {
        let mut v = serde_json::json!({ "webSearch": self.s.web, "knowledge": self.s.knowledge, "mcp": self.s.use_mcp, "cloud": self.s.use_cloud });
        if let Some(e) = &self.s.effort {
            v["effort"] = Value::String(e.clone());
        }
        if !self.s.cloud_env.is_empty() {
            v["cloudEnv"] = Value::String(self.s.cloud_env.clone());
        }
        v
    }

    /// The switches changed: the chat remembers them.
    pub fn switches_changed(&mut self) {
        let mut v = self.chat_settings();
        if self.s.effort.is_none() {
            v["effort"] = Value::Null;
        }
        self.patch_settings(v);
    }

    pub fn toggle_pin(&mut self, id: &str) {
        let pinned = self.s.chats.iter().find(|c| c.id == id).map(|c| c.pinned).unwrap_or(self.s.chat.pinned);
        if let Some(c) = self.s.chats.iter_mut().find(|c| c.id == id) {
            c.pinned = !pinned;
        }
        self.update_chat(id, serde_json::json!({ "pinned": !pinned }));
    }

    /// Moves the open chat into a project (`None`: out of it).
    pub fn set_chat_project(&mut self, project: Option<String>) {
        match self.s.chat.id.clone() {
            Some(id) => self.update_chat(&id, serde_json::json!({ "projectId": project })),
            None => self.choose_project(project.as_deref().unwrap_or_default()),
        }
        self.s.chat.project_id = project;
    }

    /// The siblings of a message (made by editing or writing again), oldest first.
    pub fn siblings(&self, m: &Message) -> Vec<String> {
        let mut out: Vec<&Message> = self.s.chat.tree.iter().filter(|x| x.parent_id == m.parent_id && x.role == m.role).collect();
        out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
        out.into_iter().map(|x| x.id.clone()).collect()
    }

    /// Shows another branch: the newest answer below `id`.
    pub fn show_branch(&mut self, id: &str) {
        if self.s.chat.streaming.is_some() {
            return;
        }
        let mut leaf = id.to_string();
        loop {
            let next = self.s.chat.tree.iter().filter(|m| m.parent_id.as_deref() == Some(leaf.as_str())).max_by(|a, b| a.created_at.cmp(&b.created_at));
            match next {
                Some(m) => leaf = m.id.clone(),
                None => break,
            }
        }
        self.s.chat.messages = branch_to(&self.s.chat.tree, Some(&leaf));
        self.load_changed();
        if let Some(chat) = self.s.chat.id.clone() {
            self.update_chat(&chat, serde_json::json!({ "leafId": leaf }));
        }
    }

    /// Writes an answer again (a new branch beside it).
    pub fn regenerate(&mut self, answer: &str) {
        let Some(parent) = self.s.chat.messages.iter().find(|m| m.id == answer).and_then(|m| m.parent_id.clone()) else { return };
        if self.s.chat.streaming.is_some() || self.s.chat.loading {
            return;
        }
        let msg = self.message_options(String::new(), None, None);
        self.start_stream(Streamed::Regenerate(parent, msg));
    }

    /// Sends an edited message: a new branch beside the old one.
    pub fn send_edit(&mut self) {
        let Some((id, text)) = self.s.editing.take() else { return };
        if text.trim().is_empty() || self.s.chat.streaming.is_some() {
            return;
        }
        let parent = self.s.chat.messages.iter().find(|m| m.id == id).and_then(|m| m.parent_id.clone());
        self.post_with(text.trim().to_string(), None, Some(parent));
    }

    /// Allows or declines a call of a server-side tool that waits for the person.
    pub fn decide_server(&mut self, call: &str, allow: bool) {
        let Some(client) = self.client.clone() else { return };
        let call = call.to_string();
        self.spawn(move || match client.decide(&call, allow) {
            Ok(()) => Event::Waiting(client.waiting().unwrap_or_default()),
            Err(e) => Event::Notice(e.to_string()),
        });
    }

    /// The open chat as Markdown, saved where the person says.
    pub fn export_chat(&mut self) {
        let title = if self.s.chat.title.is_empty() { "Chat".to_string() } else { self.s.chat.title.clone() };
        let mut out = format!("# {title}\n\n");
        for m in &self.s.chat.messages {
            let who = if m.role == "user" { "You".to_string() } else { m.model_name.clone().unwrap_or_else(|| "Assistant".into()) };
            out.push_str(&format!("## {who}\n\n{}\n\n", m.content.trim_end()));
        }
        let name: String =
            title.chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' { c } else { '_' }).collect::<String>().trim().to_string() + ".md";
        self.spawn(move || match rfd::FileDialog::new().set_title("Save the chat").set_file_name(&name).add_filter("Markdown", &["md"]).save_file() {
            Some(path) => match std::fs::write(&path, out) {
                Ok(()) => Event::Notice(format!("Saved to {}.", path.display())),
                Err(e) => Event::Notice(format!("{}: {e}", path.display())),
            },
            None => Event::Notice(String::new()),
        });
    }

    /// Finds out which answers of the open chat changed files (for "Undo").
    pub fn load_changed(&mut self) {
        let Some(chat) = self.s.chat.id.clone() else { return };
        let host = self.host.clone();
        self.spawn(move || Event::Changed(chat.clone(), host.changed(&chat)));
    }

    /// Asks before undoing the file changes of `message` and the answers after it.
    pub fn ask_undo(&mut self, message: &str) {
        let Some(at) = self.s.changed.iter().position(|c| c.message == message) else { return };
        let mut paths: Vec<String> = self.s.changed[at..].iter().flat_map(|c| c.paths.iter().cloned()).collect();
        paths.sort();
        paths.dedup();
        self.s.confirm_undo = Some((message.to_string(), paths));
    }

    pub fn undo(&mut self, message: &str) {
        let Some(chat) = self.s.chat.id.clone() else { return };
        let (host, message) = (self.host.clone(), message.to_string());
        self.s.undoing = true;
        self.spawn(move || Event::Undone(host.undo(&chat, &message)));
    }

    pub fn delete_chat(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return };
        if self.s.chat.id.as_deref() == Some(id) {
            self.new_chat();
        }
        self.s.chats.retain(|c| c.id != id);
        let (id, project) = (id.to_string(), self.s.project.clone());
        self.spawn(move || match client.delete_chat(&id) {
            Ok(()) => Event::Chats(client.chats("", Some(&project)).map_err(|e| e.to_string())),
            Err(e) => Event::Notice(e.to_string()),
        });
    }

    pub fn current_model(&self) -> Option<&Model> {
        self.s.models.iter().find(|m| m.id == self.s.model)
    }

    /// The tools of this computer the next answer may use.
    pub fn wanted(&self) -> Option<Wanted> {
        let p = &self.s.policy;
        let cloud = self.s.use_cloud && p.cloud;
        let code = !cloud && self.s.use_code && p.code.is_some() && self.s.workspace.is_some();
        let browser = self.s.use_browser && p.browser.is_some();
        let connectors: Vec<String> = p.connectors.iter().filter(|c| self.s.use_connectors.contains(&c.id)).map(|c| c.id.clone()).collect();
        if !code && !cloud && !browser && connectors.is_empty() {
            return None;
        }
        let workspace = if code { self.host.workspace_info().or_else(|| self.s.workspace.clone()) } else { None };
        Some(Wanted { code, browser, connectors, workspace, cloud })
    }

    /// Finds the slash commands again (the policy, the project or the files may have changed).
    pub fn load_commands(&mut self) {
        let project = self.s.workspace.is_some().then(|| PathBuf::from(&self.s.workspace_path));
        let personal = self.paths.as_ref().map(|p| p.config_dir.join("commands")).unwrap_or_default();
        self.s.commands = commands::available(&self.s.policy, project.as_deref(), &personal);
    }

    /// Lets the person choose images and PDFs for the next message.
    pub fn pick_files(&mut self) {
        self.spawn(move || {
            let files = rfd::FileDialog::new()
                .set_title("Attach images or PDFs")
                .add_filter("Images and PDFs", &["png", "jpg", "jpeg", "gif", "webp", "pdf"])
                .pick_files()
                .unwrap_or_default();
            Event::Attached(files.iter().map(|p| Attachment::from_file(p)).collect())
        });
    }

    /// Files dropped on the window go with the next message.
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>) {
        self.spawn(move || Event::Attached(paths.iter().map(|p| Attachment::from_file(p)).collect()));
    }

    /// What the app does itself for a slash command.
    fn act(&mut self, name: &str, args: &str) {
        match name {
            "help" => self.s.help_open = true,
            "new" => self.new_chat(),
            "compact" => {
                if self.s.chat.messages.is_empty() {
                    self.s.notice = Some("There is nothing to summarize yet.".into());
                } else {
                    self.post("/compact".into(), Some("compact".into()));
                }
            }
            "undo" => match self.s.changed.last().map(|c| c.message.clone()) {
                Some(message) => self.ask_undo(&message),
                None => self.s.notice = Some("No file changes of this chat are kept for undoing.".into()),
            },
            "rename" => match (self.s.chat.id.clone(), args.trim()) {
                (Some(id), t) if !t.is_empty() => {
                    self.s.chat.title = t.to_string();
                    self.update_chat(&id, serde_json::json!({ "title": t }));
                }
                (Some(id), _) => self.s.rename = Some((id, self.s.chat.title.clone())),
                (None, _) => self.s.notice = Some("Start the chat first.".into()),
            },
            "retry" => match self.s.chat.messages.last().filter(|m| m.role == "assistant").map(|m| m.id.clone()) {
                Some(id) if self.s.chat.streaming.is_none() => self.regenerate(&id),
                _ => self.s.notice = Some("There is no answer to write again.".into()),
            },
            "stop" => {
                if self.s.chat.streaming.is_some() {
                    self.stop();
                } else {
                    self.s.notice = Some("Nothing is being written.".into());
                }
            }
            "web" => {
                self.s.web = !matches!(args.trim().to_lowercase().as_str(), "off" | "no" | "0");
                self.switches_changed();
                self.s.notice = Some(format!("Web search is {}.", if self.s.web { "on" } else { "off" }));
            }
            "effort" => {
                let e = args.trim().to_lowercase();
                self.s.effort = EFFORTS.contains(&e.as_str()).then_some(e);
                self.switches_changed();
                self.s.notice = Some(match &self.s.effort {
                    Some(e) => format!("Thinking effort: {e}."),
                    None => "Thinking effort: the model's default.".into(),
                });
            }
            "project" => {
                let q = args.trim().to_lowercase();
                if q == "none" || q == "no" {
                    self.set_chat_project(None);
                } else {
                    let found = self
                        .s
                        .projects
                        .iter()
                        .find(|p| p.name.to_lowercase() == q)
                        .or_else(|| self.s.projects.iter().find(|p| !q.is_empty() && p.name.to_lowercase().contains(&q)))
                        .map(|p| (p.id.clone(), p.name.clone()));
                    match found {
                        Some((id, name)) => {
                            self.set_chat_project(Some(id));
                            self.s.notice = Some(format!("The chat is in the project {name} now."));
                        }
                        None => self.s.notice = Some(format!("No project matches “{}”.", args.trim())),
                    }
                }
            }
            "continue" => self.set_continue(args),
            "schedule" => self.set_schedule(args),
            "instructions" => self.s.instructions = Some(self.s.chat.system_prompt.clone()),
            "export" => self.export_chat(),
            "pin" => match self.s.chat.id.clone() {
                Some(id) => {
                    self.s.chat.pinned = !self.s.chat.pinned;
                    self.toggle_pin(&id);
                }
                None => self.s.notice = Some("Start the chat first.".into()),
            },
            "model" => {
                let wanted = args.to_lowercase();
                let found =
                    self.s.models.iter().find(|m| !wanted.is_empty() && (m.name.to_lowercase().contains(&wanted) || m.model.to_lowercase().contains(&wanted)));
                match found.map(|m| (m.id.clone(), m.name.clone())) {
                    Some((id, name)) => {
                        self.s.model = id;
                        self.save_config();
                        self.s.notice = Some(format!("Messages go to {name} now."));
                    }
                    None => {
                        let names: Vec<&str> = self.s.models.iter().map(|m| m.name.as_str()).collect();
                        self.s.notice = Some(format!("/model <name> — your models: {}.", names.join(", ")));
                    }
                }
            }
            _ => {}
        }
    }

    pub fn send(&mut self) {
        let content = self.s.input.trim_end().to_string();
        if self.s.chat.loading {
            return;
        }
        // a slash command: the app acts, or the command's prompt is sent
        if let Some((name, args)) = commands::parse(content.trim()) {
            self.load_commands();
            if let Some(cmd) = self.s.commands.iter().find(|c| c.name == name).cloned() {
                match cmd.prompt {
                    Some(_) if self.s.chat.streaming.is_some() => {}
                    Some(prompt) => {
                        self.s.input.clear();
                        self.post(commands::expand(&prompt, args), None);
                        return;
                    }
                    None => {
                        self.s.input.clear();
                        self.act(&name, args);
                        return;
                    }
                }
            }
        }
        let busy = self.s.chat.streaming.is_some();
        // the server keeps the queue: it sends it when the answer ends (at once when none is written)
        if self.s.server_queue
            && (busy || !self.s.queued.is_empty())
            && let Some(chat) = self.s.chat.id.clone()
        {
            self.s.input.clear();
            self.enqueue(chat, content, !busy);
            return;
        }
        // while an answer is written: sent together when it ends
        if busy {
            if !content.trim().is_empty() {
                self.s.queued.push(Queued { id: None, text: content, files: 0 });
                self.s.input.clear();
            }
            return;
        }
        self.s.input.clear();
        if !self.s.queued.is_empty() {
            self.send_queued(Some(content));
            return;
        }
        self.post(content, None);
    }

    /// Puts a message (with the files attached) in the server's queue of the chat.
    fn enqueue(&mut self, chat: String, content: String, now: bool) {
        let Some(client) = self.client.clone() else { return };
        let msg = self.message_options(content.clone(), None, None);
        self.s.attachments.clear();
        self.spawn(move || Event::Queue(chat.clone(), client.queue_add(&chat, &msg, now).map_err(|e| e.to_string()), Some(content)));
    }

    /// Sends what is queued (and `more`) as one message.
    pub fn send_queued(&mut self, more: Option<String>) {
        if self.s.server_queue {
            let (Some(client), Some(chat)) = (self.client.clone(), self.s.chat.id.clone()) else { return };
            self.spawn(move || Event::Queue(chat.clone(), client.queue_send(&chat).map_err(|e| e.to_string()), None));
            return;
        }
        let mut all: Vec<String> = std::mem::take(&mut self.s.queued).into_iter().map(|q| q.text).collect();
        all.extend(more);
        self.s.held = false;
        self.s.held_why = None;
        let text = all.into_iter().filter(|t| !t.trim().is_empty()).collect::<Vec<_>>().join("\n\n");
        if !text.is_empty() || !self.s.attachments.is_empty() {
            self.post(text, None);
        }
    }

    /// Takes the `n`th message out of the queue.
    pub fn unqueue(&mut self, n: usize) {
        let Some(q) = self.s.queued.get(n) else { return };
        if let (true, Some(item), Some(client), Some(chat)) = (self.s.server_queue, q.id.clone(), self.client.clone(), self.s.chat.id.clone()) {
            self.spawn(move || Event::Queue(chat.clone(), client.queue_remove(&chat, &item).map_err(|e| e.to_string()), None));
            return;
        }
        self.s.queued.remove(n);
        if self.s.queued.is_empty() {
            self.s.held = false;
            self.s.held_why = None;
        }
    }

    /// The server's queue of the open chat.
    fn show_queue(&mut self, q: &QueueInfo) {
        self.s.server_queue = true;
        self.s.queued = q.items.iter().map(|i| Queued { id: Some(i.id.clone()), text: i.text.clone(), files: i.files.len() }).collect();
        self.s.held = q.held.is_some();
        self.s.held_why = q.held.clone();
    }

    /// Whether the server is about to send the open chat's queue (the app then looks for the answer).
    fn queue_goes(&self) -> bool {
        self.s.server_queue && !self.s.queued.is_empty() && !self.s.held && self.s.chat.streaming.is_none() && !self.s.chat.loading
    }

    /// The options of the next message: model, switches, the tools of this computer.
    fn message_options(&mut self, content: String, command: Option<String>, parent: Option<Option<String>>) -> SendMessage {
        let model = self.current_model().cloned();
        SendMessage {
            content,
            parent_id: parent.unwrap_or_else(|| self.s.chat.messages.iter().rev().find(|m| m.role == "assistant").map(|m| m.id.clone())),
            model_id: Some(self.s.model.clone()),
            web_search: self.s.web && model.as_ref().is_some_and(|m| m.web_search),
            knowledge: self.s.knowledge && !self.s.sources.is_empty(),
            mcp: self.s.use_mcp && !self.s.mcp_servers.is_empty() && model.as_ref().is_none_or(|m| m.tools),
            effort: self.s.effort.clone().filter(|_| model.as_ref().is_some_and(|m| m.reasoning)),
            desktop: if command.is_some() { None } else { self.wanted() },
            attachments: if command.is_some() { vec![] } else { std::mem::take(&mut self.s.attachments) },
            command,
        }
    }

    /// Sends `content` in the open chat (`command`: what the server does instead of answering).
    fn post(&mut self, content: String, command: Option<String>) {
        self.post_with(content, command, None);
    }

    /// … below `parent` (`Some(None)`: as the chat's first message), not the last answer.
    fn post_with(&mut self, content: String, command: Option<String>, parent: Option<Option<String>>) {
        if (content.trim().is_empty() && self.s.attachments.is_empty()) || self.s.chat.streaming.is_some() || self.s.chat.loading {
            return;
        }
        if self.s.model.is_empty() {
            self.s.notice = Some("Choose a model first.".into());
            return;
        }
        let msg = self.message_options(content, command, parent);
        self.start_stream(Streamed::Send(msg));
    }

    fn start_stream(&mut self, what: Streamed) {
        let Some(client) = self.client.clone() else { return };
        self.s.chat.error = None;
        // shown until the server's `start` event replaces it
        self.s.chat.streaming = Some(String::new());
        let chat_id = self.s.chat.id.clone();
        let project = self.s.chat.project_id.clone().unwrap_or_default();
        let (instructions, settings) = (self.s.chat.system_prompt.clone(), self.chat_settings());
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let send = |e: Event| {
                let _ = tx.send(e);
                ctx.request_repaint();
            };
            let model = match &what {
                Streamed::Send(m) | Streamed::Regenerate(_, m) => m.model_id.clone(),
            };
            let chat = match chat_id {
                Some(id) => id,
                None => match client.create_chat_with(model.as_deref(), Some(&project), Some(&instructions), &settings) {
                    Ok(c) => {
                        send(Event::ChatCreated(c.id.clone()));
                        c.id
                    }
                    Err(e) => return send(Event::StreamEnded { chat: String::new(), error: Some(e.to_string()) }),
                },
            };
            let on_event = |ev: &Value| {
                send(Event::Stream { chat: chat.clone(), event: ev.clone() });
                true
            };
            let result = match &what {
                Streamed::Send(msg) => client.send(&chat, msg, on_event),
                Streamed::Regenerate(parent, msg) => client.regenerate(&chat, parent, msg, on_event),
            };
            send(Event::StreamEnded { chat, error: result.err().map(|e| e.to_string()) });
        });
    }

    /// `/continue 5h`: "continue" is sent whenever the answer stops, until then; `off` ends it.
    fn set_continue(&mut self, args: &str) {
        let Some(id) = self.s.chat.id.clone() else {
            self.s.notice = Some("Start the chat first.".into());
            return;
        };
        let a = args.trim().to_lowercase();
        let until = if matches!(a.as_str(), "off" | "stop" | "no" | "0") {
            None
        } else {
            match parse_duration(&a) {
                Some(d) => Some((chrono::Utc::now() + d).to_rfc3339()),
                None => {
                    self.s.notice = Some("Give a time up to 48h, e.g. /continue 5h or /continue 60m.".into());
                    return;
                }
            }
        };
        self.update_chat(&id, serde_json::json!({ "settings": { "continueUntil": until } }));
        self.s.notice = Some(match &until {
            Some(t) => format!("Sends “continue” whenever the answer stops, until {}.", clock(t)),
            None => "/continue is off.".into(),
        });
        self.s.chat.continue_until = until.clone();
        if until.is_some() && self.s.chat.streaming.is_none() && self.s.chat.messages.last().is_some_and(|m| m.role == "assistant") {
            self.post("continue".into(), None);
        }
    }

    /// `/schedule daily 08:00 …`: the server sends the prompt in this chat on a schedule.
    fn set_schedule(&mut self, args: &str) {
        let Some(client) = self.client.clone() else { return };
        let word = args.trim().to_lowercase();
        let chat = self.s.chat.id.clone();
        if word.is_empty() {
            self.s.notice = Some(match &self.s.chat.schedule {
                Some(s) => format!(
                    "{}, next {}: “{}”",
                    s["label"].as_str().unwrap_or_default(),
                    clock(s["next"].as_str().unwrap_or_default()),
                    s["prompt"].as_str().unwrap_or_default()
                ),
                None => "Say when and what, e.g. /schedule daily 08:00 Summarize the news".into(),
            });
            return;
        }
        if matches!(word.as_str(), "off" | "stop" | "remove" | "delete" | "no") {
            let Some(chat) = chat.filter(|_| self.s.chat.schedule.is_some()) else {
                self.s.notice = Some("This chat has no schedule.".into());
                return;
            };
            self.s.chat.schedule = None;
            self.spawn(move || match client.delete_schedule(&chat) {
                Ok(()) => Event::Notice("The schedule is removed.".into()),
                Err(e) => Event::Notice(e.to_string()),
            });
            return;
        }
        if matches!(word.as_str(), "run" | "now") {
            match self.s.chat.schedule.as_ref().and_then(|s| s["prompt"].as_str()).map(String::from) {
                Some(prompt) => self.post(prompt, None),
                None => self.s.notice = Some("This chat has no schedule.".into()),
            }
            return;
        }
        let text = args.trim().to_string();
        let tz = iana_time_zone();
        let (model, project, instructions, settings) =
            (Some(self.s.model.clone()), self.s.chat.project_id.clone().unwrap_or_default(), self.s.chat.system_prompt.clone(), self.chat_settings());
        let empty = self.s.chat.messages.is_empty();
        self.spawn(move || {
            let id = match chat {
                Some(id) => id,
                None => match client.create_chat_with(model.as_deref(), Some(&project), Some(&instructions), &settings) {
                    Ok(c) => c.id,
                    Err(e) => return Event::Notice(e.to_string()),
                },
            };
            match client.set_schedule(&id, &text, &tz) {
                Ok(s) => {
                    if empty {
                        let t: String = s["prompt"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ").chars().take(60).collect();
                        let _ = client.update_chat(&id, &serde_json::json!({ "title": t }));
                    }
                    let _ = s;
                    Event::Refreshed(id.clone(), client.chat(&id).map_err(|e| e.to_string()))
                }
                Err(e) => Event::Notice(e.to_string()),
            }
        });
    }

    pub fn stop(&mut self) {
        // what is queued waits for the person (the server holds it too)
        if !self.s.queued.is_empty() {
            self.s.held = true;
            self.s.held_why = Some("stopped".into());
        }
        let (Some(client), Some(id)) = (self.client.clone(), self.s.chat.streaming.clone().filter(|id| !id.is_empty())) else { return };
        std::thread::spawn(move || {
            let _ = client.stop(&id);
        });
    }

    /// Follows an answer that was being written when the chat was opened.
    fn follow(&mut self, chat: String, message: String) {
        let Some(client) = self.client.clone() else { return };
        self.s.chat.streaming = Some(message.clone());
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let send = |e: Event| {
                let _ = tx.send(e);
                ctx.request_repaint();
            };
            let result = client.follow(&message, |ev| {
                send(Event::Stream { chat: chat.clone(), event: ev.clone() });
                true
            });
            send(Event::StreamEnded { chat, error: result.err().map(|e| e.to_string()) });
        });
    }

    // ---- the project folder ----

    pub fn pick_folder(&mut self) {
        let start = Some(self.s.workspace_path.clone()).filter(|p| !p.is_empty());
        self.spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("Open a project folder");
            if let Some(dir) = start {
                dialog = dialog.set_directory(dir);
            }
            Event::FolderPicked(dialog.pick_folder())
        });
    }

    pub fn open_workspace(&mut self, path: &str) {
        self.s.workspace_error = None;
        self.s.container = Container::Unknown;
        self.s.container_log.clear();
        let (host, path) = (self.host.clone(), path.to_string());
        self.spawn(move || {
            // the policy reaches the tools a moment after the window
            for _ in 0..30 {
                if host.policy().desktop {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Event::Workspace(path.clone(), host.open_workspace(Path::new(&path)))
        });
    }

    pub fn close_workspace(&mut self) {
        self.host.close_workspace();
        self.s.workspace = None;
        self.s.workspace_path.clear();
        self.s.workspace_error = None;
        self.s.container = Container::Unknown;
        self.cfg.open_workspace("");
        self.save_config();
    }

    pub fn start_container(&mut self) {
        self.s.container = Container::Starting;
        let host = self.host.clone();
        self.spawn(move || Event::Container(host.start_workspace().map(|_| "running")));
    }

    pub fn stop_container(&mut self, remove: bool) {
        let host = self.host.clone();
        self.spawn(move || Event::Container(host.stop_workspace(remove).map(|_| if remove { "removed" } else { "stopped" })));
    }

    /// Opens or closes the SSH bridge, and tells the server.
    pub fn set_ssh_bridge(&mut self, open: bool) {
        if open {
            self.host.open_ssh();
        } else {
            self.host.close_ssh();
        }
        if let Some(b) = &self.bridge {
            b.announce_ssh();
        }
    }

    pub fn restart_connector(&mut self, id: &str) {
        let (host, id) = (self.host.clone(), id.to_string());
        // the bridge is told the tools again once the server restarted
        let Some(bridge) = &self.bridge else { return };
        let tools = Arc::new(Mutex::new(None));
        let out = tools.clone();
        let handle = std::thread::spawn(move || {
            *out.lock().expect("tools") = Some(host.restart_connector(&id));
        });
        // connectors answer `initialize` quickly or not at all; the window waits briefly
        let _ = handle.join();
        if let Some(t) = tools.lock().expect("tools").take() {
            bridge.send_tools(&t);
        }
    }

    pub fn apply_settings(&mut self) {
        theme::set_theme(&self.ctx, &self.s.theme);
        self.host.set_browser(&self.s.browser_path, self.s.browser_headless);
        self.save_config();
        if self.cfg.sharing() != self.host.sharing() {
            self.host.set_sharing(self.cfg.sharing());
            if let Some(bridge) = &self.bridge {
                bridge.announce_models();
            }
        }
        // where our tools run changed: the project's container is another one now, and the
        // connectors start again where they should
        let wsl = self.cfg.wsl();
        if wsl != agora_core::tools::wsl::get() {
            agora_core::tools::wsl::set(wsl);
            if self.s.workspace.is_some() || self.s.workspace_error.is_some() {
                let path = self.s.workspace_path.clone();
                self.open_workspace(&path);
            }
            for id in self.s.connectors.iter().map(|c| c.id.clone()).collect::<Vec<_>>() {
                self.restart_connector(&id);
            }
        }
    }

    /// Looks up the WSL distributions for the settings.
    pub fn load_wsl_distros(&mut self) {
        self.spawn(|| Event::WslDistros(agora_core::tools::wsl::distros()));
    }

    /// Asks Ollama for its models, for the settings.
    /// Starts Ollama first if it doesn't run and autostart is on (`by_hand`: Start was pressed).
    pub fn load_ollama_models_with(&mut self, by_hand: bool) {
        let url = self.s.ollama_url.clone();
        self.s.ollama_models = None;
        self.s.ollama_asked = url.clone();
        // as the settings show it now (saved at the end of the frame)
        let sharing = agora_core::ollama::Sharing { url: url.clone(), autostart: self.s.ollama_autostart, ..self.host.sharing() };
        let host = self.host.clone();
        self.spawn(move || {
            let ollama = host.ollama();
            let started = if by_hand { ollama.start(&sharing) } else { ollama.ensure(&sharing) };
            Event::OllamaModels(started.and_then(|()| agora_core::ollama::list(&url)))
        });
    }

    pub fn load_ollama_models(&mut self) {
        self.load_ollama_models_with(false);
    }

    // ---- updating the app ----

    /// Looks for a new version on GitHub; `asked`: from the settings.
    pub fn check_update(&mut self, asked: bool) {
        if asked {
            self.s.update = UpdateState::Checking;
        }
        self.spawn(move || Event::UpdateChecked(asked, update::check().map_err(|e| format!("{e:#}"))));
    }

    /// Downloads the new version and puts it in place of this one.
    pub fn install_update(&mut self) {
        let UpdateState::Available(release) = self.s.update.clone() else { return };
        self.s.update = UpdateState::Downloading(0, release.zip.as_ref().map_or(0, |z| z.size));
        let send = self.sender();
        std::thread::spawn(move || {
            let mut last = 0;
            let result = update::install(&release, |done, size| {
                // a repaint per percent is plenty
                let pct = (done * 100).checked_div(size);
                if pct != Some(last) {
                    last = pct.unwrap_or(0);
                    send(Event::UpdateProgress(done, size));
                }
            });
            send(Event::UpdateInstalled(result.map(|dir| (release.version.clone(), dir)).map_err(|e| format!("{e:#}"))));
        });
    }

    /// Starts the new version and closes this one.
    pub fn restart_after_update(&mut self) {
        let UpdateState::Installed(_, dir) = &self.s.update else { return };
        match update::restart(dir, "agora-desktop") {
            Ok(()) => self.ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.s.notice = Some(format!("{e:#}")),
        }
    }

    // ---- events ----

    fn pump(&mut self) {
        while let Ok(event) = self.rx.try_recv() {
            self.handle(event);
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::LoginStarted(Ok(start)) => self.s.signin.pending = Some(start),
            Event::LoginStarted(Err(e)) | Event::LoginDone(Err(e)) => {
                self.s.signin.busy = false;
                self.s.signin.pending = None;
                self.s.signin.error = Some(e);
            }
            Event::LoginDone(Ok((token, device_id, user))) => {
                let server = self.s.signin.server.clone();
                self.s.signin = SignIn { server: server.clone(), ..Default::default() };
                self.cfg.server = server.clone();
                self.cfg.device_id = device_id;
                self.cfg.user_name = user.name.clone();
                self.cfg.user_email = user.email.clone().unwrap_or_default();
                if let Some(paths) = &self.paths
                    && let Err(e) = config::store_token(paths, &server, &token)
                {
                    self.s.notice = Some(format!("The sign-in couldn't be saved ({e}); you'll be asked again next time."));
                }
                self.save_config();
                self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                self.connect(Client::new(&server, Some(token)));
            }
            Event::Session(Ok((me, models))) => {
                if !self.s.models.iter().any(|m| m.id == self.s.model) || self.s.model.is_empty() {
                    let preferred = [Some(self.s.model.clone()), me.default_model_id.clone()];
                    self.s.model = preferred
                        .into_iter()
                        .flatten()
                        .find(|id| models.iter().any(|m| &m.id == id))
                        .or_else(|| models.first().map(|m| m.id.clone()))
                        .unwrap_or_default();
                }
                self.s.models = models;
                self.s.me = Some(me);
            }
            Event::Session(Err((true, _))) => self.sign_out(false, Some("This computer was signed out. Sign in again.".into())),
            Event::Session(Err((false, e))) => self.s.notice = Some(e),
            Event::Chats(Ok(chats)) => self.s.chats = chats,
            Event::Chats(Err(e)) => self.s.notice = Some(e),
            Event::ListDue => self.poll_chats(),
            Event::ChatsPolled { search, project, chats } => {
                // (not when another search or project was chosen meanwhile)
                if let Some(chats) = chats.filter(|_| search == self.s.search && project == self.s.project) {
                    self.s.chats = chats;
                }
            }
            Event::WslDistros(found) => self.s.wsl_distros = Some(found),
            Event::OllamaModels(found) => self.s.ollama_models = Some(found),
            Event::ProjectCreated(Ok((made, failed))) => {
                self.s.new_project = None;
                if !self.s.projects.iter().any(|p| p.id == made.id) {
                    self.s.projects.push(made.clone());
                }
                self.choose_project(&made.id);
                self.load_projects();
                if !failed.is_empty() {
                    self.s.notice = Some(format!("The project was made, but not every file could be added. {}", failed.join(" ")));
                }
            }
            Event::ProjectCreated(Err(e)) => {
                if let Some(p) = self.s.new_project.as_mut() {
                    p.busy = false;
                    p.error = Some(e);
                }
            }
            Event::ServerFormPath(field, path) => {
                if let Some(path) = path {
                    self.server_form_path(field, path);
                }
            }
            Event::ProjectFiles(files) => {
                if let Some(p) = self.s.new_project.as_mut() {
                    for f in files {
                        if !p.files.contains(&f) {
                            p.files.push(f);
                        }
                    }
                }
            }
            Event::Projects(Ok(projects)) => {
                self.s.projects_known = true;
                self.s.projects = projects;
                // a project that is gone, or no longer shared: back to all chats
                if !self.s.project.is_empty() && !self.s.projects.iter().any(|p| p.id == self.s.project) {
                    self.choose_project("");
                }
            }
            // a server without projects: the app works as before
            Event::Projects(Err(_)) => {
                self.s.projects_known = false;
                self.s.projects.clear();
            }
            Event::Chat(id, result) => {
                if self.s.chat.id.as_deref() != Some(&id) {
                    return;
                }
                self.s.chat.loading = false;
                match result {
                    Ok(detail) => {
                        self.s.chat.title = detail.chat.title.clone();
                        if let Some(m) = detail.chat.model_id.clone().filter(|m| self.s.models.iter().any(|x| &x.id == m)) {
                            self.s.model = m;
                        }
                        // the chat's switches
                        let st = &detail.chat.settings;
                        let flag = |k: &str, d: bool| st[k].as_bool().unwrap_or(d);
                        self.s.web = flag("webSearch", self.s.web);
                        self.s.knowledge = flag("knowledge", self.s.knowledge);
                        self.s.use_mcp = flag("mcp", self.s.use_mcp);
                        self.s.use_cloud = flag("cloud", self.s.use_cloud);
                        self.s.effort = st["effort"].as_str().map(String::from);
                        self.s.cloud_env = st["cloudEnv"].as_str().unwrap_or_default().to_string();
                        self.take_detail(&detail);
                        if let Some(live) = self.s.chat.messages.last().filter(|m| detail.live.contains(&m.id)).map(|m| m.id.clone()) {
                            self.follow(id, live);
                        }
                    }
                    Err(e) => self.s.chat.error = Some(e),
                }
            }
            Event::Refreshed(id, result) => {
                // a chat made by /schedule before anything was sent in it
                if self.s.chat.id.is_none() && self.s.chat.messages.is_empty() && self.s.chat.streaming.is_none() {
                    self.s.chat.id = Some(id.clone());
                    self.load_chats();
                }
                if self.s.chat.id.as_deref() != Some(&id) {
                    return;
                }
                match result {
                    Ok(detail) => {
                        if self.s.chat.streaming.is_some() {
                            // the stream shows the branch; only the other branches are new
                            self.s.chat.tree = detail.messages.clone();
                            return;
                        }
                        self.take_detail(&detail);
                        if let Some(live) = self.s.chat.messages.last().filter(|m| detail.live.contains(&m.id)).map(|m| m.id.clone()) {
                            self.follow(id, live);
                        }
                    }
                    Err(e) => self.s.notice = Some(e),
                }
            }
            Event::Queue(chat, result, text) => {
                if self.s.chat.id.as_deref() != Some(&chat) {
                    return;
                }
                match result {
                    Ok(change) => {
                        self.show_queue(&change.queue);
                        if change.started {
                            self.refresh_chat();
                        }
                    }
                    Err(e) => {
                        self.s.chat.error = Some(e);
                        // back in the message box, to be sent again
                        if let Some(t) = text.filter(|_| self.s.input.trim().is_empty()) {
                            self.s.input = t;
                        }
                    }
                }
            }
            Event::Waiting(chats) => {
                let now: HashSet<String> = chats.into_iter().collect();
                let focused = self.ctx.input(|i| i.focused);
                let fresh: Vec<String> = now.difference(&self.s.waiting).cloned().collect();
                for c in &fresh {
                    if self.s.chat.id.as_deref() == Some(c.as_str()) && focused {
                        continue;
                    }
                    let title = self.s.chats.iter().find(|x| &x.id == c).map(|x| x.title.clone()).unwrap_or_else(|| "A chat".into());
                    let text = format!("“{title}” waits for you to allow a tool call.");
                    self.s.notice_chat = Some((text.clone(), c.clone()));
                    self.s.notice = Some(text);
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                }
                // the call was answered elsewhere (the web app, another computer): the notice is old news
                if let Some((text, _)) = self.s.notice_chat.clone().filter(|(_, c)| !now.contains(c)) {
                    if self.s.notice.as_deref() == Some(text.as_str()) {
                        self.s.notice = None;
                    }
                    self.s.notice_chat = None;
                }
                let open = self.s.chat.id.clone().unwrap_or_default();
                let changed_here = now.contains(&open) != self.s.waiting.contains(&open);
                self.s.waiting = now;
                // the open chat's call shows its buttons (a stream shows them by itself)
                if changed_here && self.s.chat.streaming.is_none() {
                    self.refresh_chat();
                }
                // /continue or a schedule: the server starts answers by itself
                let auto =
                    self.s.chat.schedule.is_some() || self.s.chat.continue_until.as_deref().is_some_and(|t| t > chrono::Utc::now().to_rfc3339().as_str());
                if (auto || self.queue_goes()) && self.s.chat.streaming.is_none() && !self.s.chat.loading {
                    self.refresh_chat();
                    self.load_chats();
                }
            }
            Event::Extras { sources, mcp, envs, default_env } => {
                self.s.sources = sources;
                self.s.mcp_servers = mcp;
                self.s.cloud_envs = envs;
                self.s.default_env = default_env;
            }
            Event::Image(id, result) => {
                let picture = match result {
                    Ok(bytes) => {
                        let uri = format!("bytes://attachment/{id}");
                        self.ctx.include_bytes(uri.clone(), bytes);
                        Picture::Ready(uri)
                    }
                    Err(e) => Picture::Failed(e),
                };
                self.s.pictures.insert(id, picture);
            }
            Event::Account(page, result) => {
                if let Some(a) = self.s.account.as_mut() {
                    a.loaded(page, result);
                }
            }
            Event::AccountDone(page, result) => {
                if let Some(a) = self.s.account.as_mut() {
                    a.busy = false;
                    match result {
                        Ok(v) => a.made = v["token"].as_str().map(String::from).or(a.made.take()),
                        Err(e) => a.error = Some(e),
                    }
                }
                self.load_account(page);
                if matches!(page, account::Page::Projects | account::Page::Cloud | account::Page::Services) {
                    self.load_projects();
                    self.load_extras();
                }
            }
            Event::ChatUpdated(Ok(chat)) => {
                if self.s.chat.id.as_deref() == Some(&chat.id) {
                    self.s.chat.title = chat.title.clone();
                    self.s.chat.pinned = chat.pinned;
                    self.s.chat.system_prompt = chat.system_prompt.clone().unwrap_or_default();
                    self.s.chat.project_id = chat.project_id.clone();
                }
                self.load_chats();
            }
            Event::ChatUpdated(Err(e)) => self.s.notice = Some(e),
            Event::ChatCreated(id) => {
                if self.s.chat.id.is_none() {
                    self.s.chat.id = Some(id);
                }
            }
            Event::Stream { chat, event } => {
                if self.s.chat.id.as_deref() == Some(&chat) {
                    self.stream_event(&event);
                }
            }
            Event::StreamEnded { chat, error } => {
                if chat.is_empty() || self.s.chat.id.as_deref() == Some(&chat) {
                    self.s.chat.streaming = None;
                    let failed = error.is_some();
                    if let Some(e) = error {
                        self.s.chat.error = Some(e);
                    }
                    if !self.ctx.input(|i| i.focused) {
                        self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
                    }
                    if !chat.is_empty() {
                        // the other branches, and what the server finished the answer with
                        self.refresh_chat();
                    }
                    if !self.s.queued.is_empty() && !self.s.held && !failed && !self.s.server_queue {
                        self.send_queued(None);
                    }
                    // the server sends its queue as the answer is stored: look again shortly, in case
                    // the refresh above came before it
                    if self.queue_goes() {
                        let (Some(client), Some(id)) = (self.client.clone(), self.s.chat.id.clone()) else { return };
                        self.spawn(move || {
                            std::thread::sleep(Duration::from_millis(1500));
                            Event::Refreshed(id.clone(), client.chat(&id).map_err(|e| e.to_string()))
                        });
                    }
                }
                self.load_chats();
            }
            Event::Bridge(e) => self.bridge_event(e),
            Event::Host(HostEvent::Connectors(states)) => {
                // a connector that became available is used unless it was switched off before
                for c in &states {
                    if !self.s.connectors.iter().any(|x| x.id == c.id) {
                        self.s.use_connectors.insert(c.id.clone());
                    }
                }
                self.s.connectors = states;
            }
            Event::Host(HostEvent::Workspace(line)) => {
                if !line.trim().is_empty() {
                    self.s.container_log.push_back(line);
                    while self.s.container_log.len() > 6 {
                        self.s.container_log.pop_front();
                    }
                }
            }
            // the window reads the bridge's log as it draws; the event only has it drawn again
            Event::Host(HostEvent::Bridge) => {}
            Event::Approval(request, reply) => {
                self.s.approvals.push_back((request, reply));
                self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
            }
            Event::FolderPicked(Some(path)) => self.open_workspace(&path.display().to_string()),
            Event::FolderPicked(None) => {}
            Event::Workspace(path, Ok(info)) => {
                self.load_changed();
                self.s.workspace = Some(info);
                self.s.workspace_path = path.clone();
                self.load_commands();
                self.cfg.open_workspace(&path);
                self.s.recent_workspaces = self.cfg.recent_workspaces.clone();
                self.save_config();
            }
            Event::Workspace(path, Err(e)) => {
                self.s.workspace = None;
                self.s.workspace_path = path;
                self.s.workspace_error = Some(e);
            }
            Event::Container(Ok(state)) => {
                self.s.container = if state == "running" { Container::Running } else { Container::Stopped };
                if state != "running" {
                    self.s.container_log.clear();
                }
            }
            Event::Container(Err(e)) => self.s.container = Container::Failed(e),
            Event::Notice(text) => self.s.notice = Some(text).filter(|t| !t.is_empty()),
            Event::UpdateChecked(asked, result) => {
                // a download already going on stays as it is
                if matches!(self.s.update, UpdateState::Downloading(..) | UpdateState::Installed(..)) {
                    return;
                }
                match result {
                    Ok(Some(release)) => {
                        if !asked {
                            self.s.notice = Some(format!("Agora Desktop {} is available: install it in the settings.", release.version));
                        }
                        self.s.update = UpdateState::Available(release);
                    }
                    Ok(None) => self.s.update = UpdateState::Latest,
                    Err(e) if asked => self.s.update = UpdateState::Failed(e),
                    Err(e) => tracing::info!("no update check: {e}"),
                }
            }
            Event::UpdateProgress(done, size) => {
                if let UpdateState::Downloading(..) = self.s.update {
                    self.s.update = UpdateState::Downloading(done, size);
                }
            }
            Event::UpdateInstalled(result) => {
                self.s.update = match result {
                    Ok((version, dir)) => UpdateState::Installed(version, dir),
                    Err(e) => UpdateState::Failed(e),
                };
            }
            Event::Changed(chat, changed) => {
                if self.s.chat.id.as_deref() == Some(&chat) {
                    self.s.changed = changed;
                }
            }
            Event::Attached(files) => {
                let mut refused = Vec::new();
                for f in files {
                    match f {
                        Ok(a) if self.s.attachments.len() < 8 => self.s.attachments.push(a),
                        Ok(a) => refused.push(format!("{}: at most 8 files per message", a.name)),
                        Err(e) => refused.push(e),
                    }
                }
                if !refused.is_empty() {
                    self.s.notice = Some(refused.join("; "));
                }
            }
            Event::Undone(result) => {
                self.s.undoing = false;
                self.s.notice = Some(match result {
                    Ok(lines) => format!("Undone: {}.", lines.join("; ")),
                    Err(e) => format!("The changes couldn't be undone: {e}"),
                });
                self.load_changed();
            }
        }
    }

    fn bridge_event(&mut self, e: BridgeEvent) {
        match e {
            BridgeEvent::Connecting => {
                if self.s.connection != Connection::Online && !matches!(self.s.connection, Connection::Offline(_)) {
                    self.s.connection = Connection::Connecting;
                }
            }
            BridgeEvent::Connected => self.s.connection = Connection::Online,
            BridgeEvent::Disconnected(reason) => {
                self.s.connection = Connection::Offline(reason);
                self.s.serving = 0;
            }
            BridgeEvent::Serving { started, .. } => self.s.serving = if started { self.s.serving + 1 } else { self.s.serving.saturating_sub(1) },
            BridgeEvent::SignedOut(reason) => self.sign_out(false, Some(reason)),
            BridgeEvent::Policy(policy) => {
                let had_code = self.s.policy.code.is_some();
                self.s.policy = policy;
                self.load_commands();
                if self.s.policy.code.is_none() {
                    self.s.workspace = None;
                    self.s.container = Container::Unknown;
                } else if (self.s.workspace.is_none() || !had_code) && !self.s.workspace_path.is_empty() {
                    let path = self.s.workspace_path.clone();
                    self.open_workspace(&path);
                }
                let known: HashSet<&str> = self.s.policy.connectors.iter().map(|c| c.id.as_str()).collect();
                self.s.use_connectors.retain(|id| known.contains(id.as_str()));
                self.s.connectors.retain(|c| known.contains(c.id.as_str()));
            }
            BridgeEvent::CallStarted(call) => {
                if call.feature == "code" && self.s.container != Container::Running {
                    self.s.container = Container::Starting;
                }
                self.s.activity.push_front(Activity {
                    id: call.id.clone(),
                    feature: call.feature.clone(),
                    summary: call_summary(&call),
                    status: "running".into(),
                });
                self.s.activity.truncate(40);
            }
            BridgeEvent::CallFinished { id, status } => {
                // a call that ended while its question was open (stopped, timed out) needs no answer
                self.s.approvals.retain(|(r, _)| r.call_id != id);
                if self.s.activity.iter().any(|a| a.id == id && a.feature == "code") {
                    self.load_changed();
                }
                if let Some(a) = self.s.activity.iter_mut().find(|a| a.id == id) {
                    if a.feature == "code" && self.s.container == Container::Starting {
                        self.s.container = Container::Running;
                        self.s.container_log.clear();
                    }
                    a.status = status;
                }
            }
        }
    }

    /// An event of the answer being written.
    fn stream_event(&mut self, ev: &Value) {
        let chat = &mut self.s.chat;
        let message = |v: &Value| serde_json::from_value::<Message>(v.clone()).ok();
        match ev["type"].as_str().unwrap_or_default() {
            "start" => {
                for m in [message(&ev["userMessage"]), message(&ev["assistantMessage"])].into_iter().flatten() {
                    if m.role == "assistant" {
                        chat.streaming = Some(m.id.clone());
                    }
                    if !chat.messages.iter().any(|x| x.id == m.id) {
                        // a new branch (an edit, an answer written again): what follows its parent goes
                        let keep = match &m.parent_id {
                            Some(p) => chat.messages.iter().position(|x| &x.id == p).map_or(chat.messages.len(), |i| i + 1),
                            None => 0,
                        };
                        chat.messages.truncate(keep);
                        if !chat.tree.iter().any(|x| x.id == m.id) {
                            chat.tree.push(m.clone());
                        }
                        chat.messages.push(m);
                    }
                }
            }
            "snapshot" => {
                if let Some(m) = chat.messages.iter_mut().rev().find(|m| Some(&m.id) == chat.streaming.as_ref()) {
                    m.content = ev["content"].as_str().unwrap_or_default().to_string();
                    m.parts = ev["parts"].as_array().cloned().unwrap_or_default();
                }
                chat.queued = queued_ahead(&ev["activity"]);
            }
            // what the answer is busy with while nothing of it shows: of those, the app tells waiting in line
            "activity" => chat.queued = queued_ahead(&ev["activity"]),
            "text" | "reasoning" | "part" => {
                chat.queued = None;
                let Some(m) = chat.messages.iter_mut().rev().find(|m| Some(&m.id) == chat.streaming.as_ref()) else { return };
                match ev["type"].as_str().unwrap_or_default() {
                    "text" => m.content.push_str(ev["d"].as_str().unwrap_or_default()),
                    "reasoning" => {
                        let d = ev["d"].as_str().unwrap_or_default();
                        match m.parts.last_mut().filter(|p| p["type"] == "reasoning") {
                            Some(p) => p["text"] = Value::String(p["text"].as_str().unwrap_or_default().to_string() + d),
                            None => m.parts.push(serde_json::json!({ "type": "reasoning", "text": d })),
                        }
                    }
                    _ => {
                        let part = ev["part"].clone();
                        match m.parts.iter_mut().find(|p| p["id"] == part["id"] && p["type"] == part["type"]) {
                            Some(p) => *p = part,
                            None => m.parts.push(part),
                        }
                    }
                }
            }
            "done" => {
                chat.queued = None;
                if let Some(done) = message(&ev["message"]) {
                    match chat.messages.iter_mut().find(|m| m.id == done.id) {
                        Some(m) => *m = done,
                        None => chat.messages.push(done),
                    }
                }
            }
            "title" => {
                if let Some(t) = ev["title"].as_str() {
                    chat.title = t.to_string();
                }
            }
            _ => {}
        }
    }

    /// Shows a chat as the server has it: all branches, the one shown, its settings.
    fn take_detail(&mut self, detail: &ChatDetail) {
        let c = &detail.chat;
        self.s.chat.title = c.title.clone();
        self.s.chat.tree = detail.messages.clone();
        self.s.chat.messages = branch(detail);
        self.s.chat.system_prompt = c.system_prompt.clone().unwrap_or_default();
        self.s.chat.project_id = c.project_id.clone();
        self.s.chat.pinned = c.pinned;
        self.s.chat.parent = detail.parent.clone();
        self.s.chat.agent = c.agent.clone();
        self.s.chat.continue_until = c.settings["continueUntil"].as_str().map(String::from);
        self.s.chat.schedule = Some(c.settings["schedule"].clone()).filter(|s| s.is_object());
        if let Some(q) = &detail.queue {
            self.show_queue(q);
        }
    }

    pub fn decide(&mut self, decision: Decision) {
        if let Some((_, reply)) = self.s.approvals.pop_front() {
            let _ = reply.send(decision);
        }
    }

    pub fn open_in_browser(&self, path: &str) {
        self.ctx.open_url(egui::OpenUrl::new_tab(format!("{}{path}", self.s.server)));
    }
}

/// How many answers are ahead of this one, when the server has it wait for a free place
/// (`{ kind: "queued", ahead }`: it writes as many answers at once as it may).
pub fn queued_ahead(activity: &Value) -> Option<u64> {
    (activity["kind"] == "queued").then(|| activity["ahead"].as_u64().unwrap_or(0))
}

/// A message waiting to be sent when the answer ends.
#[derive(Debug, Clone, Default)]
pub struct Queued {
    /// its id in the server's queue (`None`: kept here)
    pub id: Option<String>,
    pub text: String,
    /// files sent with it (the server's queue)
    pub files: usize,
}

/// The messages from the start of the chat to the branch being shown.
fn branch(detail: &ChatDetail) -> Vec<Message> {
    branch_to(&detail.messages, detail.chat.leaf_id.as_deref())
}

/// The messages from the start of the chat to `leaf` (else the last one).
fn branch_to(messages: &[Message], leaf: Option<&str>) -> Vec<Message> {
    let by_id = |id: &str| messages.iter().find(|m| m.id == id);
    let mut at = leaf.and_then(by_id).or(messages.last());
    let mut path = Vec::new();
    while let Some(m) = at {
        path.push(m.clone());
        if path.len() > messages.len() {
            break;
        }
        at = m.parent_id.as_deref().and_then(by_id);
    }
    path.reverse();
    path
}

/// The efforts a thinking model can be asked for.
pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `5h`, `90m`, `1.5h`, `45` (minutes); at most two days.
pub fn parse_duration(s: &str) -> Option<chrono::Duration> {
    let s = s.trim().to_lowercase().replace(',', ".");
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (n, unit) = s.split_at(split);
    let n: f64 = n.parse().ok()?;
    let unit = unit.trim();
    let minutes = match unit {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => n,
        "h" | "hr" | "hrs" | "hour" | "hours" => n * 60.0,
        _ => return None,
    };
    let ms = (minutes * 60_000.0) as i64;
    (ms > 0 && ms <= 48 * 3_600_000).then(|| chrono::Duration::milliseconds(ms))
}

/// A time today (`14:05`) or another day (`Tue 14:05`), in this computer's time zone.
pub fn clock(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => {
            let t = t.with_timezone(&chrono::Local);
            if t.date_naive() == chrono::Local::now().date_naive() { t.format("%H:%M").to_string() } else { t.format("%a %H:%M").to_string() }
        }
        Err(_) => iso.to_string(),
    }
}

/// This computer's time zone (`Europe/Zurich`), for schedules.
fn iana_time_zone() -> String {
    iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into())
}

/// One line about a call: the command, the file, the page.
pub fn call_summary(call: &Call) -> String {
    tool_summary(&call.tool, &call.input)
}

pub fn tool_summary(tool: &str, input: &Value) -> String {
    let text = |key: &str| input[key].as_str().unwrap_or_default();
    let s = match tool {
        "run_command" => text("command").to_string(),
        "read_file" => format!("Read {}", text("path")),
        "write_file" => format!("Write {}", text("path")),
        "edit_file" => format!("Edit {}", text("path")),
        "list_files" => format!("List {}", if text("path").is_empty() { "the project" } else { text("path") }),
        "search_files" => format!("Search for {}", text("pattern")),
        "browser_navigate" => format!("Open {}", text("url")),
        "browser_snapshot" => "Read the page".into(),
        "browser_click" => format!("Click element {}", input["ref"]),
        "browser_type" => format!("Type “{}” into field {}", text("text"), input["ref"]),
        "browser_back" => "Go back".into(),
        "bridge_ssh" => format!("{}: {}", text("host"), text("command")),
        "bridge_hosts" => "List the SSH hosts of the computer".into(),
        other => {
            let args = input.as_object().filter(|o| !o.is_empty()).map(|_| input.to_string()).unwrap_or_default();
            format!("{other} {args}")
        }
    };
    let s = s.lines().next().unwrap_or_default().trim().to_string();
    if s.chars().count() > 140 { s.chars().take(140).collect::<String>() + "…" } else { s }
}

impl eframe::App for App {
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        theme::base(visuals).to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.pump();
        let dropped: Vec<PathBuf> =
            ui.ctx().input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if !dropped.is_empty() && self.s.screen == Screen::Main {
            self.attach_paths(dropped);
        }
        if self.s.screen == Screen::SignIn {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::base(ui.visuals()))).show(ui, |ui| self.signin_ui(ui));
            return;
        }
        let visuals = ui.visuals().clone();
        egui::Panel::left("chats")
            .resizable(true)
            .default_size(250.0)
            .size_range(190.0..=420.0)
            .frame(theme::side_frame(&visuals))
            .show(ui, |ui| self.chats_ui(ui));
        if self.s.side_open {
            egui::Panel::right("computer")
                .resizable(true)
                .default_size(300.0)
                .size_range(240.0..=460.0)
                .frame(theme::side_frame(&visuals))
                .show(ui, |ui| self.computer_ui(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::surface(&visuals))).show(ui, |ui| self.chat_ui(ui));
        self.dialogs_ui(ui);
        let ctx = ui.ctx().clone();
        self.bridge_window(&ctx);
        self.account_window(&ctx);
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // answer whoever still waits, close the browser, stop the connectors
        while let Some((_, reply)) = self.s.approvals.pop_front() {
            let _ = reply.send(Decision::Deny);
        }
        self.bridge = None;
        self.host.shutdown();
        // only an Ollama the app started
        self.host.ollama().stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_waiting_in_line_says_how_many_are_ahead() {
        assert_eq!(queued_ahead(&serde_json::json!({ "kind": "queued", "ahead": 2 })), Some(2));
        assert_eq!(queued_ahead(&serde_json::json!({ "kind": "queued" })), Some(0));
        assert_eq!(queued_ahead(&serde_json::json!({ "kind": "thinking" })), None);
        assert_eq!(queued_ahead(&Value::Null), None);
    }
    use agora_core::api::Chat;
    use serde_json::json;

    fn msg(id: &str, parent: Option<&str>, role: &str) -> Message {
        Message { id: id.into(), parent_id: parent.map(String::from), role: role.into(), ..Default::default() }
    }

    #[test]
    fn the_branch_shown_ends_at_the_leaf() {
        let detail = ChatDetail {
            chat: Chat { leaf_id: Some("a2b".into()), ..Default::default() },
            messages: vec![
                msg("u1", None, "user"),
                msg("a1", Some("u1"), "assistant"),
                msg("u2", Some("a1"), "user"),
                msg("a2", Some("u2"), "assistant"),
                msg("a2b", Some("u2"), "assistant"),
            ],
            live: vec![],
            queue: None,
            parent: None,
        };
        let ids: Vec<String> = branch(&detail).into_iter().map(|m| m.id).collect();
        assert_eq!(ids, ["u1", "a1", "u2", "a2b"]);
    }

    #[test]
    fn summaries() {
        assert_eq!(tool_summary("run_command", &json!({ "command": "cargo test\n--all" })), "cargo test");
        assert_eq!(tool_summary("edit_file", &json!({ "path": "src/a.rs" })), "Edit src/a.rs");
        assert_eq!(tool_summary("add_note", &json!({ "text": "x" })), "add_note {\"text\":\"x\"}");
        assert_eq!(tool_summary("list_notes", &json!({})), "list_notes");
    }
}
