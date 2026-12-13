//! The tools this computer runs for a model, and the rules they run under: the organization's
//! policy (what is granted at all) and the person's say (approving what the policy wants
//! confirmed).

pub mod browser;
pub mod checkpoints;
pub mod code;
pub mod collect;
pub mod mcp;
pub mod wsl;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde_json::Value;

use crate::config::Paths;
use crate::protocol::{Call, Connector, Policy, ToolInfo, WorkspaceInfo};

/// What a tool answers.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
    /// `ok`, `error` or `denied`
    pub status: &'static str,
    /// images and PDFs for the model to look at (a file it read)
    pub media: Vec<Media>,
}

/// A file passed to the model as it is.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Media {
    pub name: String,
    pub media_type: String,
    /// base64
    pub data: String,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> ToolOutput {
        ToolOutput { content: content.into(), is_error: false, status: "ok", media: vec![] }
    }
    pub fn error(content: impl Into<String>) -> ToolOutput {
        ToolOutput { content: content.into(), is_error: true, status: "error", media: vec![] }
    }
    pub fn denied(content: impl Into<String>) -> ToolOutput {
        ToolOutput { content: content.into(), is_error: true, status: "denied", media: vec![] }
    }
}

/// What a running call can use.
pub struct CallCtx<'a> {
    pub id: &'a str,
    /// the chat and the answer the call belongs to
    pub chat: &'a str,
    pub message: &'a str,
    /// set when the answer was stopped
    pub cancel: &'a AtomicBool,
    /// output so far, shown in the chat while the tool runs
    pub progress: &'a dyn Fn(&str),
}

/// A call the person is asked to confirm.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub call_id: String,
    pub chat_id: String,
    pub feature: String,
    pub connector: Option<String>,
    pub tool: String,
    /// One line: what is about to happen.
    pub title: String,
    /// The command, the change, the arguments.
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Allow, and don't ask again for this tool in this chat.
    AllowInChat,
    Deny,
}

/// Asks the person (the app's window; the headless agent answers by its flags). Called on the
/// call's worker thread and may block until they decide or the call is cancelled.
pub trait Approver: Send + Sync {
    fn ask(&self, request: &ApprovalRequest, cancel: &AtomicBool) -> Decision;
}

/// The state of a local connector's server.
#[derive(Debug, Clone, PartialEq)]
pub struct ConnectorState {
    pub id: String,
    pub name: String,
    /// `starting`, `ready` or `failed`
    pub status: &'static str,
    pub tools: usize,
    pub error: Option<String>,
}

/// What the app shows about the tools.
#[derive(Debug, Clone)]
pub enum HostEvent {
    Connectors(Vec<ConnectorState>),
    /// A line about the dev container (starting, pulling an image, …).
    Workspace(String),
}

struct McpEntry {
    config: Connector,
    server: Result<Arc<mcp::Server>, String>,
}

/// Everything that runs tools on this computer.
pub struct Host {
    paths: Paths,
    policy: RwLock<Policy>,
    workspace: Mutex<Option<code::Workspace>>,
    browser: Mutex<Option<browser::Browser>>,
    browser_launch: Mutex<browser::Launch>,
    connectors: Mutex<HashMap<String, McpEntry>>,
    /// one policy is applied at a time, so a connector isn't started twice
    applying: Mutex<()>,
    approver: Arc<dyn Approver>,
    /// `chat|feature|connector|tool` the person allowed for the rest of a chat
    allowed: Mutex<HashSet<String>>,
    /// the Ollama models the person shares with others
    sharing: RwLock<crate::ollama::Sharing>,
    /// the model servers the app starts and stops
    servers: crate::local_servers::Manager,
    /// the Ollama of this computer, started when it doesn't run
    ollama: crate::ollama_server::Supervisor,
    events: Box<dyn Fn(HostEvent) + Send + Sync>,
}

