//! Browser automation: a Chrome, Edge or Chromium window with a profile of its own, driven
//! over the DevTools protocol. A model gets pages as text with numbered elements and acts on
//! the numbers; it never sees the person's everyday browser, its cookies or its passwords.
//! After every step the page's address is checked against the organization's allowed and
//! blocked sites.

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use super::ToolOutput;
use crate::protocol::BrowserPolicy;

const MAX_TEXT_CHARS: usize = 15_000;
const MAX_ELEMENTS: usize = 300;

pub struct Browser {
    child: Option<Child>,
    ws: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

/// How the browser is started.
#[derive(Debug, Clone, Default)]
pub struct Launch {
    /// The browser's program (empty: the first of Chrome, Edge, Chromium found).
    pub program: String,
    pub profile: PathBuf,
    pub headless: bool,
}

/// The browser to drive: `AGORA_BROWSER`, the setting, or the first one installed.
pub fn find_browser(setting: &str) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGORA_BROWSER").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if !setting.trim().is_empty() {
        return Some(PathBuf::from(setting.trim()));
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        for app in ["Google Chrome", "Microsoft Edge", "Chromium", "Brave Browser"] {
            candidates.push(PathBuf::from(format!("/Applications/{app}.app/Contents/MacOS/{app}")));
        }
    } else if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LocalAppData"] {
            if let Some(base) = std::env::var_os(var) {
                let base = PathBuf::from(base);
                candidates.push(base.join("Google/Chrome/Application/chrome.exe"));
                candidates.push(base.join("Microsoft/Edge/Application/msedge.exe"));
                candidates.push(base.join("Chromium/Application/chrome.exe"));
            }
        }
    } else {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for name in ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "microsoft-edge", "microsoft-edge-stable", "brave-browser"] {
            candidates.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
        }
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn http_json(url: &str, put: bool) -> Result<Value, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).http_status_as_error(false).build().into();
    let mut res = if put { agent.put(url).send_empty() } else { agent.get(url).call() }.map_err(|e| e.to_string())?;
    let text = res.body_mut().read_to_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

impl Browser {
    /// Connects to the app's browser: one already running with the profile, a DevTools
    /// endpoint given in `AGORA_CDP` (`http://127.0.0.1:9222`), or a newly started one.
    pub fn start(launch: &Launch) -> Result<Browser, String> {
        if let Ok(endpoint) = std::env::var("AGORA_CDP")
            && !endpoint.is_empty()
        {
            return Self::attach(endpoint.trim_end_matches('/'), None);
        }
        let port_file = launch.profile.join("DevToolsActivePort");
        if let Some(port) = read_port(&port_file)
            && let Ok(b) = Self::attach(&format!("http://127.0.0.1:{port}"), None)
        {
            return Ok(b);
        }
        let program = find_browser(&launch.program)
            .ok_or("No Chrome, Edge or Chromium was found on this computer. Install one, or set the browser's path in the app's settings.")?;
        std::fs::create_dir_all(&launch.profile).map_err(|e| format!("{}: {e}", launch.profile.display()))?;
        let _ = std::fs::remove_file(&port_file);
        let mut cmd = Command::new(&program);
        cmd.arg("--remote-debugging-port=0").arg(format!("--user-data-dir={}", launch.profile.display())).args([
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-features=Translate",
            "--window-size=1280,900",
        ]);
        if launch.headless {
            cmd.arg("--headless=new");
        }
        if std::env::var_os("AGORA_BROWSER_NO_SANDBOX").is_some() {
            cmd.arg("--no-sandbox");
        }
        cmd.arg("about:blank");
        let child =
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("{} can't be started: {e}", program.display()))?;
        let started = Instant::now();
        let port = loop {
            if let Some(p) = read_port(&port_file) {
                break p;
            }
            if started.elapsed() > Duration::from_secs(30) {
                let mut child = child;
                let _ = child.kill();
                return Err("the browser didn't start in time".into());
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        Self::attach(&format!("http://127.0.0.1:{port}"), Some(child))
    }

    fn attach(endpoint: &str, child: Option<Child>) -> Result<Browser, String> {
        let started = Instant::now();
        let page = loop {
            let list = http_json(&format!("{endpoint}/json/list"), false);
            let page = list
                .as_ref()
                .ok()
                .and_then(|l| l.as_array().and_then(|a| a.iter().find(|t| t["type"] == "page" && t["webSocketDebuggerUrl"].is_string()).cloned()));
            match page {
                Some(p) => break p,
                None if list.is_ok() => break http_json(&format!("{endpoint}/json/new?about:blank"), true)?,
                None if started.elapsed() > Duration::from_secs(10) => {
                    return Err(format!("the browser's DevTools endpoint doesn't answer: {}", list.unwrap_err()));
                }
                None => std::thread::sleep(Duration::from_millis(200)),
            }
        };
        let ws_url = page["webSocketDebuggerUrl"].as_str().ok_or("the browser gave no page to drive")?.to_string();
        // the endpoint's host, not the one the browser names (it says localhost inside a container)
        let ws_url = match (url::Url::parse(endpoint), url::Url::parse(&ws_url)) {
            (Ok(e), Ok(mut w)) => {
                let _ = w.set_host(e.host_str());
                let _ = w.set_port(e.port());
                w.to_string()
            }
            _ => ws_url,
        };
        let (ws, _) = tungstenite::connect(ws_url.as_str()).map_err(|e| format!("can't connect to the browser: {e}"))?;
        if let MaybeTlsStream::Plain(s) = ws.get_ref() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
        }
        let mut b = Browser { child, ws, next_id: 1 };
        b.cmd("Page.enable", json!({}))?;
        b.cmd("Runtime.enable", json!({}))?;
        Ok(b)
    }

