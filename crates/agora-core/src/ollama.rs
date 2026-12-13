//! Models of the [Ollama](https://ollama.com) on this computer, shared with the other people of
//! the Agora server. The server can't reach this computer, so it sends each request for such a
//! model down the app's connection (`llm`); the app asks Ollama and passes the answer back as it
//! is written. Only the models the person chose are answered for, and only while the
//! organization allows sharing.

use std::io::BufRead;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Where Ollama listens unless the person says otherwise.
pub const DEFAULT_URL: &str = "http://127.0.0.1:11434";

/// The most models one computer shares (the server takes no more).
pub const MAX_SHARED: usize = 50;

/// A model Ollama has, as the server is told about it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalModel {
    /// its name in Ollama, e.g. `llama3.3:70b`
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    pub vision: bool,
    pub tools: bool,
    pub reasoning: bool,
    /// what it does; a server that doesn't know kinds is only told chat models
    pub kind: crate::local_servers::Kind,
    /// `ready`, `stopped`, `starting`, `working` or `failed` (a stopped model starts on demand)
    pub state: String,
    /// bytes on disk (for the list in the settings; the server doesn't use it)
    #[serde(skip_serializing)]
    pub size: u64,
}

/// What the person shares: which Ollama, and which of its models; and the local servers the
/// app runs itself (only those marked `shared` are offered).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sharing {
    /// empty: [`DEFAULT_URL`]
    pub url: String,
    pub models: Vec<String>,
    /// start Ollama (on this computer) when it doesn't answer
    pub autostart: bool,
    /// the `ollama` program; empty: looked up
    pub ollama_path: String,
    pub gpu_budget_gb: f64,
    pub servers: Vec<crate::local_servers::ServerConfig>,
}

impl Sharing {
    pub fn base(&self) -> String {
        base(&self.url)
    }

    /// Nothing is offered.
    pub fn is_empty(&self) -> bool {
        self.models.is_empty() && !self.servers.iter().any(|s| s.shared)
    }
}

/// `http://host:11434/` or `host:11434/v1` → `http://host:11434`.
pub fn base(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    let u = u.strip_suffix("/v1").unwrap_or(u);
    if u.is_empty() {
        DEFAULT_URL.to_string()
    } else if u.contains("://") {
        u.to_string()
    } else {
        format!("http://{u}")
    }
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(timeout)
        .timeout_connect(Some(Duration::from_secs(5)))
        .http_status_as_error(false)
        .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

fn unreachable(base: &str, e: &ureq::Error) -> String {
    match e {
        ureq::Error::ConnectionFailed | ureq::Error::Io(_) => format!("Ollama isn't running at {base}"),
        ureq::Error::Timeout(_) => format!("Ollama at {base} took too long to answer"),
        e => format!("Ollama at {base}: {e}"),
    }
}

/// The models Ollama has that answer in chats (not embedding models), by name.
pub fn list(url: &str) -> Result<Vec<LocalModel>, String> {
    let base = base(url);
    let agent = agent(Some(Duration::from_secs(20)));
    let mut res = agent.get(format!("{base}/api/tags")).call().map_err(|e| unreachable(&base, &e))?;
    let text = res.body_mut().read_to_string().map_err(|e| unreachable(&base, &e))?;
    let tags: Value = serde_json::from_str(&text).ok().filter(|v: &Value| v["models"].is_array()).ok_or(format!("{base} doesn't answer like Ollama"))?;
    let mut out = Vec::new();
    for m in tags["models"].as_array().into_iter().flatten() {
        let Some(name) = m["name"].as_str().or(m["model"].as_str()).filter(|n| !n.is_empty()) else { continue };
        let show: Value = agent
            .post(format!("{base}/api/show"))
            .header("content-type", "application/json")
            .send(json!({ "model": name }).to_string())
            .ok()
            .and_then(|mut r| r.body_mut().with_config().limit(32 * 1024 * 1024).read_to_string().ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null);
        if let Some(model) = describe(name, m["size"].as_u64().unwrap_or(0), &show) {
            out.push(model);
        }
    }
    out.sort_by(|a, b| a.model.cmp(&b.model));
    Ok(out)
}

/// What `/api/show` says about a model; `None` for one that doesn't answer in chats.
fn describe(name: &str, size: u64, show: &Value) -> Option<LocalModel> {
    // an Ollama before `capabilities` existed: take it as a chat model with tools
    let caps: Option<Vec<&str>> = show["capabilities"].as_array().map(|c| c.iter().filter_map(Value::as_str).collect());
    let has = |c: &str, unknown: bool| caps.as_ref().map_or(unknown, |l| l.contains(&c));
    if !has("completion", true) {
        return None;
    }
    let context_window = show["model_info"].as_object().and_then(|o| o.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, v)| v.as_u64()));
    Some(LocalModel {
        model: name.to_string(),
        context_window,
        vision: has("vision", false),
        tools: has("tools", true),
        reasoning: has("thinking", false),
        kind: crate::local_servers::Kind::Chat,
        state: "ready".into(),
        size,
    })
}