impl Host {
    pub fn new(paths: Paths, approver: Arc<dyn Approver>, events: impl Fn(HostEvent) + Send + Sync + 'static) -> Host {
        let launch = browser::Launch { program: String::new(), profile: paths.browser_profile(), headless: false };
        let ollama = crate::ollama_server::Supervisor::new(paths.log_dir().join("ollama.log"));
        Host {
            paths,
            policy: RwLock::new(Policy::default()),
            workspace: Mutex::new(None),
            browser: Mutex::new(None),
            browser_launch: Mutex::new(launch),
            connectors: Mutex::new(HashMap::new()),
            applying: Mutex::new(()),
            approver,
            allowed: Mutex::new(HashSet::new()),
            sharing: RwLock::new(Default::default()),
            servers: crate::local_servers::Manager::new(),
            ollama,
            events: Box::new(events),
        }
    }

    pub fn policy(&self) -> Policy {
        self.policy.read().expect("policy").clone()
    }

    /// Which Ollama models the person shares; tell the server with [`crate::bridge::Bridge::announce_models`].
    /// The local servers' list and budget go to [`Host::servers`] (running ones configured the
    /// same go on running).
    pub fn set_sharing(&self, sharing: crate::ollama::Sharing) {
        self.servers.configure(sharing.gpu_budget_gb, &sharing.servers);
        *self.sharing.write().expect("sharing") = sharing;
    }

    /// The model servers the app starts and stops.
    pub fn servers(&self) -> &crate::local_servers::Manager {
        &self.servers
    }

    /// The Ollama of this computer: started when shared models need it, stopped only if the
    /// app started it.
    pub fn ollama(&self) -> &crate::ollama_server::Supervisor {
        &self.ollama
    }

    /// The models of the Ollama on this computer (for the settings and `agora-agent models`),
    /// starting it first if it doesn't run and autostart is on.
    pub fn ollama_models(&self) -> Result<Vec<crate::ollama::LocalModel>, String> {
        let sharing = self.sharing();
        self.ollama.ensure(&sharing)?;
        crate::ollama::list(&sharing.url)
    }

    pub fn sharing(&self) -> crate::ollama::Sharing {
        self.sharing.read().expect("sharing").clone()
    }

    /// The shared models Ollama has right now, if the organization allows sharing.
    /// With them the shared local servers of the kinds the organization takes, whether they run
    /// or not (they start on demand).
    pub fn shared_models(&self) -> Vec<crate::ollama::LocalModel> {
        let policy = self.policy();
        if !policy.share_models {
            return vec![];
        }
        let sharing = self.sharing();
        let mut out: Vec<crate::ollama::LocalModel> = self
            .servers
            .list()
            .into_iter()
            .filter(|s| s.shared && policy.shares(s.kind))
            .map(|s| crate::ollama::LocalModel {
                model: s.model,
                context_window: s.context_length,
                vision: false,
                tools: s.kind == crate::local_servers::Kind::Chat,
                reasoning: false,
                kind: s.kind,
                state: s.state.as_str().into(),
                size: 0,
            })
            .collect();
        // a managed server wins over an Ollama model of the same name
        // Ollama is started if need be (and, ended, once more); while it doesn't run none of
        // its models are offered
        let ollama = if sharing.models.is_empty() {
            vec![]
        } else {
            match self.ollama.ensure(&sharing) {
                Ok(()) => crate::ollama::shared(&sharing),
                Err(e) => {
                    tracing::info!("no Ollama models shared: {e}");
                    vec![]
                }
            }
        };
        for m in ollama {
            if !out.iter().any(|o| o.model == m.model) {
                out.push(m);
            }
        }
        out.truncate(crate::ollama::MAX_SHARED);
        out
    }

    pub fn set_browser(&self, program: &str, headless: bool) {
        let mut l = self.browser_launch.lock().expect("browser launch");
        l.program = program.to_string();
        l.headless = headless;
        l.profile = self.paths.browser_profile();
    }

