//! The app's connection to the server: a WebSocket that stays open. The server sends the
//! policy and tool calls; the app answers with each connector's tools, progress and results.
//! It reconnects by itself.

use std::collections::HashMap;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::client::IntoClientRequest;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::local_servers::{Kind, Piece};
use crate::ollama::LocalModel;
use crate::protocol::{Call, Policy, ToolInfo};
use crate::tools::{CallCtx, Host};

/// What the app shows about the connection.
#[derive(Debug, Clone)]
pub enum BridgeEvent {
    Connecting,
    Connected,
    Policy(Policy),
    /// The connection was lost; another attempt follows.
    Disconnected(String),
    /// The server doesn't take this device any more (signed out, revoked, the app turned off
    /// for the account). No further attempts.
    SignedOut(String),
    CallStarted(Call),
    CallFinished {
        id: String,
        status: String,
    },
    /// A shared model of this computer started (`true`) or finished answering someone.
    Serving {
        model: String,
        started: bool,
    },
}

/// A handle to the running bridge.
pub struct Bridge {
    stop: Arc<AtomicBool>,
    out: mpsc::Sender<Outgoing>,
    host: Arc<Host>,
    announced: Announced,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The shared models the server was told last on this connection (`None`: nothing yet).
type Announced = Arc<Mutex<Option<Vec<LocalModel>>>>;

/// How often the app looks whether Ollama has (or lost) the shared models.
const MODELS_CHECK: Duration = Duration::from_secs(60);

/// Looks up the shared models and tells the server, when they changed (or `always`).
fn announce(host: &Arc<Host>, out: &mpsc::Sender<Outgoing>, announced: &Announced, always: bool) {
    let (host, out, announced) = (host.clone(), out.clone(), announced.clone());
    std::thread::spawn(move || {
        let models = host.shared_models();
        let mut last = announced.lock().expect("announced");
        if always || last.as_ref() != Some(&models) {
            let _ = out.send(crate::ollama::models_message(&models).into());
            *last = Some(models);
        }
    });
}

impl Bridge {
    /// Connects and keeps connected on a thread of its own.
    pub fn start(ws_url: String, token: String, host: Arc<Host>, events: impl Fn(BridgeEvent) + Send + Sync + 'static) -> Bridge {
        let stop = Arc::new(AtomicBool::new(false));
        let (out, rx) = mpsc::channel::<Outgoing>();
        let announced: Announced = Default::default();
        let thread = {
            let (stop, out, host, announced) = (stop.clone(), out.clone(), host.clone(), announced.clone());
            std::thread::Builder::new()
                .name("agora-bridge".into())
                .spawn(move || run(&ws_url, &token, host, Arc::new(events), stop, out, rx, announced))
                .expect("bridge thread")
        };
        Bridge { stop, out, host, announced, thread: Some(thread) }
    }

    /// Tells the server the connectors' tools again (after one was restarted).
    pub fn send_tools(&self, tools: &[(String, Vec<ToolInfo>)]) {
        let _ = self.out.send(tools_message(tools).into());
    }

    /// Tells the server which Ollama models this computer shares now (after the person
    /// changed the choice). Asking Ollama happens on a thread of its own.
    pub fn announce_models(&self) {
        announce(&self.host, &self.out, &self.announced, true);
    }