/// The chosen models that Ollama has right now (none when it isn't running).
pub fn shared(sharing: &Sharing) -> Vec<LocalModel> {
    if sharing.models.is_empty() {
        return vec![];
    }
    match list(&sharing.url) {
        Ok(all) => all.into_iter().filter(|m| sharing.models.contains(&m.model)).take(MAX_SHARED).collect(),
        Err(e) => {
            tracing::info!("no models shared: {e}");
            vec![]
        }
    }
}

/// The message that tells the server what this computer shares now.
pub fn models_message(models: &[LocalModel]) -> Value {
    // `modelRequests`: this app answers `model_request` (any kind of model, binary answers)
    json!({ "type": "models", "models": models, "modelRequests": true })
}

fn failure(status: u16, message: &str) -> [Value; 2] {
    [json!({ "status": status }), json!({ "data": json!({ "error": { "message": message } }).to_string() })]
}

/// Answers one request of the server for a shared model: `out` gets `llmHead` (the status),
/// `llmChunk`s (the body, in whole lines) and `llmEnd`, each without `type` and `id` yet.
/// `allowed` is whether the organization lets this person share models at all.
pub fn relay(sharing: &Sharing, allowed: bool, path: &str, body: &Value, cancel: &AtomicBool, out: &dyn Fn(&str, Value)) {
    let refuse = |status: u16, message: &str| {
        let [head, chunk] = failure(status, message);
        out("llmHead", head);
        out("llmChunk", chunk);
        out("llmEnd", json!({ "error": null }));
    };
    let model = body["model"].as_str().unwrap_or_default();
    if !allowed {
        return refuse(403, "sharing models isn't allowed for this person any more");
    }
    if path != "/chat/completions" {
        return refuse(404, "only chat completions are answered for shared models");
    }
    if !sharing.models.iter().any(|m| m == model) {
        return refuse(404, &format!("{model} isn't shared from this computer"));
    }
    let base = sharing.base();
    let res = agent(None).post(format!("{base}/v1/chat/completions")).header("content-type", "application/json").send(body.to_string());
    let res = match res {
        Ok(r) => r,
        Err(e) => return refuse(502, &unreachable(&base, &e)),
    };
    out("llmHead", json!({ "status": res.status().as_u16() }));
    // the body is read on a thread of its own, so a Stop is noticed while Ollama is silent;
    // that thread ends (and closes the connection, which stops Ollama) with its next line
    let (tx, rx) = mpsc::sync_channel::<Result<String, String>>(64);
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(res.into_body().into_reader());
        let mut line = Vec::new();
        loop {
            line.clear();
            let sent = match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => tx.send(Ok(String::from_utf8_lossy(&line).into_owned())),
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
            Ok(Ok(line)) => out("llmChunk", json!({ "data": line })),
            Ok(Err(e)) => break Some(format!("Ollama's answer broke off: {e}")),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break None,
        }
    };
    out("llmEnd", json!({ "error": error }));
}

