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
    out: mpsc::Sender<Value>,
    host: Arc<Host>,
    announced: Announced,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The shared models the server was told last on this connection (`None`: nothing yet).
type Announced = Arc<Mutex<Option<Vec<LocalModel>>>>;

/// How often the app looks whether Ollama has (or lost) the shared models.
const MODELS_CHECK: Duration = Duration::from_secs(60);

/// Looks up the shared models and tells the server, when they changed (or `always`).
fn announce(host: &Arc<Host>, out: &mpsc::Sender<Value>, announced: &Announced, always: bool) {
    let (host, out, announced) = (host.clone(), out.clone(), announced.clone());
    std::thread::spawn(move || {
        let models = host.shared_models();
        let mut last = announced.lock().expect("announced");
        if always || last.as_ref() != Some(&models) {
            let _ = out.send(crate::ollama::models_message(&models));
            *last = Some(models);
        }
    });
}

impl Bridge {
    /// Connects and keeps connected on a thread of its own.
    pub fn start(ws_url: String, token: String, host: Arc<Host>, events: impl Fn(BridgeEvent) + Send + Sync + 'static) -> Bridge {
        let stop = Arc::new(AtomicBool::new(false));
        let (out, rx) = mpsc::channel::<Value>();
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
        let _ = self.out.send(tools_message(tools));
    }

    /// Tells the server which Ollama models this computer shares now (after the person
    /// changed the choice). Asking Ollama happens on a thread of its own.
    pub fn announce_models(&self) {
        announce(&self.host, &self.out, &self.announced, true);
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

fn tools_message(tools: &[(String, Vec<ToolInfo>)]) -> Value {
    json!({ "type": "tools", "connectors": tools.iter().map(|(id, tools)| json!({ "id": id, "tools": tools })).collect::<Vec<_>>() })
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
    out: mpsc::Sender<Value>,
    rx: mpsc::Receiver<Value>,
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
    out: &mpsc::Sender<Value>,
    rx: &mpsc::Receiver<Value>,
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
            if host.policy().share_models && !host.sharing().models.is_empty() {
                announce(host, out, announced, false);
            }
        }
        let mut failed = None;
        while let Ok(msg) = rx.try_recv() {
            if let Err(e) = ws.send(Message::Text(msg.to_string().into())) {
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
                    let share = policy.share_models;
                    let tools = host.set_policy(policy);
                    let _ = out.send(tools_message(&tools));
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
                        let _ = out.send(v);
                    };
                    crate::ollama::relay(&host.sharing(), host.policy().share_models, msg["path"].as_str().unwrap_or_default(), &msg["body"], &cancel, &send);
                    cancels.lock().expect("cancels").remove(&id);
                    events(BridgeEvent::Serving { model, started: false });
                });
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
                            let _ = progress_out.send(json!({ "type": "progress", "id": id, "text": text }));
                        }
                    };
                    let result =
                        host.run(&call, &CallCtx { id: &call.id, chat: &call.chat_id, message: &call.message_id, cancel: &cancel, progress: &progress });
                    cancels.lock().expect("cancels").remove(&call.id);
                    let _ =
                        out.send(json!({ "type": "result", "id": call.id, "content": result.content, "isError": result.is_error, "status": result.status, "media": result.media }));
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