    fn cmd(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.ws
            .send(Message::Text(json!({ "id": id, "method": method, "params": params }).to_string().into()))
            .map_err(|e| format!("the browser window is gone ({e})"))?;
        loop {
            let msg = self.ws.read().map_err(|e| format!("the browser window is gone ({e})"))?;
            let Message::Text(text) = msg else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
            if v["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
                return Err(e["message"].as_str().unwrap_or("the browser refused").to_string());
            }
            return Ok(v["result"].clone());
        }
    }

    /// Evaluates an expression in the page and returns its value.
    fn eval(&mut self, expression: &str) -> Result<Value, String> {
        let r = self.cmd("Runtime.evaluate", json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }))?;
        if let Some(e) = r.get("exceptionDetails").filter(|e| !e.is_null()) {
            return Err(e["exception"]["description"]
                .as_str()
                .or(e["text"].as_str())
                .unwrap_or("the page raised an error")
                .lines()
                .next()
                .unwrap_or_default()
                .to_string());
        }
        Ok(r["result"]["value"].clone())
    }

    /// Waits until the page has loaded and stays quiet for a moment.
    fn settle(&mut self) {
        std::thread::sleep(Duration::from_millis(250));
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(15) {
            match self.eval("document.readyState") {
                Ok(v) if v == "complete" => break,
                _ => std::thread::sleep(Duration::from_millis(200)),
            }
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    fn location(&mut self) -> String {
        self.eval("location.href").ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
    }

    /// Leaves a page the policy doesn't allow.
    fn enforce(&mut self, policy: &BrowserPolicy) -> Result<(), String> {
        let at = self.location();
        if at.is_empty() || at.starts_with("about:") || at.starts_with("chrome-error:") {
            return Ok(());
        }
        if let Err(e) = policy.url_allowed(&at) {
            let _ = self.cmd("Page.navigate", json!({ "url": "about:blank" }));
            return Err(format!("The page led to {at}, which isn't allowed: {e}. The browser left it."));
        }
        Ok(())
    }

    fn snapshot(&mut self) -> Result<String, String> {
        let v = self.eval(&snapshot_js())?;
        let v: Value = serde_json::from_str(v.as_str().unwrap_or("{}")).unwrap_or_default();
        let mut out = format!("Page: {}\nURL: {}\n\n", v["title"].as_str().unwrap_or_default(), v["url"].as_str().unwrap_or_default());
        let text = v["text"].as_str().unwrap_or_default().trim();
        out.push_str(if text.is_empty() { "(the page shows no text)" } else { text });
        if v["more"].as_bool().unwrap_or(false) {
            out.push_str("\n[The page has more text than shown.]");
        }
        let items = v["items"].as_array().cloned().unwrap_or_default();
        if !items.is_empty() {
            out.push_str("\n\nElements:\n");
            for it in &items {
                let mut line = format!("[{}] {} \"{}\"", it["ref"], it["kind"].as_str().unwrap_or("element"), it["label"].as_str().unwrap_or_default());
                if let Some(h) = it["href"].as_str().filter(|h| !h.is_empty()) {
                    line.push_str(&format!(" → {h}"));
                }
                if let Some(val) = it["value"].as_str() {
                    line.push_str(&format!(" value=\"{val}\""));
                }
                if it["checked"].as_bool() == Some(true) {
                    line.push_str(" (checked)");
                }
                out.push_str(&line);
                out.push('\n');
            }
            if v["moreItems"].as_bool().unwrap_or(false) {
                out.push_str("[More elements than shown.]\n");
            }
        }
        Ok(out)
    }

    pub fn run_tool(&mut self, tool: &str, input: &Value, policy: &BrowserPolicy) -> ToolOutput {
        let result = (|| -> Result<String, String> {
            match tool {
                "browser_navigate" => {
                    let url = input["url"].as_str().unwrap_or_default().trim();
                    policy.url_allowed(url).map_err(|e| format!("Not allowed: {e}."))?;
                    let r = self.cmd("Page.navigate", json!({ "url": url }))?;
                    if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                        return Err(format!("The page couldn't be opened: {e}"));
                    }
                    self.settle();
                }
                "browser_snapshot" => {}
                "browser_click" => {
                    let n = input["ref"].as_u64().ok_or("Give the element's reference number.")?;
                    let v = self.eval(&CLICK_JS.replace("$REF", &n.to_string()))?;
                    let v: Value = serde_json::from_str(v.as_str().unwrap_or("{}")).unwrap_or_default();
                    if let Some(e) = v["error"].as_str() {
                        return Err(e.to_string());
                    }
                    let (x, y) = (v["x"].as_f64().unwrap_or(0.0), v["y"].as_f64().unwrap_or(0.0));
                    self.cmd("Input.dispatchMouseEvent", json!({ "type": "mouseMoved", "x": x, "y": y }))?;
                    self.cmd("Input.dispatchMouseEvent", json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }))?;
                    self.cmd("Input.dispatchMouseEvent", json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }))?;
                    self.settle();
                }
                "browser_type" => {
                    let n = input["ref"].as_u64().ok_or("Give the field's reference number.")?;
                    let text = input["text"].as_str().unwrap_or_default();
                    let v = self.eval(&FOCUS_JS.replace("$REF", &n.to_string()))?;
                    if let Some(e) = v.as_str().filter(|e| !e.is_empty()) {
                        return Err(e.to_string());
                    }
                    self.cmd("Input.insertText", json!({ "text": text }))?;
                    if input["submit"].as_bool().unwrap_or(false) {
                        let key = json!({ "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13 });
                        let mut down = key.clone();
                        down["type"] = json!("keyDown");
                        down["text"] = json!("\r");
                        self.cmd("Input.dispatchKeyEvent", down)?;
                        let mut up = key;
                        up["type"] = json!("keyUp");
                        self.cmd("Input.dispatchKeyEvent", up)?;
                        self.settle();
                    } else {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                "browser_back" => {
                    self.eval("history.back()")?;
                    self.settle();
                }
                other => return Err(format!("Unknown tool {other}.")),
            }
            self.enforce(policy)?;
            self.snapshot()
        })();
        match result {
            Ok(page) => ToolOutput::ok(page),
            Err(e) => ToolOutput::error(e),
        }
    }

    /// Whether the window is still there.
    pub fn alive(&mut self) -> bool {
        self.eval("1").is_ok()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = self.ws.send(Message::Text(json!({ "id": 0, "method": "Browser.close" }).to_string().into()));
            std::thread::sleep(Duration::from_millis(200));
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn read_port(file: &Path) -> Option<u16> {
    std::fs::read_to_string(file).ok()?.lines().next()?.trim().parse().ok()
}

/// The page as text plus its links, buttons and fields, each marked with a number
/// (`data-agora-ref`) the other tools take.
const SNAPSHOT_JS: &str = r#"(() => {
  const vis = (el) => {
    const r = el.getBoundingClientRect();
    if (r.width < 1 || r.height < 1) return false;
    const s = getComputedStyle(el);
    return s.visibility !== 'hidden' && s.display !== 'none';
  };
  const short = (s, n) => (s || '').toString().trim().replace(/\s+/g, ' ').slice(0, n);
  document.querySelectorAll('[data-agora-ref]').forEach((e) => e.removeAttribute('data-agora-ref'));
  const sel = 'a[href],button,input:not([type=hidden]),textarea,select,summary,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=option],[contenteditable=true],[contenteditable=""]';
  const items = [];
  let n = 0, moreItems = false;
  for (const el of document.querySelectorAll(sel)) {
    if (el.disabled || !vis(el)) continue;
    if (n >= MAX_ELEMENTS) { moreItems = true; break; }
    n += 1;
    el.setAttribute('data-agora-ref', String(n));
    const tag = el.tagName.toLowerCase();
    const role = el.getAttribute('role');
    const type = (el.getAttribute('type') || 'text').toLowerCase();
    let kind = tag === 'a' ? 'link' : tag === 'button' ? 'button' : tag === 'input' ? (['submit', 'button', 'reset', 'image'].includes(type) ? 'button' : type + ' field') : tag === 'textarea' ? 'text area' : tag === 'select' ? 'select' : role || (el.isContentEditable ? 'text area' : tag);
    const labelled = el.labels && el.labels[0] ? el.labels[0].innerText : '';
    const label = short(el.getAttribute('aria-label') || labelled || (tag === 'input' || tag === 'textarea' || tag === 'select' ? el.placeholder || el.name || el.id : el.innerText) || el.title || el.value || el.getAttribute('alt') || (el.querySelector('img[alt]') || {}).alt, 100);
    const item = { ref: n, kind, label };
    if (tag === 'a') item.href = el.href.length > 200 ? el.href.slice(0, 200) + '…' : el.href;
    if ((tag === 'input' && !['password', 'submit', 'button', 'reset', 'image', 'checkbox', 'radio', 'file'].includes(type)) || tag === 'textarea') item.value = short(el.value, 200);
    if (tag === 'select') item.value = short((el.selectedOptions[0] || {}).text, 100);
    if (type === 'checkbox' || type === 'radio') item.checked = !!el.checked;
    items.push(item);
  }
  const text = (document.body ? document.body.innerText : '').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n');
  return JSON.stringify({ url: location.href, title: document.title, text: text.slice(0, MAX_TEXT), more: text.length > MAX_TEXT, items, moreItems });
})()"#;

