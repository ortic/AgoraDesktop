//! Local connectors: Model Context Protocol servers on this computer. `mcp_stdio` servers are
//! programs the app starts and talks to over stdin/stdout (one JSON-RPC message per line);
//! `mcp_http` servers are reached at a URL (streamable HTTP: a POST per message, answered with
//! JSON or a short event stream). The app only starts what the organization's policy lists.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::ToolOutput;
use crate::protocol::{Connector, ToolInfo};

const PROTOCOL_VERSION: &str = "2025-06-18";
const START_TIMEOUT: Duration = Duration::from_secs(30);

type Waiting = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

enum Transport {
    Stdio { child: Mutex<Child>, stdin: Mutex<ChildStdin>, waiting: Waiting, stderr: Arc<Mutex<String>> },
    Http { url: String, headers: Vec<(String, String)>, session: Mutex<Option<String>>, agent: ureq::Agent },
}

/// A running (or reachable) MCP server.
pub struct Server {
    pub name: String,
    transport: Transport,
    next_id: AtomicU64,
    pub tools: Vec<ToolInfo>,
}

impl Server {
    /// Starts the connector's server and asks for its tools.
    pub fn start(c: &Connector) -> Result<Server, String> {
        let transport = match c.kind.as_str() {
            "mcp_stdio" => Self::spawn(c)?,
            "mcp_http" => {
                let url = c.config["url"].as_str().unwrap_or_default().to_string();
                if url.is_empty() {
                    return Err("the connector has no URL".into());
                }
                let headers = c.config["headers"]
                    .as_object()
                    .map(|o| o.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string()))).collect())
                    .unwrap_or_default();
                let agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(600)))
                    .timeout_connect(Some(Duration::from_secs(10)))
                    .http_status_as_error(false)
                    .build()
                    .into();
                Transport::Http { url, headers, session: Mutex::new(None), agent }
            }
            other => return Err(format!("this version of the app doesn't know connectors of kind {other}")),
        };
        let mut server = Server { name: c.name.clone(), transport, next_id: AtomicU64::new(1), tools: vec![] };
        let no_cancel = AtomicBool::new(false);
        let init = server.request(
            "initialize",
            json!({ "protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "clientInfo": { "name": "Agora Desktop", "version": crate::APP_VERSION } }),
            START_TIMEOUT,
            &no_cancel,
        )?;
        if init["serverInfo"].is_null() && init["capabilities"].is_null() {
            return Err("the program didn't answer as an MCP server".into());
        }
        server.notify("notifications/initialized", json!({}))?;
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page = server.request("tools/list", params, START_TIMEOUT, &no_cancel)?;
            for t in page["tools"].as_array().into_iter().flatten() {
                if let Some(name) = t["name"].as_str().filter(|n| !n.is_empty()) {
                    server.tools.push(ToolInfo {
                        name: name.into(),
                        description: t["description"].as_str().unwrap_or_default().into(),
                        input_schema: t["inputSchema"].clone(),
                    });
                }
            }
            cursor = page["nextCursor"].as_str().filter(|c| !c.is_empty()).map(String::from);
            if cursor.is_none() || server.tools.len() > 500 {
                break;
            }
        }
        Ok(server)
    }

    fn spawn(c: &Connector) -> Result<Transport, String> {
        let command = c.config["command"].as_str().unwrap_or_default().trim().to_string();
        if command.is_empty() {
            return Err("the connector has no command".into());
        }
        let wsl = super::wsl::get().filter(|w| w.connectors);
        // inside WSL, `~` is the home folder there: the shell that starts the connector fills it in
        let args: Vec<String> = c.config["args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(|a| if wsl.is_some() { a.to_string() } else { expand_home(a) }))
            .collect();
        // npx, uvx and friends are .cmd files on Windows: they start through the shell
        let mut cmd = if let Some(w) = &wsl {
            // a login shell, so that what the person installed (npx, uvx) is on the PATH; `env`
            // sets what the connector is given, since Windows' environment doesn't cross over
            let mut k = super::wsl::command(w, "sh");
            k.args(["-lc", WSL_START, "sh", "env"]);
            for (name, v) in c.config["env"].as_object().into_iter().flatten() {
                if let Some(v) = v.as_str() {
                    k.arg(format!("{name}={v}"));
                }
            }
            k.arg(&command);
            k
        } else if cfg!(windows) {
            let mut k = Command::new("cmd");
            k.arg("/C").arg(&command);
            k
        } else {
            Command::new(expand_home(&command))
        };
        cmd.args(&args);
        for (k, v) in c.config["env"].as_object().into_iter().flatten() {
            if let Some(v) = v.as_str() {
                cmd.env(k, v);
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!("`{}` isn't installed on this computer (or not on the PATH)", if wsl.is_some() { "wsl.exe" } else { command.as_str() })
            } else {
                format!("`{command}` can't be started: {e}")
            }
        })?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let waiting: Waiting = Arc::new(Mutex::new(HashMap::new()));
        let stderr = Arc::new(Mutex::new(String::new()));
        {
            let waiting = waiting.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines() {
                    let Ok(line) = line else { break };
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                    // answers to our requests; the server's own requests and notifications are ignored
                    if let Some(id) = msg["id"].as_u64().filter(|_| msg["method"].is_null())
                        && let Some(tx) = waiting.lock().expect("mcp waiting").remove(&id)
                    {
                        let _ = tx.send(msg);
                    }
                }
                // the server ended: whoever waits gets an error instead of a timeout
                waiting.lock().expect("mcp waiting").clear();
            });
        }
        if let Some(mut pipe) = child.stderr.take() {
            let stderr = stderr.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                while let Ok(n) = pipe.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut s = stderr.lock().expect("mcp stderr");
                    s.push_str(&String::from_utf8_lossy(&buf[..n]));
                    if s.len() > 4000 {
                        let cut = s.len() - 4000;
                        let cut = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                        s.drain(..cut);
                    }
                }
            });
        }
        Ok(Transport::Stdio { child: Mutex::new(child), stdin: Mutex::new(stdin), waiting, stderr })
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &self.transport {
            Transport::Stdio { stdin, .. } => write_line(stdin, &msg),
            Transport::Http { .. } => self.http(&msg).map(|_| ()),
        }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration, cancel: &AtomicBool) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let answer = match &self.transport {
            Transport::Stdio { stdin, waiting, stderr, .. } => {
                let (tx, rx) = mpsc::channel();
                waiting.lock().expect("mcp waiting").insert(id, tx);
                write_line(stdin, &msg)?;
                let started = Instant::now();
                loop {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(v) => break v,
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            let said = stderr.lock().expect("mcp stderr").trim().lines().last().unwrap_or_default().to_string();
                            return Err(if said.is_empty() { format!("{} ended", self.name) } else { format!("{} ended: {said}", self.name) });
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            let cancelled = cancel.load(Ordering::SeqCst);
                            if cancelled || started.elapsed() > timeout {
                                waiting.lock().expect("mcp waiting").remove(&id);
                                let _ = write_line(stdin, &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": id } }));
                                return Err(if cancelled { "stopped".into() } else { format!("{} didn't answer in time", self.name) });
                            }
                        }
                    }
                }
            }
            Transport::Http { .. } => self.http(&msg)?.ok_or_else(|| format!("{} sent no answer", self.name))?,
        };
        if let Some(e) = answer.get("error").filter(|e| !e.is_null()) {
            return Err(e["message"].as_str().unwrap_or("the server reported an error").to_string());
        }
        Ok(answer["result"].clone())
    }

    /// One message over HTTP; the answer is JSON or the first matching message of an event
    /// stream.
    fn http(&self, msg: &Value) -> Result<Option<Value>, String> {
        let Transport::Http { url, headers, session, agent } = &self.transport else { return Ok(None) };
        let mut req = agent
            .post(url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", PROTOCOL_VERSION);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(s) = session.lock().expect("mcp session").as_deref() {
            req = req.header("mcp-session-id", s);
        }
        let mut res = req.send(msg.to_string()).map_err(|e| format!("{} can't be reached at {url}: {e}", self.name))?;
        if let Some(s) = res.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *session.lock().expect("mcp session") = Some(s.to_string());
        }
        let status = res.status().as_u16();
        if status == 202 || status == 204 {
            return Ok(None);
        }
        let stream = res.headers().get("content-type").and_then(|v| v.to_str().ok()).is_some_and(|t| t.starts_with("text/event-stream"));
        if status >= 400 {
            return Err(format!("{} answered HTTP {status}", self.name));
        }
        if !stream {
            let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;
            return Ok(serde_json::from_str(&text).ok());
        }
        let mut data = String::new();
        for line in BufReader::new(res.into_body().into_reader()).lines() {
            let Ok(line) = line else { break };
            if let Some(d) = line.strip_prefix("data:") {
                data.push_str(d.trim_start());
            } else if line.is_empty() && !data.is_empty() {
                if let Ok(v) = serde_json::from_str::<Value>(&data)
                    && v["id"] == msg["id"]
                    && v["method"].is_null()
                {
                    return Ok(Some(v));
                }
                data.clear();
            }
        }
        Ok(None)
    }

    /// Calls one of the server's tools.
    pub fn call(&self, tool: &str, input: &Value, timeout: Duration, cancel: &AtomicBool) -> ToolOutput {
        let args = if input.is_object() { input.clone() } else { json!({}) };
        match self.request("tools/call", json!({ "name": tool, "arguments": args }), timeout, cancel) {
            Ok(result) => {
                let mut text = String::new();
                for item in result["content"].as_array().into_iter().flatten() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    match item["type"].as_str().unwrap_or_default() {
                        "text" => text.push_str(item["text"].as_str().unwrap_or_default()),
                        "resource" => text.push_str(item["resource"]["text"].as_str().unwrap_or("[a resource without text]")),
                        "resource_link" => {
                            text.push_str(&format!("[{}]({})", item["name"].as_str().unwrap_or("resource"), item["uri"].as_str().unwrap_or_default()))
                        }
                        other => text.push_str(&format!("[{other} content, which this app doesn't pass on]")),
                    }
                }
                if text.is_empty() && !result["structuredContent"].is_null() {
                    text = result["structuredContent"].to_string();
                }
                if text.is_empty() {
                    text = "(no output)".into();
                }
                if result["isError"].as_bool().unwrap_or(false) { ToolOutput::error(text) } else { ToolOutput::ok(text) }
            }
            Err(e) => ToolOutput::error(format!("{}: {e}", self.name)),
        }
    }

    pub fn alive(&self) -> bool {
        match &self.transport {
            Transport::Stdio { child, .. } => matches!(child.lock().expect("mcp child").try_wait(), Ok(None)),
            Transport::Http { .. } => true,
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Transport::Stdio { child, .. } = &self.transport {
            let mut child = child.lock().expect("mcp child");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn write_line(stdin: &Mutex<ChildStdin>, msg: &Value) -> Result<(), String> {
    let mut stdin = stdin.lock().expect("mcp stdin");
    stdin.write_all(format!("{msg}\n").as_bytes()).and_then(|_| stdin.flush()).map_err(|e| format!("the server doesn't take input any more: {e}"))
}

/// `~/x` → the home folder's `x`.
/// Starts what it is given as arguments, with a leading `~/` of each replaced by the home folder.
const WSL_START: &str = r#"for a; do case $a in "~/"*) a="$HOME/${a#"~/"}";; esac; set -- "$@" "$a"; shift; done; exec "$@""#;

fn expand_home(s: &str) -> String {
    match s.strip_prefix("~/") {
        Some(rest) => match std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            Some(home) => std::path::Path::new(&home).join(rest).display().to_string(),
            None => s.to_string(),
        },
        None => s.to_string(),
    }
}
