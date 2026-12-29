//! The Agora server's REST API, as the app uses it: blocking calls, made on worker threads.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::protocol::{Policy, Wanted};

#[derive(Debug, Clone)]
pub struct ApiError {
    /// HTTP status; 0 when the server wasn't reached.
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    /// The token isn't accepted (any more): signed out, revoked, or the app was turned off for
    /// the account.
    pub fn unauthorized(&self) -> bool {
        self.status == 401
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct User {
    pub id: String,
    pub email: Option<String>,
    pub name: String,
    pub role: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Me {
    pub user: Option<User>,
    pub organization: String,
    pub notice: Option<String>,
    pub web_search: bool,
    pub default_model_id: Option<String>,
    pub desktop: bool,
    /// a chat may have instructions of its own
    pub allow_user_system_prompt: bool,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub model: String,
    pub provider: String,
    pub tools: bool,
    pub web_search: bool,
    /// reads images and PDFs
    pub vision: bool,
    /// thinks before answering: how hard can be chosen
    pub reasoning: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatSummary {
    pub id: String,
    pub title: String,
    pub pinned: bool,
    pub model_id: Option<String>,
    pub updated_at: String,
    pub project_id: Option<String>,
    /// the project's name
    pub project: Option<String>,
    /// an answer is being written in it
    pub answering: bool,
    /// it has an answer the person hasn't seen
    pub unread: bool,
    /// the server sends a prompt in it on a schedule
    pub schedule: Option<Value>,
    /// a sub-agent's chat: the chat that started it
    pub parent_id: Option<String>,
}

/// Chats that belong together on the server, with instructions and files the model gets.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    /// made by the person signed in
    pub mine: bool,
    pub owner: String,
    /// when the person's own chats in it were last active (RFC 3339; none yet, or an older server)
    pub last_chat_at: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Chat {
    pub id: String,
    pub title: String,
    pub model_id: Option<String>,
    pub leaf_id: Option<String>,
    pub settings: Value,
    /// the chat's own instructions
    pub system_prompt: Option<String>,
    pub project_id: Option<String>,
    pub pinned: bool,
    /// a sub-agent's chat: the chat that started it
    pub parent_chat_id: Option<String>,
    /// … and what it is: `description`, `type`, `background`, `reported`, `worktree`, `branch` (null otherwise)
    pub agent: Value,
}

/// The chat that started a sub-agent.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatParent {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Message {
    pub id: String,
    pub chat_id: String,
    pub parent_id: Option<String>,
    /// `user` or `assistant`
    pub role: String,
    pub content: String,
    /// reasoning, searches, tool calls: what the answer shows besides its text
    pub parts: Vec<Value>,
    pub model_name: Option<String>,
    /// `complete`, `streaming`, `error` or `stopped`
    pub status: String,
    pub error: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost_usd: f64,
    pub duration_ms: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatDetail {
    pub chat: Chat,
    pub messages: Vec<Message>,
    /// answers being written right now
    pub live: Vec<String>,
    /// messages typed while an answer is written, kept by the server (`None`: a server without it)
    pub queue: Option<QueueInfo>,
    /// for a sub-agent's chat: the chat that started it
    pub parent: Option<ChatParent>,
    /// given back as `?since=`: only the messages that changed since then are sent …
    pub synced_at: Option<String>,
    /// … with the id of every message the chat has (only in an answer to `?since=`)
    pub ids: Option<Vec<String>>,
}

/// How many chats are kept as the server last sent them.
const KEPT_CHATS: usize = 10;

/// A chat's messages as the server sent them, and as of when.
struct KeptChat {
    id: String,
    synced_at: String,
    messages: Vec<Message>,
}

/// All messages of a chat: those that `changed`, the others from the copy kept here. `None`: one
/// is in neither (written between the server's two reads).
fn put_together(kept: &[Message], changed: Vec<Message>, ids: &[String]) -> Option<Vec<Message>> {
    let mut changed: HashMap<String, Message> = changed.into_iter().map(|m| (m.id.clone(), m)).collect();
    let kept: HashMap<&str, &Message> = kept.iter().map(|m| (m.id.as_str(), m)).collect();
    ids.iter().map(|id| changed.remove(id).or_else(|| kept.get(id.as_str()).map(|m| (*m).clone()))).collect()
}

/// A chat's queue on the server: it sends the messages together when the answer ends.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QueueInfo {
    pub items: Vec<QueueItem>,
    /// why they wait for the person instead ("stopped": the answer was stopped)
    pub held: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QueueItem {
    pub id: String,
    pub text: String,
    /// the files sent with it (name, mediaType, size)
    pub files: Vec<Value>,
}

/// What a change to the queue answers: the queue, and whether an answer was started for it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QueueChange {
    pub queue: QueueInfo,
    pub started: bool,
}

/// A sign-in the person confirms in their browser.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LoginStart {
    pub poll_token: String,
    pub user_code: String,
    pub verify_url: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone)]
pub enum LoginState {
    Pending,
    Denied,
    Expired,
    Approved { token: String, device_id: String, user: User },
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendMessage {
    pub content: String,
    pub parent_id: Option<String>,
    pub model_id: Option<String>,
    pub web_search: bool,
    pub knowledge: bool,
    /// the tools of the person's services (MCP servers)
    pub mcp: bool,
    /// how hard a thinking model thinks: low … max
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop: Option<Wanted>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// `compact`: summarize the conversation instead of answering
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

/// An image or a PDF sent with a message.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub name: String,
    pub media_type: String,
    /// base64
    pub data: String,
    #[serde(skip)]
    pub size: usize,
}

/// The media type of a file models can be given, by its name.
pub fn media_type(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

impl Attachment {
    pub fn from_bytes(name: &str, bytes: &[u8]) -> Result<Attachment, String> {
        use base64::Engine;
        let media_type = media_type(name).ok_or_else(|| format!("{name}: only images (PNG, JPEG, GIF, WebP) and PDFs can be attached"))?;
        let limit = if media_type == "application/pdf" { 20 * 1024 * 1024 } else { 5 * 1024 * 1024 };
        if bytes.is_empty() || bytes.len() > limit {
            return Err(format!("{name}: {} (images up to 5 MB, PDFs up to 20 MB)", if bytes.is_empty() { "the file is empty" } else { "too large" }));
        }
        Ok(Attachment {
            name: name.to_string(),
            media_type: media_type.to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
            size: bytes.len(),
        })
    }

    pub fn from_file(path: &std::path::Path) -> Result<Attachment, String> {
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        media_type(&name).ok_or_else(|| format!("{name}: only images (PNG, JPEG, GIF, WebP) and PDFs can be attached"))?;
        let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
        Attachment::from_bytes(&name, &bytes)
    }
}

#[derive(Clone)]
pub struct Client {
    pub server: String,
    token: Option<String>,
    agent: ureq::Agent,
    /// without an overall timeout: answers stream for as long as they take
    streaming: ureq::Agent,
    /// the chats last loaded, newest first: loading one again asks only for what changed. In
    /// memory only, and gone with the sign-in.
    kept: Arc<Mutex<VecDeque<Arc<KeptChat>>>>,
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(timeout)
        .timeout_connect(Some(Duration::from_secs(15)))
        .http_status_as_error(false)
        .user_agent(concat!("AgoraDesktop/", env!("CARGO_PKG_VERSION")))
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

fn transport(server: &str, e: ureq::Error) -> ApiError {
    let message = match e {
        ureq::Error::Timeout(_) => format!("{server} took too long to answer"),
        ureq::Error::HostNotFound => format!("{server} wasn't found: check the address"),
        ureq::Error::ConnectionFailed => format!("{server} can't be reached"),
        e => format!("{server}: {e}"),
    };
    ApiError { status: 0, message }
}

impl Client {
    pub fn new(server: &str, token: Option<String>) -> Client {
        Client {
            server: server.trim_end_matches('/').to_string(),
            token,
            agent: agent(Some(Duration::from_secs(60))),
            streaming: agent(None),
            kept: Arc::default(),
        }
    }

    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// The address of the app's WebSocket.
    pub fn ws_url(&self) -> String {
        let base = if let Some(rest) = self.server.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = self.server.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            self.server.clone()
        };
        format!("{base}/api/desktop/ws")
    }

    fn request(&self, agent: &ureq::Agent, method: &str, path: &str, body: Option<&Value>) -> ApiResult<ureq::http::Response<ureq::Body>> {
        let url = format!("{}/api{path}", self.server);
        let auth = self.token.as_ref().map(|t| format!("Bearer {t}"));
        let res = match (method, body) {
            ("GET", _) | ("DELETE", _) => {
                let mut r = if method == "GET" { agent.get(&url) } else { agent.delete(&url) };
                if let Some(a) = &auth {
                    r = r.header("authorization", a);
                }
                r.call()
            }
            (m, body) => {
                let mut r = match m {
                    "PUT" => agent.put(&url),
                    "PATCH" => agent.patch(&url),
                    _ => agent.post(&url),
                };
                if let Some(a) = &auth {
                    r = r.header("authorization", a);
                }
                r.header("content-type", "application/json").send(body.cloned().unwrap_or_else(|| json!({})).to_string())
            }
        };
        let mut res = res.map_err(|e| transport(&self.server, e))?;
        let status = res.status().as_u16();
        if status >= 400 {
            let text = res.body_mut().read_to_string().unwrap_or_default();
            let message = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["message"].as_str().map(String::from)).unwrap_or_else(|| {
                if status == 404 && text.is_empty() { "this doesn't look like an Agora server".into() } else { format!("the server answered HTTP {status}") }
            });
            return Err(ApiError { status, message });
        }
        Ok(res)
    }

    fn json<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<&Value>) -> ApiResult<T> {
        let mut res = self.request(&self.agent, method, path, body)?;
        let text = res.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(|e| transport(&self.server, e))?;
        let text = if text.trim().is_empty() { "null" } else { &text };
        serde_json::from_str(text)
            .map_err(|e| ApiError { status: 0, message: format!("{} answered something unexpected ({e}): is it an Agora server?", self.server) })
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> ApiResult<T> {
        self.json("GET", path, None)
    }

    pub fn post<T: DeserializeOwned>(&self, path: &str, body: &Value) -> ApiResult<T> {
        self.json("POST", path, Some(body))
    }

    pub fn patch<T: DeserializeOwned>(&self, path: &str, body: &Value) -> ApiResult<T> {
        self.json("PATCH", path, Some(body))
    }

    pub fn put<T: DeserializeOwned>(&self, path: &str, body: &Value) -> ApiResult<T> {
        self.json("PUT", path, Some(body))
    }

    pub fn delete(&self, path: &str) -> ApiResult<()> {
        self.request(&self.agent, "DELETE", path, None).map(|_| ())
    }

    /// The bytes of a download (an attachment, a file), signed in.
    pub fn bytes(&self, path: &str) -> ApiResult<Vec<u8>> {
        let mut res = self.request(&self.agent, "GET", path, None)?;
        res.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().map_err(|e| transport(&self.server, e))
    }

    // ---- signing in ----

    pub fn login_start(&self, device_name: &str) -> ApiResult<LoginStart> {
        self.post("/desktop/login/start", &json!({ "deviceName": device_name, "platform": crate::platform(), "appVersion": crate::APP_VERSION }))
    }

    pub fn login_poll(&self, poll_token: &str) -> ApiResult<LoginState> {
        let v: Value = self.post("/desktop/login/poll", &json!({ "pollToken": poll_token }))?;
        Ok(match v["status"].as_str().unwrap_or_default() {
            "approved" => LoginState::Approved {
                token: v["token"].as_str().unwrap_or_default().to_string(),
                device_id: v["deviceId"].as_str().unwrap_or_default().to_string(),
                user: serde_json::from_value(v["user"].clone()).unwrap_or_default(),
            },
            "denied" => LoginState::Denied,
            "expired" => LoginState::Expired,
            _ => LoginState::Pending,
        })
    }

    // ---- the account ----

    pub fn me(&self) -> ApiResult<Me> {
        self.get("/me")
    }

    pub fn policy(&self) -> ApiResult<Policy> {
        self.get("/desktop/policy")
    }

    pub fn models(&self) -> ApiResult<Vec<Model>> {
        self.get("/models")
    }

    /// Signs this device out on the server.
    pub fn sign_out(&self, device_id: &str) -> ApiResult<()> {
        self.delete(&format!("/me/devices/{device_id}"))
    }

    // ---- chats ----

    /// The person's chats, those of their sub-agents included (`parent_id`; a server that knows
    /// none ignores the parameter); `project`: only those of that project.
    pub fn chats(&self, search: &str, project: Option<&str>) -> ApiResult<Vec<ChatSummary>> {
        let q: String = url::form_urlencoded::byte_serialize(search.trim().as_bytes()).collect();
        let project: String = project
            .filter(|p| !p.is_empty())
            .map(|p| format!("&project={}", url::form_urlencoded::byte_serialize(p.as_bytes()).collect::<String>()))
            .unwrap_or_default();
        self.get(&format!("/chats?limit=200&agents=true&q={q}{project}"))
    }

    /// Makes a project of the person's own.
    pub fn create_project(&self, name: &str, description: &str, instructions: &str) -> ApiResult<ProjectSummary> {
        self.post("/projects", &json!({ "name": name, "description": description, "instructions": instructions }))
    }

    /// Adds a file to a project: text of any kind, an image or a PDF.
    pub fn add_project_file(&self, project: &str, path: &std::path::Path) -> Result<(), String> {
        use base64::Engine;
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "file".into());
        let size = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?.len();
        if size > 20 * 1024 * 1024 {
            return Err(format!("{name}: too large (at most 20 MB)"));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{name}: {e}"))?;
        let body = json!({ "name": name, "mediaType": media_type(&name).unwrap_or_default(), "data": base64::engine::general_purpose::STANDARD.encode(bytes) });
        self.post::<Value>(&format!("/projects/{project}/files"), &body).map(|_| ()).map_err(|e| e.to_string())
    }

    /// The person's projects and those shared with them.
    pub fn projects(&self) -> ApiResult<Vec<ProjectSummary>> {
        self.get("/projects")
    }

    /// A chat with all its messages. Only what changed since it was last loaded is sent.
    pub fn chat(&self, id: &str) -> ApiResult<ChatDetail> {
        let kept = self.kept.lock().expect("kept chats").iter().find(|k| k.id == id).cloned();
        let mut detail = match kept {
            Some(k) => self.chat_since(id, &k)?,
            None => self.get(&format!("/chats/{id}"))?,
        };
        // (a server that doesn't know `since` gives no `syncedAt`)
        if let Some(synced_at) = detail.synced_at.take() {
            let now = Arc::new(KeptChat { id: id.to_string(), synced_at, messages: detail.messages.clone() });
            let mut all = self.kept.lock().expect("kept chats");
            all.retain(|k| k.id != id);
            all.push_front(now);
            all.truncate(KEPT_CHATS);
        }
        Ok(detail)
    }

    fn chat_since(&self, id: &str, kept: &KeptChat) -> ApiResult<ChatDetail> {
        let since: String = url::form_urlencoded::byte_serialize(kept.synced_at.as_bytes()).collect();
        let mut detail: ChatDetail = self.get(&format!("/chats/{id}?since={since}"))?;
        let Some(ids) = detail.ids.take() else { return Ok(detail) };
        match put_together(&kept.messages, std::mem::take(&mut detail.messages), &ids) {
            Some(messages) => Ok(ChatDetail { messages, ..detail }),
            None => self.get(&format!("/chats/{id}")),
        }
    }

    pub fn create_chat(&self, model_id: Option<&str>, project: Option<&str>) -> ApiResult<Chat> {
        self.create_chat_with(model_id, project, None, &json!({}))
    }

    /// A new chat with its own instructions and settings (`webSearch`, `knowledge`, `mcp`,
    /// `cloud`, `effort`, `cloudEnv`).
    pub fn create_chat_with(&self, model_id: Option<&str>, project: Option<&str>, system_prompt: Option<&str>, settings: &Value) -> ApiResult<Chat> {
        self.post(
            "/chats",
            &json!({
                "modelId": model_id,
                "projectId": project.filter(|p| !p.is_empty()),
                "systemPrompt": system_prompt.filter(|p| !p.trim().is_empty()),
                "settings": settings,
            }),
        )
    }

    pub fn rename_chat(&self, id: &str, title: &str) -> ApiResult<Chat> {
        self.patch(&format!("/chats/{id}"), &json!({ "title": title }))
    }

    /// Changes a chat: `title`, `pinned`, `modelId`, `systemPrompt`, `settings` (merged),
    /// `leafId` (the branch shown), `projectId`.
    pub fn update_chat(&self, id: &str, patch: &Value) -> ApiResult<Chat> {
        self.patch(&format!("/chats/{id}"), patch)
    }

    /// The person has seen the chat's answers.
    pub fn mark_read(&self, id: &str) -> ApiResult<()> {
        self.request(&self.agent, "POST", &format!("/chats/{id}/read"), None).map(|_| ())
    }

    /// The chats with a tool call waiting for the person.
    pub fn waiting(&self) -> ApiResult<Vec<String>> {
        let v: Value = self.get("/chats/waiting")?;
        Ok(v["chats"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(String::from)).collect())
    }

    /// Allows or declines a call of a server-side tool that waits for the person.
    pub fn decide(&self, call_id: &str, allow: bool) -> ApiResult<()> {
        self.request(&self.agent, "POST", &format!("/tool-calls/{call_id}/decision"), Some(&json!({ "allow": allow }))).map(|_| ())
    }

    /// `/schedule …`: the server sends a prompt in the chat on a schedule (`text` like
    /// `daily 08:00 Summarize the news`). Answers with `label`, `next`, `prompt`.
    pub fn set_schedule(&self, chat: &str, text: &str, tz: &str) -> ApiResult<Value> {
        self.put(&format!("/chats/{chat}/schedule"), &json!({ "text": text, "tz": tz }))
    }

    pub fn delete_schedule(&self, chat: &str) -> ApiResult<()> {
        self.delete(&format!("/chats/{chat}/schedule"))
    }

    pub fn delete_chat(&self, id: &str) -> ApiResult<()> {
        self.delete(&format!("/chats/{id}"))
    }

    pub fn stop(&self, message_id: &str) -> ApiResult<()> {
        self.request(&self.agent, "POST", &format!("/messages/{message_id}/stop"), None).map(|_| ())
    }

    /// Sends a message and follows the answer: `on_event` gets each event of the stream
    /// (`start`, `text`, `reasoning`, `part`, `title`, `done`, `end`) until it returns false.
    pub fn send(&self, chat_id: &str, msg: &SendMessage, on_event: impl FnMut(&Value) -> bool) -> ApiResult<()> {
        let body = serde_json::to_value(msg).unwrap_or_default();
        self.events("POST", &format!("/chats/{chat_id}/messages"), Some(&body), on_event)
    }

    /// Writes the answer to the user message `message` again (a new branch beside the old one).
    pub fn regenerate(&self, chat_id: &str, message: &str, options: &SendMessage, on_event: impl FnMut(&Value) -> bool) -> ApiResult<()> {
        let mut body = serde_json::to_value(options).unwrap_or_default();
        if let Some(o) = body.as_object_mut() {
            for key in ["content", "parentId", "attachments", "command"] {
                o.remove(key);
            }
            o.insert("messageId".into(), Value::String(message.to_string()));
        }
        self.events("POST", &format!("/chats/{chat_id}/regenerate"), Some(&body), on_event)
    }

    /// Puts a message in the chat's queue on the server, which sends it when the answer ends
    /// (`now`: what waits goes out at once).
    pub fn queue_add(&self, chat_id: &str, msg: &SendMessage, now: bool) -> ApiResult<QueueChange> {
        let mut body = serde_json::to_value(msg).unwrap_or_default();
        if let Some(o) = body.as_object_mut() {
            o.remove("parentId");
            o.remove("command");
            o.insert("send".into(), Value::Bool(now));
        }
        self.post(&format!("/chats/{chat_id}/queue"), &body)
    }

    /// Sends what waits in the chat's queue now.
    pub fn queue_send(&self, chat_id: &str) -> ApiResult<QueueChange> {
        self.post(&format!("/chats/{chat_id}/queue/send"), &Value::Null)
    }

    /// Takes a message out of the chat's queue.
    pub fn queue_remove(&self, chat_id: &str, item: &str) -> ApiResult<QueueChange> {
        self.json("DELETE", &format!("/chats/{chat_id}/queue/{item}"), None)
    }

    /// Follows an answer that is being written (after a restart of the app).
    pub fn follow(&self, message_id: &str, on_event: impl FnMut(&Value) -> bool) -> ApiResult<()> {
        self.events("GET", &format!("/messages/{message_id}/stream"), None, on_event)
    }

    fn events(&self, method: &str, path: &str, body: Option<&Value>, mut on_event: impl FnMut(&Value) -> bool) -> ApiResult<()> {
        let res = self.request(&self.streaming, method, path, body)?;
        let reader = BufReader::new(res.into_body().into_reader());
        let mut data = String::new();
        for line in reader.lines() {
            let line = line.map_err(|e| ApiError { status: 0, message: format!("the connection to {} was lost: {e}", self.server) })?;
            if let Some(d) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(d.strip_prefix(' ').unwrap_or(d));
            } else if line.is_empty() && !data.is_empty() {
                let ev = serde_json::from_str::<Value>(&data);
                data.clear();
                if let Ok(ev) = ev {
                    let end = ev["type"] == "end";
                    if !on_event(&ev) || end {
                        return Ok(());
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_agent_chats_are_read_and_older_servers_too() {
        let list: Vec<ChatSummary> = serde_json::from_value(json!([{ "id": "a", "title": "A" }, { "id": "b", "title": "B", "parentId": "a" }])).unwrap();
        assert_eq!((list[0].parent_id.as_deref(), list[1].parent_id.as_deref()), (None, Some("a")));
        let detail: ChatDetail = serde_json::from_value(json!({
            "chat": { "id": "b", "title": "B", "parentChatId": "a", "agent": { "background": true, "worktree": ".worktrees/agent-1", "branch": "agent/1" } },
            "parent": { "id": "a", "title": "A" }, "messages": [], "live": []
        }))
        .unwrap();
        assert_eq!(detail.parent, Some(ChatParent { id: "a".into(), title: "A".into() }));
        assert_eq!(detail.chat.agent["branch"], "agent/1");
        // a server without sub-agents' chats, and an ordinary chat (`agent: null`, `parent: null`)
        let plain: ChatDetail = serde_json::from_value(json!({ "chat": { "id": "a", "title": "A" }, "messages": [] })).unwrap();
        assert!(plain.parent.is_none() && plain.chat.agent.is_null() && plain.chat.parent_chat_id.is_none());
        let nulls: ChatDetail = serde_json::from_value(json!({ "chat": { "id": "a", "agent": null, "parentChatId": null }, "parent": null })).unwrap();
        assert!(nulls.parent.is_none() && nulls.chat.agent.is_null());
    }

    #[test]
    fn a_chat_loaded_again_asks_only_for_what_changed() {
        let msg = |id: &str, text: &str| json!({ "id": id, "content": text });
        let answers = [
            json!({ "chat": { "id": "c" }, "syncedAt": "2026-12-29T10:00:00+00:00", "messages": [msg("a", "1"), msg("b", "1"), msg("x", "1")] }),
            // b changed, d is new, x is gone
            json!({ "chat": { "id": "c" }, "syncedAt": "T2", "messages": [msg("b", "2"), msg("d", "1")], "ids": ["a", "b", "d"] }),
            // e is in neither: the whole chat
            json!({ "chat": { "id": "c" }, "syncedAt": "T3", "messages": [], "ids": ["a", "b", "d", "e"] }),
            json!({ "chat": { "id": "c" }, "syncedAt": "T4", "messages": [msg("a", "1"), msg("e", "1")] }),
            // nothing changed
            json!({ "chat": { "id": "c" }, "syncedAt": "T5", "messages": [], "ids": ["a", "e"] }),
        ];
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = Client::new(&format!("http://{}", listener.local_addr().unwrap()), None);
        let server = std::thread::spawn(move || {
            let mut asked = Vec::new();
            for a in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines().map(|l| l.unwrap());
                asked.push(lines.next().unwrap().split(' ').nth(1).unwrap().to_string());
                lines.find(|l| l.is_empty());
                let body = a.to_string();
                let head = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", body.len());
                std::io::Write::write_all(&mut stream, (head + &body).as_bytes()).unwrap();
            }
            asked
        });
        let load = || client.chat("c").unwrap().messages.iter().map(|m| format!("{}{}", m.id, m.content)).collect::<Vec<_>>().join(" ");
        assert_eq!(load(), "a1 b1 x1");
        assert_eq!(load(), "a1 b2 d1");
        assert_eq!(load(), "a1 e1");
        assert_eq!(load(), "a1 e1");
        assert_eq!(
            server.join().unwrap(),
            ["/api/chats/c", "/api/chats/c?since=2026-12-29T10%3A00%3A00%2B00%3A00", "/api/chats/c?since=T2", "/api/chats/c", "/api/chats/c?since=T4"]
        );
    }

    #[test]
    fn websocket_address() {
        assert_eq!(Client::new("https://agora.example.com/", None).ws_url(), "wss://agora.example.com/api/desktop/ws");
        assert_eq!(Client::new("http://127.0.0.1:8790", None).ws_url(), "ws://127.0.0.1:8790/api/desktop/ws");
    }
}