    /// Tells the server whether the SSH bridge is open here (after the person opened or closed it).
    pub fn announce_ssh(&self) {
        let _ = self.out.send(ssh_message(&self.host).into());
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ssh_message(host: &Host) -> Value {
    json!({ "type": "bridge", "open": host.ssh().is_open() })
}

fn tools_message(tools: &[(String, Vec<ToolInfo>)]) -> Value {
    json!({ "type": "tools", "connectors": tools.iter().map(|(id, tools)| json!({ "id": id, "tools": tools })).collect::<Vec<_>>() })
}

/// What goes out on the connection: a message, or a piece of a model's answer.
enum Outgoing {
    Json(Value),
    Binary(Vec<u8>),
}

impl From<Value> for Outgoing {
    fn from(v: Value) -> Self {
        Outgoing::Json(v)
    }
}

/// A binary frame of `model_response_chunk`: the request id's length (one byte), the id
/// (UTF-8), then at most [`crate::local_servers::MAX_CHUNK`] bytes of the answer.
pub fn chunk_frame(request_id: &str, data: &[u8]) -> Vec<u8> {
    let id = &request_id.as_bytes()[..request_id.len().min(255)];
    let mut frame = Vec::with_capacity(1 + id.len() + data.len());
    frame.push(id.len() as u8);
    frame.extend_from_slice(id);
    frame.extend_from_slice(data);
    frame
}

/// Answers a `model_request`: checks that the model is shared and the path allowed for its
/// kind, starts its server if need be (telling `model_status`), and passes the answer back as
/// `model_response_head`, binary chunks and `model_response_end` (or `model_error`).
fn serve_model_request(host: &Host, msg: &Value, cancel: &AtomicBool, out: &mpsc::Sender<Outgoing>) {
    let id = msg["request_id"].as_str().unwrap_or_default();
    let send = |kind: &str, mut v: Value| {
        v["type"] = json!(kind);
        v["request_id"] = json!(id);
        let _ = out.send(v.into());
    };
    let fail = |message: String| send("model_error", json!({ "message": message }));
    let model = msg["model"].as_str().unwrap_or_default();
    let method = msg["method"].as_str().unwrap_or("POST").to_ascii_uppercase();
    let path = msg["path"].as_str().unwrap_or_default();
    let policy = host.policy();
    if !policy.share_models {
        return fail("sharing models isn't allowed for this person any more".into());
    }
    let sharing = host.sharing();
    let managed = host.servers().server_for(model).filter(|s| s.shared);
    let kind = match &managed {
        Some(s) => s.kind,
        None if sharing.models.iter().any(|m| m == model) => Kind::Chat,
        None => return fail(format!("{model} isn't shared from this computer")),
    };
    if !policy.shares(kind) {
        return fail(format!("sharing {} models isn't allowed", kind.as_str()));
    }
    if !kind.allows(&method, path) {
        return fail(format!("{method} {path} isn't passed to {} models", kind.as_str()));
    }
    let body = match (msg.get("body_base64").and_then(Value::as_str), msg.get("body")) {
        (Some(b64), _) => match base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64) {
            Ok(b) => Some(b),
            Err(_) => return fail("body_base64 isn't base64".into()),
        },
        (None, Some(Value::String(s))) => Some(s.as_bytes().to_vec()),
        (None, Some(v)) if !v.is_null() => Some(v.to_string().into_bytes()),
        _ => None,
    };
    let lease = match managed {
        // (how long a start or a wait for room may take, so the server waits that much longer)
        Some(s) => {
            match host.servers().acquire(model, cancel, &|state| send("model_status", json!({ "state": state, "timeoutSeconds": s.start_timeout_seconds }))) {
                Ok(l) => Some(l),
                Err(e) => return fail(e),
            }
        }
        None => {
            send("model_status", json!({ "state": "running" }));
            None
        }
    };
    let (base, key) = match &lease {
        Some(l) => (l.base_url.clone(), l.api_key.clone()),
        None => (format!("{}/v1", sharing.base()), None),
    };
    crate::local_servers::forward(&base, key.as_deref(), &method, path, &msg["headers"], body, cancel, &|piece| match piece {
        Piece::Head { status, headers } => send("model_response_head", json!({ "status": status, "headers": headers })),
        Piece::Chunk(d) => {
            let _ = out.send(Outgoing::Binary(chunk_frame(id, &d)));
        }
        Piece::End(None) => send("model_response_end", json!({})),
        Piece::End(Some(e)) => fail(e),
    });
}

/// A chat request of a server that only knows `llm` (Ollama's way) for a managed chat server:
/// the same `llmHead`, `llmChunk` (whole lines) and `llmEnd`.
fn relay_managed(host: &Host, path: &str, body: &Value, cancel: &AtomicBool, send: &dyn Fn(&str, Value)) {
    let refuse = |status: u16, message: &str| {
        send("llmHead", json!({ "status": status }));
        send("llmChunk", json!({ "data": json!({ "error": { "message": message } }).to_string() }));
        send("llmEnd", json!({ "error": null }));
    };
    let model = body["model"].as_str().unwrap_or_default();
    if !host.policy().share_models {
        return refuse(403, "sharing models isn't allowed for this person any more");
    }
    if path != "/chat/completions" {
        return refuse(404, "only chat completions are answered for shared models");
    }
    let lease = match host.servers().acquire(model, cancel, &|_| {}) {
        Ok(l) => l,
        Err(e) => return refuse(503, &e),
    };
    let headed = std::cell::Cell::new(false);
    let pending = std::cell::RefCell::new(Vec::<u8>::new());
    let headers = json!({ "content-type": "application/json" });
    crate::local_servers::forward(&lease.base_url, lease.api_key.as_deref(), "POST", path, &headers, Some(body.to_string().into_bytes()), cancel, &|piece| {
        match piece {
            Piece::Head { status, .. } => {
                headed.set(true);
                send("llmHead", json!({ "status": status }));
            }
            Piece::Chunk(d) => {
                let mut buf = pending.borrow_mut();
                buf.extend(d);
                while let Some(at) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=at).collect();
                    send("llmChunk", json!({ "data": String::from_utf8_lossy(&line) }));
                }
            }
            Piece::End(e) if !headed.get() => refuse(502, e.as_deref().unwrap_or("no answer")),
            Piece::End(e) => {
                let rest = std::mem::take(&mut *pending.borrow_mut());
                if !rest.is_empty() {
                    send("llmChunk", json!({ "data": String::from_utf8_lossy(&rest) }));
                }
                send("llmEnd", json!({ "error": e }));
            }
        }
    });
}