    /// Takes the organization's policy: what was withdrawn stops, connectors that are new or
    /// changed start. Returns each connector's tools for the server.
    pub fn set_policy(&self, policy: Policy) -> Vec<(String, Vec<ToolInfo>)> {
        let _one_at_a_time = self.applying.lock().expect("applying");
        *self.policy.write().expect("policy") = policy.clone();
        if policy.browser.is_none() {
            *self.browser.lock().expect("browser") = None;
        }
        if let Some(code) = &policy.code {
            let mut ws = self.workspace.lock().expect("workspace");
            if ws.as_ref().is_some_and(|w| !code.image_allowed(&w.image)) {
                *ws = None;
            }
        } else {
            *self.workspace.lock().expect("workspace") = None;
        }
        // drop what is gone or changed, then start what is missing (outside the lock: starting
        // a server can take a while)
        let to_start: Vec<Connector> = {
            let mut map = self.connectors.lock().expect("connectors");
            map.retain(|id, e| policy.connectors.iter().any(|c| &c.id == id && same_server(c, &e.config)));
            policy.connectors.iter().filter(|c| !map.contains_key(&c.id)).cloned().collect()
        };
        if !to_start.is_empty() {
            let mut states = self.connector_states();
            states.extend(to_start.iter().map(|c| ConnectorState { id: c.id.clone(), name: c.name.clone(), status: "starting", tools: 0, error: None }));
            (self.events)(HostEvent::Connectors(states));
        }
        for c in to_start {
            let server = mcp::Server::start(&c).map(Arc::new);
            if let Err(e) = &server {
                tracing::warn!(connector = %c.name, "local connector failed to start: {e}");
            }
            self.connectors.lock().expect("connectors").insert(c.id.clone(), McpEntry { config: c, server });
        }
        (self.events)(HostEvent::Connectors(self.connector_states()));
        self.connector_tools()
    }

    fn connector_tools(&self) -> Vec<(String, Vec<ToolInfo>)> {
        let map = self.connectors.lock().expect("connectors");
        map.iter().filter_map(|(id, e)| e.server.as_ref().ok().map(|s| (id.clone(), s.tools.clone()))).collect()
    }

    pub fn connector_states(&self) -> Vec<ConnectorState> {
        let map = self.connectors.lock().expect("connectors");
        let mut v: Vec<ConnectorState> = map
            .iter()
            .map(|(id, e)| match &e.server {
                Ok(s) => ConnectorState { id: id.clone(), name: e.config.name.clone(), status: "ready", tools: s.tools.len(), error: None },
                Err(err) => ConnectorState { id: id.clone(), name: e.config.name.clone(), status: "failed", tools: 0, error: Some(err.clone()) },
            })
            .collect();
        v.sort_by_key(|c| c.name.to_lowercase());
        v
    }

    /// Starts a failed (or ended) connector again; returns every connector's tools.
    pub fn restart_connector(&self, id: &str) -> Vec<(String, Vec<ToolInfo>)> {
        let config = self.connectors.lock().expect("connectors").remove(id).map(|e| e.config);
        if let Some(c) = config {
            let server = mcp::Server::start(&c).map(Arc::new);
            self.connectors.lock().expect("connectors").insert(c.id.clone(), McpEntry { config: c, server });
            (self.events)(HostEvent::Connectors(self.connector_states()));
        }
        self.connector_tools()
    }

    // ---- the project ----

    /// Opens a project folder (nothing is started until a tool needs the container).
    pub fn open_workspace(&self, folder: &Path) -> Result<WorkspaceInfo, String> {
        let policy = self.policy();
        let code = policy.code.as_ref().ok_or("Code development isn't enabled for your account.")?;
        let mut ws = code::Workspace::open(folder, code)?;
        ws.checkpoints = Some(self.paths.data_dir.join("checkpoints").join(&ws.container));
        let info = self.info(&ws);
        *self.workspace.lock().expect("workspace") = Some(ws);
        Ok(info)
    }

    pub fn close_workspace(&self) {
        *self.workspace.lock().expect("workspace") = None;
    }

    pub fn workspace(&self) -> Option<code::Workspace> {
        self.workspace.lock().expect("workspace").clone()
    }

    /// What the server is told about the open project.
    pub fn workspace_info(&self) -> Option<WorkspaceInfo> {
        self.workspace().map(|ws| self.info(&ws))
    }