/// Scrolls the element into view and answers where to click.
const CLICK_JS: &str = r#"(() => {
  const el = document.querySelector('[data-agora-ref="$REF"]');
  if (!el) return JSON.stringify({ error: 'No element has that number any more: the page changed. Take a new snapshot.' });
  if (el.tagName === 'A' && el.target === '_blank') el.target = '_self';
  if (el.form && el.form.target === '_blank') el.form.target = '_self';
  el.scrollIntoView({ block: 'center', inline: 'center' });
  const r = el.getBoundingClientRect();
  return JSON.stringify({ x: r.left + r.width / 2, y: r.top + r.height / 2 });
})()"#;

/// Focuses a field and selects what it holds, so typing replaces it. Password fields are the
/// person's to fill in.
const FOCUS_JS: &str = r#"(() => {
  const el = document.querySelector('[data-agora-ref="$REF"]');
  if (!el) return 'No element has that number any more: the page changed. Take a new snapshot.';
  if (el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password') return 'This is a password field. Ask the user to type the password in the browser window themselves.';
  el.scrollIntoView({ block: 'center', inline: 'center' });
  el.focus();
  if (typeof el.select === 'function') el.select();
  else if (el.isContentEditable) { const s = getSelection(); s.removeAllRanges(); const r = document.createRange(); r.selectNodeContents(el); s.addRange(r); }
  else return 'This element takes no text.';
  return '';
})()"#;

/// The snapshot script with its limits filled in.
fn snapshot_js() -> String {
    SNAPSHOT_JS.replace("MAX_ELEMENTS", &MAX_ELEMENTS.to_string()).replace("MAX_TEXT", &MAX_TEXT_CHARS.to_string())
}