type Socket = WebSocket<MaybeTlsStream<TcpStream>>;

fn set_timeout(ws: &Socket, t: Duration) {
    let tcp = match ws.get_ref() {
        MaybeTlsStream::Plain(s) => Some(s),
        MaybeTlsStream::Rustls(s) => Some(s.get_ref()),
        _ => None,
    };
    if let Some(tcp) = tcp {
        let _ = tcp.set_read_timeout(Some(t));
        let _ = tcp.set_nodelay(true);
    }
}

enum End {
    Stopped,
    Lost(String),
    SignedOut(String),
}

#[allow(clippy::too_many_arguments)]
fn run(
    url: &str,
    token: &str,
    host: Arc<Host>,
    events: Arc<dyn Fn(BridgeEvent) + Send + Sync>,
    stop: Arc<AtomicBool>,
    out: mpsc::Sender<Outgoing>,
    rx: mpsc::Receiver<Outgoing>,
    announced: Announced,
) {
    let mut wait = Duration::from_secs(1);
    while !stop.load(Ordering::SeqCst) {
        events(BridgeEvent::Connecting);
        let started = Instant::now();
        match session(url, token, &host, &events, &stop, &out, &rx, &announced) {
            End::Stopped => break,
            End::SignedOut(reason) => {
                events(BridgeEvent::SignedOut(reason));
                break;
            }
            End::Lost(reason) => {
                tracing::info!("connection to the server lost: {reason}");
                events(BridgeEvent::Disconnected(reason));
            }
        }
        // a connection that held resets the backoff
        wait = if started.elapsed() > Duration::from_secs(30) { Duration::from_secs(1) } else { (wait * 2).min(Duration::from_secs(30)) };
        let until = Instant::now() + wait;
        while Instant::now() < until && !stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn session(
    url: &str,
    token: &str,
    host: &Arc<Host>,
    events: &Arc<dyn Fn(BridgeEvent) + Send + Sync>,
    stop: &AtomicBool,
    out: &mpsc::Sender<Outgoing>,
    rx: &mpsc::Receiver<Outgoing>,
    announced: &Announced,
) -> End {
    let mut request = match url.into_client_request() {
        Ok(r) => r,
        Err(e) => return End::Lost(format!("{url}: {e}")),
    };
    let Ok(auth) = format!("Bearer {token}").parse() else { return End::SignedOut("the saved sign-in is unusable".into()) };
    request.headers_mut().insert("authorization", auth);
    let mut ws: Socket = match tungstenite::connect(request) {
        Ok((ws, _)) => ws,
        Err(tungstenite::Error::Http(res)) if matches!(res.status().as_u16(), 401 | 403) => {
            let said = res.body().as_ref().and_then(|b| serde_json::from_slice::<Value>(b).ok()).and_then(|v| v["message"].as_str().map(String::from));
            return End::SignedOut(said.filter(|_| res.status().as_u16() == 403).unwrap_or_else(|| "This device isn't signed in any more.".into()));
        }
        Err(e) => return End::Lost(e.to_string()),
    };
    set_timeout(&ws, Duration::from_millis(100));
    events(BridgeEvent::Connected);
    // anything queued for an earlier connection is stale
    while rx.try_recv().is_ok() {}
    // the server forgets what a computer shares when its connection ends
    *announced.lock().expect("announced") = None;
    let mut models_checked = Instant::now();
    let cancels: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut last_heard = Instant::now();
    let end = loop {
        if stop.load(Ordering::SeqCst) {
            let _ = ws.close(None);
            break End::Stopped;
        }
        // Ollama may have been started or stopped, or a model pulled or removed, since
        if models_checked.elapsed() > MODELS_CHECK {
            models_checked = Instant::now();
            if host.policy().share_models && !host.sharing().is_empty() {
                announce(host, out, announced, false);
            }
        }
        let mut failed = None;
        while let Ok(msg) = rx.try_recv() {
            let frame = match msg {
                Outgoing::Json(v) => Message::Text(v.to_string().into()),
                Outgoing::Binary(b) => Message::Binary(b.into()),
            };
            if let Err(e) = ws.send(frame) {
                failed = Some(e.to_string());
                break;
            }
        }
        if let Some(e) = failed {
            break End::Lost(e);
        }
        let text = match ws.read() {
            Ok(Message::Text(t)) => t,
            Ok(Message::Close(_)) => break End::Lost("the server closed the connection".into()),
            Ok(_) => {
                last_heard = Instant::now();
                continue;
            }
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {
                // the server pings every 25 seconds
                if last_heard.elapsed() > Duration::from_secs(90) {
                    break End::Lost("the server went quiet".into());
                }
                continue;
            }
            Err(e) => break End::Lost(e.to_string()),
        };
        last_heard = Instant::now();
        let Ok(msg) = serde_json::from_str::<Value>(&text) else { continue };
        match msg["type"].as_str().unwrap_or_default() {
            "policy" => {
                let policy: Policy = serde_json::from_value(msg["policy"].clone()).unwrap_or_default();
                events(BridgeEvent::Policy(policy.clone()));
                // connectors start on a thread of their own: a slow one doesn't hold up calls
                let (host, out, announced) = (host.clone(), out.clone(), announced.clone());
                std::thread::spawn(move || {
                    let (share, bridge) = (policy.share_models, policy.bridge.is_some());
                    let tools = host.set_policy(policy);
                    let _ = out.send(tools_message(&tools).into());
                    // (it may have stayed open over a lost connection)
                    if bridge {
                        let _ = out.send(ssh_message(&host).into());
                    }
                    // a server that doesn't know shared models has no use for the message
                    if share || announced.lock().expect("announced").as_ref().is_some_and(|m| !m.is_empty()) {
                        announce(&host, &out, &announced, true);
                    }
                });
            }
            // someone asks a model this computer shares
            "llm" => {
                let Some(id) = msg["id"].as_str().map(String::from) else { continue };
                let cancel = Arc::new(AtomicBool::new(false));
                cancels.lock().expect("cancels").insert(id.clone(), cancel.clone());
                let (host, out, events, cancels) = (host.clone(), out.clone(), events.clone(), cancels.clone());
                std::thread::spawn(move || {
                    let model = msg["body"]["model"].as_str().unwrap_or_default().to_string();
                    events(BridgeEvent::Serving { model: model.clone(), started: true });
                    let send = |kind: &str, mut v: Value| {
                        v["type"] = json!(kind);
                        v["id"] = json!(id);
                        let _ = out.send(v.into());
                    };
                    let path = msg["path"].as_str().unwrap_or_default();
                    if host.servers().server_for(&model).is_some_and(|s| s.shared) {
                        relay_managed(&host, path, &msg["body"], &cancel, &send);
                    } else {
                        crate::ollama::relay(&host.sharing(), host.policy().share_models, path, &msg["body"], &cancel, &send);
                    }
                    cancels.lock().expect("cancels").remove(&id);
                    events(BridgeEvent::Serving { model, started: false });
                });
            }
            // the same for any kind of shared model, answered in pieces (binary frames)
            "model_request" => {
                let Some(id) = msg["request_id"].as_str().map(String::from) else { continue };
                let cancel = Arc::new(AtomicBool::new(false));
                cancels.lock().expect("cancels").insert(id.clone(), cancel.clone());
                let (host, out, events, cancels) = (host.clone(), out.clone(), events.clone(), cancels.clone());
                std::thread::spawn(move || {
                    let model = msg["model"].as_str().unwrap_or_default().to_string();
                    events(BridgeEvent::Serving { model: model.clone(), started: true });
                    serve_model_request(&host, &msg, &cancel, &out);
                    cancels.lock().expect("cancels").remove(&id);
                    events(BridgeEvent::Serving { model, started: false });
                });
            }
            "model_cancel" => {
                if let Some(c) = msg["request_id"].as_str().and_then(|id| cancels.lock().expect("cancels").get(id).cloned()) {
                    c.store(true, Ordering::SeqCst);
                }
            }
            "call" => {
                let Ok(call) = serde_json::from_value::<Call>(msg.clone()) else { continue };
                let cancel = Arc::new(AtomicBool::new(false));
                cancels.lock().expect("cancels").insert(call.id.clone(), cancel.clone());
                let (host, out, events, cancels) = (host.clone(), out.clone(), events.clone(), cancels.clone());
                std::thread::spawn(move || {
                    events(BridgeEvent::CallStarted(call.clone()));
                    let progress_out = out.clone();
                    let id = call.id.clone();
                    let progress = move |text: &str| {
                        if !text.is_empty() {
                            let _ = progress_out.send(json!({ "type": "progress", "id": id, "text": text }).into());
                        }
                    };
                    let result =
                        host.run(&call, &CallCtx { id: &call.id, chat: &call.chat_id, message: &call.message_id, cancel: &cancel, progress: &progress });
                    cancels.lock().expect("cancels").remove(&call.id);
                    let _ =
                        out.send(json!({ "type": "result", "id": call.id, "content": result.content, "isError": result.is_error, "status": result.status, "media": result.media }).into());
                    events(BridgeEvent::CallFinished { id: call.id.clone(), status: result.status.to_string() });
                });
            }
            "cancel" => {
                if let Some(c) = msg["id"].as_str().and_then(|id| cancels.lock().expect("cancels").get(id).cloned()) {
                    c.store(true, Ordering::SeqCst);
                }
            }
            "bye" => break End::SignedOut(msg["reason"].as_str().unwrap_or("The server ended the connection.").to_string()),
            _ => {}
        }
    };
    // calls still running belong to a connection that is gone
    for c in cancels.lock().expect("cancels").values() {
        c.store(true, Ordering::SeqCst);
    }
    end
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::local_servers::tests::{free_ports, python_server};
    use crate::tools::{ApprovalRequest, Approver, Decision};

    struct No;
    impl Approver for No {
        fn ask(&self, _: &ApprovalRequest, _: &AtomicBool) -> Decision {
            Decision::Deny
        }
    }

    fn collect(host: &Host, msg: Value) -> Vec<Outgoing> {
        let (tx, rx) = mpsc::channel();
        serve_model_request(host, &msg, &AtomicBool::new(false), &tx);
        drop(tx);
        rx.into_iter().collect()
    }

    fn json_of(o: &[Outgoing]) -> Vec<Value> {
        o.iter().filter_map(|o| if let Outgoing::Json(v) = o { Some(v.clone()) } else { None }).collect()
    }

    #[test]
    fn shared_models_of_any_kind_are_answered_through_the_bridge() {
        if std::process::Command::new("python3").arg("--version").output().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("agora-bridge-models-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let [p1, p2] = free_ports();
        let tts = python_server(&dir, p1);
        let mut chat = python_server(&dir, p2);
        chat.kind = Kind::Chat;
        chat.context_length = Some(131072);
        let host = Host::new(crate::config::Paths { config_dir: dir.join("c"), data_dir: dir.join("d") }, Arc::new(No), |_| {});
        host.set_sharing(crate::ollama::Sharing { gpu_budget_gb: 60.0, servers: vec![tts.clone(), chat.clone()], ..Default::default() });
        // a server that knows only chat models is told only those
        host.set_policy(Policy { share_models: true, ..Default::default() });
        let listed = host.shared_models();
        assert_eq!(listed.len(), 1);
        assert_eq!(serde_json::to_value(&listed[0]).unwrap()["contextWindow"], 131072);
        assert_eq!(listed[0].state, "stopped");
        let request = json!({ "type": "model_request", "request_id": "r1", "model": tts.model, "method": "POST", "path": "/audio/speech",
            "headers": { "content-type": "application/json", "authorization": "Bearer stolen" }, "body": { "input": "Hoi" } });
        let refused = json_of(&collect(&host, request.clone()));
        assert_eq!(refused[0]["type"], "model_error");
        assert!(refused[0]["message"].as_str().unwrap().contains("speech"), "{refused:?}");
        host.set_policy(Policy { share_models: true, share_kinds: vec!["speech".into()], ..Default::default() });
        assert_eq!(host.shared_models().len(), 2);
        // a path that isn't allowed for the kind never reaches the server
        let mut wrong = request.clone();
        wrong["path"] = json!("/chat/completions");
        assert_eq!(json_of(&collect(&host, wrong))[0]["type"], "model_error");
        assert_eq!(host.servers().list()[0].state, crate::local_servers::State::Stopped);
        // the right one starts the server and comes back in binary chunks
        let got = collect(&host, request);
        let msgs = json_of(&got);
        let types: Vec<&str> = msgs.iter().map(|m| m["type"].as_str().unwrap()).collect();
        assert_eq!(types, ["model_status", "model_status", "model_response_head", "model_response_end"]);
        assert_eq!((msgs[0]["state"].as_str(), msgs[1]["state"].as_str()), (Some("starting"), Some("running")));
        assert_eq!(msgs[0]["timeoutSeconds"], 30);
        assert_eq!(msgs[2]["headers"]["content-type"], "audio/mpeg");
        let body: Vec<u8> = got
            .iter()
            .filter_map(|o| if let Outgoing::Binary(b) = o { Some(b) } else { None })
            .flat_map(|b| {
                assert_eq!(&b[..3], b"\x02r1");
                b[3..].to_vec()
            })
            .collect();
        // the key comes from this computer, not from the request
        assert_eq!(String::from_utf8(body).unwrap(), "ID3Bearer local-secret|{\"input\":\"Hoi\"}");
        // a chat server answers today's `llm` message too
        let seen = Mutex::new(vec![]);
        relay_managed(&host, "/chat/completions", &json!({ "model": chat.model, "messages": [] }), &AtomicBool::new(false), &|k, v| {
            seen.lock().unwrap().push((k.to_string(), v))
        });
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen[0], ("llmHead".to_string(), json!({ "status": 200 })));
        assert!(seen[1].1["data"].as_str().unwrap().contains("\"messages\":[]"), "{seen:?}");
        assert_eq!(seen.last().unwrap(), &("llmEnd".to_string(), json!({ "error": null })));
        drop(host);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