    /// The person's own instructions for models, for every project: a file they may write.
    pub fn personal_instructions(&self) -> std::path::PathBuf {
        self.paths.config_dir.join("instructions.md")
    }

    fn info(&self, ws: &code::Workspace) -> WorkspaceInfo {
        WorkspaceInfo {
            name: ws.name.clone(),
            image: ws.image.clone(),
            summary: Some(ws.summary()).filter(|s| !s.is_empty()),
            instructions: ws.instructions(Some(&self.personal_instructions())),
            memory: ws.memory(),
        }
    }

    /// The answers of `chat` that changed files of the open project (what can be undone).
    pub fn changed(&self, chat: &str) -> Vec<checkpoints::Changed> {
        self.workspace().map(|ws| ws.changed(chat)).unwrap_or_default()
    }

    /// Puts the project's files back as they were before the answer `message` of `chat` (and
    /// the answers after it) changed them.
    pub fn undo(&self, chat: &str, message: &str) -> Result<Vec<String>, String> {
        let policy = self.policy();
        let code = policy.code.as_ref().ok_or("Code development isn't enabled for your account.")?;
        let ws = {
            let mut guard = self.workspace.lock().expect("workspace");
            let ws = guard.as_mut().ok_or("No project folder is open.")?;
            ws.ensure(code, &|line| (self.events)(HostEvent::Workspace(line.trim_end().to_string())))?;
            ws.clone()
        };
        ws.undo(chat, message)
    }

    /// Starts the project's container now (the app's "Start" button).
    pub fn start_workspace(&self) -> Result<(), String> {
        let policy = self.policy();
        let code = policy.code.as_ref().ok_or("Code development isn't enabled for your account.")?;
        let mut guard = self.workspace.lock().expect("workspace");
        let ws = guard.as_mut().ok_or("No project folder is open.")?;
        ws.ensure(code, &|line| (self.events)(HostEvent::Workspace(line.trim_end().to_string())))
    }

    pub fn stop_workspace(&self, remove: bool) -> Result<(), String> {
        let mut guard = self.workspace.lock().expect("workspace");
        let ws = guard.as_mut().ok_or("No project folder is open.")?;
        if remove { ws.remove() } else { ws.stop() }
    }

    // ---- calls ----

    /// Runs a call from the server: checks it against the policy, asks the person when it needs
    /// their confirmation, runs it.
    pub fn run(&self, call: &Call, ctx: &CallCtx) -> ToolOutput {
        let policy = self.policy();
        let connector = match call.feature.as_str() {
            "connector" => {
                let id = call.connector_id.clone().unwrap_or_default();
                match policy.connectors.iter().find(|c| c.id == id) {
                    Some(c) if c.tools.is_empty() || c.tools.contains(&call.tool) => Some(c.clone()),
                    _ => return ToolOutput::error("This connector isn't available on this computer (any more)."),
                }
            }
            "code" if policy.code.is_some() => None,
            "browser" if policy.browser.is_some() => None,
            _ => return ToolOutput::error("This isn't enabled for the account signed in on this computer."),
        };
        // the stricter of what the server says and what this app's copy of the policy says
        let ask = call.approval != "auto" || self.wants_approval(&policy, call, connector.as_ref());
        if ask {
            let key = format!("{}|{}|{}|{}", call.chat_id, call.feature, call.connector_id.as_deref().unwrap_or(""), call.tool);
            let known = self.allowed.lock().expect("allowed").contains(&key);
            if !known {
                let request = describe(call, connector.as_ref().map(|c| c.name.as_str()));
                match self.approver.ask(&request, ctx.cancel) {
                    Decision::Allow => {}
                    Decision::AllowInChat => {
                        self.allowed.lock().expect("allowed").insert(key);
                    }
                    Decision::Deny => return ToolOutput::denied("The user declined this action."),
                }
            }
        }
        match call.feature.as_str() {
            "code" => self.run_code(call, &policy, ctx),
            "browser" => self.run_browser(call, &policy),
            _ => self.run_connector(call, &policy, ctx),
        }
    }