/// `4.7 GB`
pub fn size_text(bytes: u64) -> String {
    let gb = bytes as f64 / 1e9;
    if gb >= 1.0 { format!("{gb:.1} GB") } else { format!("{:.0} MB", bytes as f64 / 1e6) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Mutex;

    #[test]
    fn addresses() {
        assert_eq!(base(""), DEFAULT_URL);
        assert_eq!(base("gpu-box:11434/"), "http://gpu-box:11434");
        assert_eq!(base("http://127.0.0.1:11434/v1/"), "http://127.0.0.1:11434");
    }

    #[test]
    fn what_ollama_says_about_a_model() {
        let show = json!({ "capabilities": ["completion", "vision", "thinking"], "model_info": { "general.architecture": "gemma3", "gemma3.context_length": 131072 } });
        let m = describe("gemma3:12b", 8_100_000_000, &show).unwrap();
        assert!(m.vision && m.reasoning && !m.tools);
        assert_eq!(m.context_window, Some(131072));
        assert!(describe("nomic-embed-text", 1, &json!({ "capabilities": ["embedding"] })).is_none());
        // an older Ollama says nothing
        let old = describe("llama3", 1, &Value::Null).unwrap();
        assert!(old.tools && !old.vision && old.context_window.is_none());
        let sent = serde_json::to_value(&m).unwrap();
        assert_eq!(
            sent,
            json!({ "model": "gemma3:12b", "contextWindow": 131072, "vision": true, "tools": false, "reasoning": true, "kind": "chat", "state": "ready" })
        );
    }

    /// A stand-in for Ollama: answers one request with `response` and gives back what it was sent.
    fn fake_ollama(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            // the head, then as much body as content-length says
            loop {
                let n = s.read(&mut buf).unwrap();
                got.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&got).to_string();
                if let Some(at) = text.find("\r\n\r\n") {
                    let len: usize =
                        text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                    if got.len() >= at + 4 + len || n == 0 {
                        break;
                    }
                }
            }
            s.write_all(response.as_bytes()).unwrap();
            String::from_utf8_lossy(&got).to_string()
        });
        (url, handle)
    }

    fn collect(sharing: &Sharing, allowed: bool, path: &str, body: &Value) -> Vec<(String, Value)> {
        let got = Mutex::new(Vec::new());
        relay(sharing, allowed, path, body, &AtomicBool::new(false), &|kind, v| got.lock().unwrap().push((kind.to_string(), v)));
        got.into_inner().unwrap()
    }

    #[test]
    fn a_request_is_passed_to_ollama_and_its_answer_back_line_by_line() {
        let (url, server) = fake_ollama(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"Grüezi\"}}]}\n\ndata: [DONE]\n\n",
        );
        let sharing = Sharing { url, models: vec!["llama3".into()], ..Default::default() };
        let got = collect(&sharing, true, "/chat/completions", &json!({ "model": "llama3", "stream": true, "messages": [] }));
        let request = server.join().unwrap();
        assert!(request.starts_with("POST /v1/chat/completions "), "{request}");
        assert!(request.contains("\"model\":\"llama3\""));
        assert_eq!(got[0], ("llmHead".to_string(), json!({ "status": 200 })));
        let body: String = got.iter().filter(|(k, _)| k == "llmChunk").map(|(_, v)| v["data"].as_str().unwrap()).collect();
        assert_eq!(body, "data: {\"choices\":[{\"delta\":{\"content\":\"Grüezi\"}}]}\n\ndata: [DONE]\n\n");
        assert_eq!(got.last().unwrap(), &("llmEnd".to_string(), json!({ "error": null })));
    }

    #[test]
    fn only_shared_models_are_answered_for() {
        let sharing = Sharing { url: "http://127.0.0.1:9".into(), models: vec!["llama3".into()], ..Default::default() };
        let status = |got: &[(String, Value)]| got[0].1["status"].as_u64().unwrap();
        assert_eq!(status(&collect(&sharing, true, "/chat/completions", &json!({ "model": "secret-model" }))), 404);
        assert_eq!(status(&collect(&sharing, false, "/chat/completions", &json!({ "model": "llama3" }))), 403);
        assert_eq!(status(&collect(&sharing, true, "/embeddings", &json!({ "model": "llama3" }))), 404);
        // Ollama isn't running: the server gets an error it can show
        let got = collect(&sharing, true, "/chat/completions", &json!({ "model": "llama3" }));
        assert_eq!(status(&got), 502);
        assert!(got[1].1["data"].as_str().unwrap().contains("Ollama isn't running"), "{got:?}");
    }
}
