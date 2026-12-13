//! The app: what it knows ([`State`]), what happens in the background (worker threads that
//! talk to the server and report back as [`Event`]s), and the window's layout.

use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agora_core::api::{Attachment, ChatDetail, ChatSummary, Client, LoginStart, LoginState, Me, Message, Model, ProjectSummary, SendMessage, User};
use agora_core::bridge::{Bridge, BridgeEvent};
use agora_core::commands::{self, Command};
use agora_core::config::{self, Config, Paths};
use agora_core::ollama::LocalModel;
use agora_core::protocol::{Call, Policy, Wanted, WorkspaceInfo};
use agora_core::tools::checkpoints::Changed;
use agora_core::tools::{ApprovalRequest, Approver, ConnectorState, Decision, Host, HostEvent};
use agora_core::update::{self, Release};
use serde_json::Value;

use crate::{markdown, theme};

/// What worker threads report to the window.
pub enum Event {
    LoginStarted(Result<LoginStart, String>),
    LoginDone(Result<(String, String, User), String>),
    /// Who is signed in and which models they may use; `Err(true)`: the sign-in isn't valid
    /// any more.
    Session(Result<(Me, Vec<Model>), (bool, String)>),
    Chats(Result<Vec<ChatSummary>, String>),
    Projects(Result<Vec<ProjectSummary>, String>),
    WslDistros(Result<Vec<String>, String>),
    /// The models of the Ollama on this computer, or why they can't be listed.
    OllamaModels(Result<Vec<LocalModel>, String>),
    /// A project was made here; with it, what couldn't be added of its files.
    ProjectCreated(Result<(ProjectSummary, Vec<String>), String>),
    /// Files chosen for the project being made.
    ProjectFiles(Vec<PathBuf>),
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
    /// the models Ollama has, or why none
    pub ollama_models: Option<Result<Vec<LocalModel>, String>>,
    /// the address those were asked from
    pub ollama_asked: String,
    /// requests of other people the shared models are answering right now
    pub serving: usize,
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
    host: Arc<Host>,
    bridge: Option<Bridge>,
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
            update_check: !cfg.no_update_check,
            wsl: cfg.wsl,
            wsl_distro: cfg.wsl_distro.clone(),
            wsl_connectors: cfg.wsl_connectors,
            signin: SignIn { server: cfg.server.clone(), ..Default::default() },
            server: cfg.server.clone(),
            model: cfg.model.clone(),
            project: cfg.project.clone(),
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
        App { paths, cfg, tx, rx, ctx: ctx.clone(), client: None, host, bridge: None, s }
    }

    /// Runs `work` on a thread; what it returns arrives as an event.
    fn spawn(&self, work: impl FnOnce() -> Event + Send + 'static) {
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            ctx.request_repaint();
        });
    }

    fn save_config(&mut self) {
        self.cfg.model = self.s.model.clone();
        self.cfg.theme = self.s.theme.clone();
        self.cfg.browser_path = self.s.browser_path.clone();
        self.cfg.browser_headless = self.s.browser_headless;
        self.cfg.wsl = self.s.wsl;
        self.cfg.wsl_distro = self.s.wsl_distro.clone();
        self.cfg.wsl_connectors = self.s.wsl_connectors;
        self.cfg.ollama_url = self.s.ollama_url.trim().to_string();
        self.cfg.shared_models = self.s.shared_models.clone();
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
        let (tx, ctx) = (Mutex::new(self.tx.clone()), self.ctx.clone());
        self.bridge = Some(Bridge::start(client.ws_url(), client.token().unwrap_or_default().to_string(), self.host.clone(), move |e| {
            let _ = tx.lock().expect("bridge events").send(Event::Bridge(e));
            ctx.request_repaint();
        }));
    }

    /// Forgets the sign-in on this computer; `on_server` also signs the device out there.
    pub fn sign_out(&mut self, on_server: bool, message: Option<String>) {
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
            use_code: true,
            use_browser: true,
            side_open: true,
            ..Default::default()
        };
    }

    // ---- chats ----

    pub fn load_chats(&mut self) {
        let Some(client) = self.client.clone() else { return };
        let (search, project) = (self.s.search.clone(), self.s.project.clone());
        self.spawn(move || Event::Chats(client.chats(&search, Some(&project)).map_err(|e| e.to_string())));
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
        self.new_chat();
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
        self.s.chat = OpenChat::default();
        self.s.input.clear();
        self.s.focus_input = true;
    }

    pub fn open_chat(&mut self, id: &str) {
        let Some(client) = self.client.clone() else { return };
        let title = self.s.chats.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_default();
        self.s.chat = OpenChat { id: Some(id.to_string()), title, loading: true, ..Default::default() };
        self.s.md.clear();
        self.s.changed.clear();
        self.load_changed();
        let id = id.to_string();
        self.spawn(move || Event::Chat(id.clone(), client.chat(&id).map_err(|e| e.to_string())));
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
        if self.s.chat.streaming.is_some() || self.s.chat.loading {
            return;
        }
        // a slash command: the app acts, or the command's prompt is sent
        if let Some((name, args)) = commands::parse(content.trim()) {
            self.load_commands();
            if let Some(cmd) = self.s.commands.iter().find(|c| c.name == name).cloned() {
                self.s.input.clear();
                match cmd.prompt {
                    Some(prompt) => self.post(commands::expand(&prompt, args), None),
                    None => self.act(&name, args),
                }
                return;
            }
        }
        self.s.input.clear();
        self.post(content, None);
    }

    /// Sends `content` in the open chat (`command`: what the server does instead of answering).
    fn post(&mut self, content: String, command: Option<String>) {
        let Some(client) = self.client.clone() else { return };
        if (content.trim().is_empty() && self.s.attachments.is_empty()) || self.s.chat.streaming.is_some() || self.s.chat.loading {
            return;
        }
        if self.s.model.is_empty() {
            self.s.notice = Some("Choose a model first.".into());
            return;
        }
        let web = self.s.web && self.current_model().is_some_and(|m| m.web_search);
        let msg = SendMessage {
            content,
            parent_id: self.s.chat.messages.iter().rev().find(|m| m.role == "assistant").map(|m| m.id.clone()),
            model_id: Some(self.s.model.clone()),
            web_search: web,
            knowledge: false,
            desktop: if command.is_some() { None } else { self.wanted() },
            attachments: if command.is_some() { vec![] } else { std::mem::take(&mut self.s.attachments) },
            command,
        };
        self.s.chat.error = None;
        // shown until the server's `start` event replaces it
        self.s.chat.streaming = Some(String::new());
        let chat_id = self.s.chat.id.clone();
        let project = self.s.project.clone();
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let send = |e: Event| {
                let _ = tx.send(e);
                ctx.request_repaint();
            };
            let chat = match chat_id {
                Some(id) => id,
                None => match client.create_chat(msg.model_id.as_deref(), Some(&project)) {
                    Ok(c) => {
                        send(Event::ChatCreated(c.id.clone()));
                        c.id
                    }
                    Err(e) => return send(Event::StreamEnded { chat: String::new(), error: Some(e.to_string()) }),
                },
            };
            let result = client.send(&chat, &msg, |ev| {
                send(Event::Stream { chat: chat.clone(), event: ev.clone() });
                true
            });
            send(Event::StreamEnded { chat, error: result.err().map(|e| e.to_string()) });
        });
    }

    pub fn stop(&mut self) {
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
    pub fn load_ollama_models(&mut self) {
        let url = self.s.ollama_url.clone();
        self.s.ollama_models = None;
        self.s.ollama_asked = url.clone();
        self.spawn(move || Event::OllamaModels(agora_core::ollama::list(&url)));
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
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        let send = move |e| {
            let _ = tx.send(e);
            ctx.request_repaint();
        };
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
                        self.s.chat.messages = branch(&detail);
                        if let Some(live) = self.s.chat.messages.last().filter(|m| detail.live.contains(&m.id)).map(|m| m.id.clone()) {
                            self.follow(id, live);
                        }
                    }
                    Err(e) => self.s.chat.error = Some(e),
                }
            }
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
                    if let Some(e) = error {
                        self.s.chat.error = Some(e);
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
            Event::Notice(text) => self.s.notice = Some(text),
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
                    if !chat.messages.iter().any(|x| x.id == m.id) {
                        if m.role == "assistant" {
                            chat.streaming = Some(m.id.clone());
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
            }
            "text" | "reasoning" | "part" => {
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

    pub fn decide(&mut self, decision: Decision) {
        if let Some((_, reply)) = self.s.approvals.pop_front() {
            let _ = reply.send(decision);
        }
    }

    pub fn open_in_browser(&self, path: &str) {
        self.ctx.open_url(egui::OpenUrl::new_tab(format!("{}{path}", self.s.server)));
    }
}

/// The messages from the start of the chat to the branch being shown.
fn branch(detail: &ChatDetail) -> Vec<Message> {
    let by_id = |id: &str| detail.messages.iter().find(|m| m.id == id);
    let mut at = detail.chat.leaf_id.as_deref().and_then(by_id).or(detail.messages.last());
    let mut path = Vec::new();
    while let Some(m) = at {
        path.push(m.clone());
        if path.len() > detail.messages.len() {
            break;
        }
        at = m.parent_id.as_deref().and_then(by_id);
    }
    path.reverse();
    path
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