    fn wants_approval(&self, policy: &Policy, call: &Call, connector: Option<&Connector>) -> bool {
        match call.feature.as_str() {
            "code" => policy.code.as_ref().is_some_and(|c| c.approval != "auto") && matches!(call.tool.as_str(), "write_file" | "edit_file" | "run_command"),
            "browser" => policy.browser.as_ref().is_some_and(|b| b.approval != "auto") && matches!(call.tool.as_str(), "browser_click" | "browser_type"),
            _ => connector.is_none_or(|c| c.approval != "auto"),
        }
    }

    fn run_code(&self, call: &Call, policy: &Policy, ctx: &CallCtx) -> ToolOutput {
        let Some(code) = &policy.code else { return ToolOutput::error("Code development isn't enabled.") };
        // the container is prepared under the lock; the tool itself runs on a copy, so several
        // calls and the app's own buttons don't wait for a long command
        let ws = {
            let mut guard = self.workspace.lock().expect("workspace");
            let Some(ws) = guard.as_mut() else {
                return ToolOutput::error("No project folder is open in Agora Desktop. Ask the user to open one.");
            };
            if let Err(e) = ws.ensure(code, &|line| {
                (self.events)(HostEvent::Workspace(line.trim_end().to_string()));
                (ctx.progress)(line);
            }) {
                return ToolOutput::error(format!("The dev container couldn't be started: {e}"));
            }
            ws.clone()
        };
        ws.run_tool(&call.tool, &call.input, code, ctx)
    }

    fn run_browser(&self, call: &Call, policy: &Policy) -> ToolOutput {
        let Some(rules) = &policy.browser else { return ToolOutput::error("Browser automation isn't enabled.") };
        let mut guard = self.browser.lock().expect("browser");
        if guard.as_mut().is_none_or(|b| !b.alive()) {
            *guard = None;
            let launch = self.browser_launch.lock().expect("browser launch").clone();
            match browser::Browser::start(&launch) {
                Ok(b) => *guard = Some(b),
                Err(e) => return ToolOutput::error(format!("The browser couldn't be started: {e}")),
            }
        }
        guard.as_mut().expect("browser started").run_tool(&call.tool, &call.input, rules)
    }

    fn run_connector(&self, call: &Call, policy: &Policy, ctx: &CallCtx) -> ToolOutput {
        let id = call.connector_id.clone().unwrap_or_default();
        let server = {
            let map = self.connectors.lock().expect("connectors");
            match map.get(&id).map(|e| e.server.clone()) {
                Some(Ok(s)) => s,
                Some(Err(e)) => return ToolOutput::error(format!("The connector didn't start on this computer: {e}")),
                None => return ToolOutput::error("This connector isn't running on this computer."),
            }
        };
        if !server.alive() {
            return ToolOutput::error(format!("{} isn't running any more. The user can restart it in Agora Desktop.", server.name));
        }
        server.call(&call.tool, &call.input, Duration::from_secs(policy.general.tool_timeout_secs.max(10)), ctx.cancel)
    }

    /// Closes the browser and stops the connectors (the app is closing or signing out).
    pub fn shutdown(&self) {
        *self.browser.lock().expect("browser") = None;
        self.connectors.lock().expect("connectors").clear();
        self.allowed.lock().expect("allowed").clear();
    }
}

/// Whether a connector still names the same server (else it is started again).
fn same_server(a: &Connector, b: &Connector) -> bool {
    a.kind == b.kind && a.config == b.config
}

/// Says in words what a call is about to do.
pub fn describe(call: &Call, connector: Option<&str>) -> ApprovalRequest {
    let text = |key: &str| call.input[key].as_str().unwrap_or_default().to_string();
    let (title, detail) = match (call.feature.as_str(), call.tool.as_str()) {
        ("code", "run_command") => ("Run a command in the dev container".to_string(), text("command")),
        ("code", "write_file") => {
            let content = text("content");
            (format!("Write {} ({} lines)", text("path"), content.lines().count()), content)
        }
        ("code", "edit_file") => (format!("Edit {}", text("path")), diff_preview(&text("old"), &text("new"))),
        ("browser", "browser_click") => ("Click in the browser".to_string(), format!("Element [{}] of the page shown", call.input["ref"])),
        ("browser", "browser_type") => (
            "Type in the browser".to_string(),
            format!("Into field [{}]: {}{}", call.input["ref"], text("text"), if call.input["submit"].as_bool().unwrap_or(false) { "  ⏎" } else { "" }),
        ),
        ("connector", tool) => (format!("{}: {tool}", connector.unwrap_or("Connector")), pretty(&call.input)),
        (_, tool) => (tool.to_string(), pretty(&call.input)),
    };
    ApprovalRequest {
        call_id: call.id.clone(),
        chat_id: call.chat_id.clone(),
        feature: call.feature.clone(),
        connector: connector.map(String::from),
        tool: call.tool.clone(),
        title,
        detail,
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_default()
}

/// The lines taken out and put in, as a diff reads.
pub fn diff_preview(old: &str, new: &str) -> String {
    let mut s = String::new();
    for l in old.lines() {
        s.push_str(&format!("- {l}\n"));
    }
    for l in new.lines() {
        s.push_str(&format!("+ {l}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Always(Decision, Mutex<Vec<String>>);
    impl Approver for Always {
        fn ask(&self, r: &ApprovalRequest, _: &AtomicBool) -> Decision {
            self.1.lock().unwrap().push(r.title.clone());
            self.0
        }
    }

    fn host(decision: Decision) -> (Host, Arc<Always>) {
        let dir = std::env::temp_dir().join(format!("agora-host-{}-{decision:?}", std::process::id()));
        let approver = Arc::new(Always(decision, Mutex::new(vec![])));
        (Host::new(Paths { config_dir: dir.join("c"), data_dir: dir.join("d") }, approver.clone(), |_| {}), approver)
    }

    fn call(feature: &str, tool: &str, input: Value) -> Call {
        Call {
            id: "1".into(),
            chat_id: "chat".into(),
            message_id: "m".into(),
            feature: feature.into(),
            connector_id: None,
            tool: tool.into(),
            input,
            approval: "auto".into(),
        }
    }

    #[test]
    fn nothing_runs_without_the_policy() {
        let (h, _) = host(Decision::Allow);
        let cancel = AtomicBool::new(false);
        let ctx = CallCtx { id: "1", chat: "chat", message: "m", cancel: &cancel, progress: &|_| {} };
        for (f, t) in [("code", "run_command"), ("browser", "browser_navigate"), ("connector", "x"), ("other", "x")] {
            let out = h.run(&call(f, t, json!({})), &ctx);
            assert!(out.is_error, "{f} ran without being granted");
        }
    }

    #[test]
    fn the_app_asks_even_when_the_server_says_auto() {
        let (h, approver) = host(Decision::Deny);
        h.set_policy(Policy { desktop: true, code: Some(Default::default()), ..Default::default() });
        let cancel = AtomicBool::new(false);
        let ctx = CallCtx { id: "1", chat: "chat", message: "m", cancel: &cancel, progress: &|_| {} };
        let out = h.run(&call("code", "run_command", json!({ "command": "rm -rf /" })), &ctx);
        assert_eq!(out.status, "denied");
        assert_eq!(approver.1.lock().unwrap().as_slice(), ["Run a command in the dev container"]);
        // reading needs no confirmation; without a project it fails on its own
        let out = h.run(&call("code", "read_file", json!({ "path": "x" })), &ctx);
        assert_eq!(out.status, "error");
        assert!(out.content.contains("No project folder"));
        assert_eq!(approver.1.lock().unwrap().len(), 1);
    }

    #[test]
    fn edits_show_as_a_diff() {
        let r = describe(&call("code", "edit_file", json!({ "path": "a.rs", "old": "let a = 1;", "new": "let a = 2;\nlet b = 3;" })), None);
        assert_eq!(r.title, "Edit a.rs");
        assert_eq!(r.detail, "- let a = 1;\n+ let a = 2;\n+ let b = 3;\n");
    }
}
