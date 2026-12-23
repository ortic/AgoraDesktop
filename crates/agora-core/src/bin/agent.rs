//! Agora Desktop without a window: signs this computer in to an Agora server and runs the
//! tools the organization granted, e.g. on a build machine. Also sends single prompts
//! (`agora-agent ask`), which is how the whole path is tested from a terminal.

use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agora_core::api::{Client, LoginState, SendMessage};
use agora_core::bridge::{Bridge, BridgeEvent};
use agora_core::config::{self, Config, Paths};
use agora_core::protocol::{Policy, Wanted};
use agora_core::tools::{ApprovalRequest, Approver, Decision, Host, HostEvent};

const USAGE: &str = "agora-agent: Agora Desktop without a window

  agora-agent login <server-url>      sign this computer in (confirm in the browser)
  agora-agent logout                  sign it out
  agora-agent status                  who is signed in and what the organization allows
  agora-agent serve [options]         stay connected and run tools for chats started elsewhere
  agora-agent ask [options] <prompt>  send one prompt and print the answer
  agora-agent undo --workspace <dir>  put back the files the last answer wrote or edited there
  agora-agent models                  the models of the Ollama on this computer, and which are shared
                                      (starts Ollama for the moment if it doesn't run and
                                      ollama_autostart is on)
  agora-agent share [<name> …]        share these Ollama models or local servers (id or model) with
                                      the people of the server (none: share nothing); they answer
                                      while `serve` or the app runs
  agora-agent servers                 the local model servers of config.toml, with state and GPU memory
  agora-agent servers start <id>      start one by hand and keep it running until Ctrl+C
  agora-agent servers test <id>       start one, wait until it answers, say how long it took, stop it
  agora-agent servers pin <id>        never stop it for being idle (unpin: the default again)
  agora-agent update [--check]        install the newest version of Agora Desktop (--check: only tell)

Options:
  --workspace <folder>   the project folder for code tools (default: none)
  --browser              let the answer use the browser
  --connectors           let the answer use every local connector
  --model <name>         model to ask (default: the server's default)
  --bridge               serve: open the SSH bridge (chats run commands on hosts this computer reaches)
  --yes                  approve what would be asked for (default: decline)
  --attach <file>        send an image or a PDF with the prompt (repeatable)
  --project <name>       put the chat in this project on the server (its instructions and files apply)

A prompt that starts with /name uses a slash command of the organization, the project
(.agora/commands/name.md) or your own (commands/name.md in the settings folder).
";

/// Without a window nobody can be asked: `--yes` approves, otherwise calls that need
/// confirmation are declined.
struct Flag(bool);

impl Approver for Flag {
    fn ask(&self, r: &ApprovalRequest, _: &AtomicBool) -> Decision {
        eprintln!("{} {}\n{}", if self.0 { "approved (--yes):" } else { "declined (run with --yes to approve):" }, r.title, indent(&r.detail));
        if self.0 { Decision::Allow } else { Decision::Deny }
    }
}

fn indent(s: &str) -> String {
    s.lines().take(20).map(|l| format!("    {l}")).collect::<Vec<_>>().join("\n")
}

fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()))
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("agora-agent: {e}");
            1
        }
    };
    std::process::exit(code);
}

#[derive(Default)]
struct Options {
    workspace: Option<PathBuf>,
    browser: bool,
    connectors: bool,
    bridge: bool,
    model: Option<String>,
    yes: bool,
    attach: Vec<PathBuf>,
    project: Option<String>,
    rest: Vec<String>,
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--workspace" => o.workspace = Some(PathBuf::from(it.next().ok_or("--workspace needs a folder")?)),
            "--model" => o.model = Some(it.next().ok_or("--model needs a name")?.clone()),
            "--browser" => o.browser = true,
            "--connectors" => o.connectors = true,
            "--bridge" => o.bridge = true,
            "--yes" => o.yes = true,
            "--project" => o.project = Some(it.next().ok_or("--project needs a name")?.clone()),
            "--attach" => o.attach.push(PathBuf::from(it.next().ok_or("--attach needs a file")?)),
            s if s.starts_with("--") => return Err(format!("unknown option {s}")),
            _ => o.rest.push(a.clone()),
        }
    }
    Ok(o)
}

fn run(args: &[String]) -> Result<(), String> {
    let paths = Paths::detect().map_err(|e| e.to_string())?;
    let mut cfg = Config::load(&paths);
    agora_core::tools::wsl::set(cfg.wsl());
    let Some(command) = args.first() else {
        print!("{USAGE}");
        return Ok(());
    };
    match command.as_str() {
        "login" => {
            let server = config::normalize_server(args.get(1).ok_or("give the server's address")?);
            let client = Client::new(&server, None);
            let start = client.login_start(&agora_core::device_name()).map_err(|e| e.to_string())?;
            println!("Open this page and confirm the code {}:\n\n  {}\n", start.user_code, start.verify_url);
            let deadline = std::time::Instant::now() + Duration::from_secs(start.expires_in.max(60));
            loop {
                std::thread::sleep(Duration::from_secs(start.interval.clamp(1, 10)));
                match client.login_poll(&start.poll_token).map_err(|e| e.to_string())? {
                    LoginState::Pending if std::time::Instant::now() < deadline => {}
                    LoginState::Pending | LoginState::Expired => return Err("the code expired before it was confirmed".into()),
                    LoginState::Denied => return Err("the sign-in was refused".into()),
                    LoginState::Approved { token, device_id, user } => {
                        let kept = config::store_token(&paths, &server, &token).map_err(|e| e.to_string())?;
                        cfg.server = server;
                        cfg.device_id = device_id;
                        cfg.user_name = user.name.clone();
                        cfg.user_email = user.email.clone().unwrap_or_default();
                        cfg.save(&paths).map_err(|e| e.to_string())?;
                        println!("Signed in as {} (sign-in kept in: {kept}).", user.name);
                        return Ok(());
                    }
                }
            }
        }
        "logout" => {
            if let Some(client) = client(&paths, &cfg) {
                let _ = client.sign_out(&cfg.device_id);
            }
            config::forget_token(&paths, &cfg.server);
            cfg.device_id.clear();
            cfg.save(&paths).map_err(|e| e.to_string())?;
            println!("Signed out.");
            Ok(())
        }
        "status" => {
            let client = client(&paths, &cfg).ok_or("not signed in: agora-agent login <server-url>")?;
            let me = client.me().map_err(|e| e.to_string())?;
            let policy = client.policy().map_err(|e| e.to_string())?;
            println!("{} at {} ({})", me.user.map(|u| u.name).unwrap_or_default(), cfg.server, me.organization);
            print_policy(&policy);
            Ok(())
        }
        "models" => {
            let sharing = cfg.sharing();
            // an Ollama started here is stopped again when the command ends (`ollama` is dropped)
            let ollama = agora_core::ollama_server::Supervisor::new(paths.log_dir().join("ollama.log"));
            if !start_ollama(&ollama, &sharing)? {
                return Ok(());
            }
            let all = agora_core::ollama::list(&sharing.url)?;
            if all.is_empty() {
                println!("Ollama at {} has no models: ollama pull <model>", sharing.base());
            }
            for m in &all {
                println!("{} {}  ({})", if sharing.models.contains(&m.model) { "shared" } else { "      " }, m.model, agora_core::ollama::size_text(m.size));
            }
            for gone in sharing.models.iter().filter(|n| !all.iter().any(|m| &m.model == *n)) {
                println!("shared {gone}  (not in Ollama any more)");
            }
            Ok(())
        }
        "share" => {
            let names: Vec<String> = args[1..].to_vec();
            for s in cfg.local_servers.iter_mut() {
                s.shared = names.iter().any(|n| n == &s.id || n == &s.model);
            }
            let ollama: Vec<String> = names.iter().filter(|n| !cfg.local_servers.iter().any(|s| &&s.id == n || &&s.model == n)).cloned().collect();
            if !ollama.is_empty() {
                let sharing = cfg.sharing();
                let supervisor = agora_core::ollama_server::Supervisor::new(paths.log_dir().join("ollama.log"));
                if !start_ollama(&supervisor, &sharing)? {
                    return Err("Ollama isn't installed, so it has no models to share".into());
                }
                let all = agora_core::ollama::list(&sharing.url)?;
                if let Some(unknown) = ollama.iter().find(|n| !all.iter().any(|m| &m.model == *n)) {
                    return Err(format!("neither Ollama nor a local server has a model called {unknown}: see agora-agent models and agora-agent servers"));
                }
            }
            cfg.shared_models = ollama;
            cfg.save(&paths).map_err(|e| e.to_string())?;
            match cfg.shared_models.len() + cfg.local_servers.iter().filter(|s| s.shared).count() {
                0 => println!("No models are shared."),
                n => println!("{n} shared while `agora-agent serve` or the app is connected, if your organization allows it (agora-agent status)."),
            }
            Ok(())
        }
        "servers" => servers(&paths, &mut cfg, &args[1..]),
        "update" => {
            agora_core::update::clean_up();
            let check_only = match args.get(1).map(String::as_str) {
                None => false,
                Some("--check") => true,
                Some(other) => return Err(format!("unknown option {other}")),
            };
            let Some(release) = agora_core::update::check().map_err(|e| e.to_string())? else {
                println!("Agora Desktop {} is the newest version.", agora_core::APP_VERSION);
                return Ok(());
            };
            println!("Agora Desktop {} is available (this is {}): {}", release.version, agora_core::APP_VERSION, release.page);
            if check_only {
                return Ok(());
            }
            let mut shown = 0;
            agora_core::update::install(&release, |done, size| {
                let pct = (done * 100).checked_div(size).unwrap_or(0);
                if pct >= shown + 10 {
                    shown = pct;
                    eprint!("\rdownloading… {pct}%");
                }
            })
            .map_err(|e| format!("{e:#}"))?;
            eprintln!();
            println!("Updated to {}. It runs from the next start (a running app or `serve` keeps the old version until then).", release.version);
            Ok(())
        }
        "undo" => {
            let o = options(&args[1..])?;
            let folder = o.workspace.ok_or("undo needs --workspace <folder>")?;
            let client = client(&paths, &cfg).ok_or("not signed in: agora-agent login <server-url>")?;
            let host = Host::new(paths.clone(), Arc::new(Flag(false)), |e| {
                if let HostEvent::Workspace(line) = e {
                    eprintln!("[dev container] {line}");
                }
            });
            let mut policy = client.policy().map_err(|e| e.to_string())?;
            // only the project is needed here
            policy.connectors.clear();
            host.set_policy(policy);
            host.open_workspace(&folder)?;
            let (chat, message) = host.workspace().and_then(|ws| ws.last_changed()).ok_or("no file changes are kept for this project")?;
            for line in host.undo(&chat, &message)? {
                println!("{line}");
            }
            Ok(())
        }
        "serve" | "ask" => {
            let o = options(&args[1..])?;
            let client = client(&paths, &cfg).ok_or("not signed in: agora-agent login <server-url>")?;
            let host = Arc::new(Host::new(paths.clone(), Arc::new(Flag(o.yes)), |e| match e {
                HostEvent::Workspace(line) => eprintln!("[dev container] {line}"),
                HostEvent::Bridge => {}
                HostEvent::Connectors(states) => {
                    for s in states {
                        eprintln!(
                            "[connector] {}: {}{}",
                            s.name,
                            s.status,
                            s.error.map(|e| format!(" ({e})")).unwrap_or_else(|| format!(", {} tools", s.tools))
                        );
                    }
                }
            }));
            host.set_browser(&cfg.browser_path, cfg.browser_headless || std::env::var_os("AGORA_BROWSER_HEADLESS").is_some());
            host.set_sharing(cfg.sharing());
            if let Some(w) = cfg.wsl() {
                eprintln!(
                    "[wsl] dev containers{} run inside WSL{}",
                    if w.connectors { " and connectors" } else { "" },
                    if w.distro.is_empty() { String::new() } else { format!(" ({})", w.distro) }
                );
            }
            // the first policy and the connectors' tools must be at the server before a prompt goes out
            let ready = Arc::new((Mutex::new(None::<Result<Policy, String>>), std::sync::Condvar::new()));
            let seen = ready.clone();
            let bridge = Bridge::start(client.ws_url(), client.token().unwrap_or_default().to_string(), host.clone(), move |e| {
                let set = |v| {
                    *seen.0.lock().unwrap() = Some(v);
                    seen.1.notify_all();
                };
                match e {
                    BridgeEvent::Policy(p) => set(Ok(p)),
                    BridgeEvent::SignedOut(reason) => set(Err(reason)),
                    BridgeEvent::Disconnected(reason) => eprintln!("[connection] lost: {reason}"),
                    BridgeEvent::Connected => eprintln!("[connection] connected"),
                    BridgeEvent::CallStarted(c) => eprintln!("[tool] {} {}", c.tool, short(&c.input.to_string(), 160)),
                    BridgeEvent::CallFinished { status, .. } => eprintln!("[tool] → {status}"),
                    BridgeEvent::Serving { model, started } => eprintln!("[shared model] {model} {}", if started { "is asked" } else { "has answered" }),
                    BridgeEvent::Connecting => {}
                }
            });
            let policy = {
                let guard = ready.0.lock().unwrap();
                let (guard, _) = ready.1.wait_timeout_while(guard, Duration::from_secs(30), |p| p.is_none()).unwrap();
                guard.clone().ok_or("the server didn't answer")??
            };
            host.set_policy(policy.clone());
            if let Some(folder) = &o.workspace {
                let info = host.open_workspace(folder)?;
                eprintln!("[project] {} in {}", info.name, info.image);
            }
            if command == "serve" {
                print_policy(&policy);
                if o.bridge {
                    if host.open_ssh() {
                        bridge.announce_ssh();
                        eprintln!(
                            "[ssh bridge] open until this ends{}",
                            if o.yes { ", without asking" } else { " (commands are declined without --yes, unless your organization lets them run)" }
                        );
                    } else {
                        eprintln!("[ssh bridge] your organization doesn't grant it");
                    }
                }
                if policy.share_models {
                    let shared = host.shared_models();
                    let names = shared.iter().map(|m| m.model.as_str()).collect::<Vec<_>>().join(", ");
                    eprintln!("[shared models] {}", if shared.is_empty() { "none (agora-agent share <model>)" } else { &names });
                    let ollama = host.ollama().status();
                    if ollama.ours {
                        eprintln!("[ollama] started Ollama (stopped again when serve ends; log: {})", host.ollama().log_path().display());
                    } else if let Some(m) = ollama.message.filter(|_| !cfg.shared_models.is_empty()) {
                        eprintln!("[ollama] {m}");
                    }
                }
                if !cfg.local_servers.is_empty() {
                    let (_, budget) = host.servers().budget();
                    eprintln!(
                        "[local servers] {} (start on demand{})",
                        cfg.local_servers
                            .iter()
                            .map(|s| format!("{} ({} GB{})", s.id, s.gpu_gb, if s.shared { ", shared" } else { "" }))
                            .collect::<Vec<_>>()
                            .join(", "),
                        if budget > 0.0 { format!(", {budget} GB at most") } else { String::new() }
                    );
                }
                eprintln!("Connected. Ctrl+C ends.");
                let stop = ctrl_c();
                while !stop.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(200));
                }
                eprintln!("Stopping the local servers…");
                host.shutdown();
                drop(bridge);
                host.servers().stop_everything();
                host.ollama().stop();
                return Ok(());
            }
            // connectors report their tools right after the policy arrives
            std::thread::sleep(Duration::from_millis(if o.connectors { 1500 } else { 200 }));
            let prompt = o.rest.join(" ");
            if prompt.trim().is_empty() {
                return Err("give a prompt".into());
            }
            let models = client.models().map_err(|e| e.to_string())?;
            let model = match &o.model {
                Some(name) => {
                    Some(models.iter().find(|m| &m.name == name || &m.model == name || &m.id == name).ok_or(format!("no model called {name}"))?.id.clone())
                }
                None => None,
            };
            let project = match &o.project {
                Some(name) => {
                    let all = client.projects().map_err(|e| e.to_string())?;
                    let found = all.iter().find(|p| &p.id == name || &p.name == name).or_else(|| all.iter().find(|p| p.name.eq_ignore_ascii_case(name)));
                    Some(found.ok_or(format!("no project called {name}"))?.id.clone())
                }
                None => None,
            };
            let chat = client.create_chat(model.as_deref(), project.as_deref()).map_err(|e| e.to_string())?;
            let wanted = Wanted {
                code: o.workspace.is_some(),
                browser: o.browser,
                connectors: if o.connectors { policy.connectors.iter().map(|c| c.id.clone()).collect() } else { vec![] },
                workspace: host.workspace_info(),
                cloud: false,
            };
            // a slash command stands for its prompt
            let prompt = match agora_core::commands::parse(&prompt) {
                Some((name, args)) => {
                    let all = agora_core::commands::available(&policy, o.workspace.as_deref(), &paths.config_dir.join("commands"));
                    let cmd = all.iter().find(|c| c.name == name).ok_or(format!("there is no command /{name}"))?;
                    let text = cmd.prompt.as_deref().ok_or(format!("/{name} only works in the app's window"))?;
                    agora_core::commands::expand(text, args)
                }
                None => prompt,
            };
            let attachments = o.attach.iter().map(|p| agora_core::api::Attachment::from_file(p)).collect::<Result<Vec<_>, _>>()?;
            let msg = SendMessage {
                content: prompt,
                parent_id: None,
                model_id: model,
                web_search: false,
                knowledge: false,
                mcp: false,
                effort: None,
                desktop: Some(wanted),
                attachments,
                command: None,
            };
            let failed = AtomicBool::new(false);
            // what running tools printed so far, by call (their output is shown as it comes)
            let printed: std::sync::Mutex<std::collections::HashMap<String, String>> = Default::default();
            client
                .send(&chat.id, &msg, |ev| {
                    match ev["type"].as_str().unwrap_or_default() {
                        "text" => {
                            print!("{}", ev["d"].as_str().unwrap_or_default());
                            let _ = std::io::stdout().flush();
                        }
                        "part" if ev["part"]["type"] == "tool" && ev["part"]["status"] == "running" => {
                            let (id, output) = (ev["part"]["id"].as_str().unwrap_or_default(), ev["part"]["output"].as_str().unwrap_or_default());
                            let mut printed = printed.lock().unwrap();
                            let before = printed.entry(id.to_string()).or_default();
                            // the server sends the end of the output so far: print what is new
                            let new = output.strip_prefix(before.as_str()).unwrap_or_else(|| {
                                let known = before.chars().rev().take(200).collect::<String>().chars().rev().collect::<String>();
                                output.rsplit_once(known.as_str()).filter(|_| !known.is_empty()).map_or(output, |(_, rest)| rest)
                            });
                            eprint!("{new}");
                            *before = output.to_string();
                        }
                        "done" => {
                            let m = &ev["message"];
                            if let Some(e) = m["error"].as_str() {
                                eprintln!("\n[error] {e}");
                                failed.store(true, Ordering::SeqCst);
                            }
                            eprintln!("\n[{} · {} in / {} out tokens]", m["status"].as_str().unwrap_or_default(), m["inputTokens"], m["outputTokens"]);
                        }
                        _ => {}
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
            drop(bridge);
            host.shutdown();
            host.ollama().stop();
            if failed.load(Ordering::SeqCst) { Err("the answer failed".into()) } else { Ok(()) }
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
    }
}

/// Makes sure Ollama answers, starting it if autostart is on: `false` (after saying so) when it
/// isn't installed.
fn start_ollama(ollama: &agora_core::ollama_server::Supervisor, sharing: &agora_core::ollama::Sharing) -> Result<bool, String> {
    match ollama.ensure(sharing) {
        Ok(()) => {
            if ollama.status().ours {
                println!("started Ollama (stopped again when this command ends; log: {})", ollama.log_path().display());
            }
            Ok(true)
        }
        Err(e) if agora_core::ollama_server::is_not_installed(&e) => {
            println!("{e}");
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// Set once Ctrl+C was pressed (the local servers are stopped before the agent ends: they run
/// in process groups of their own, which Ctrl+C doesn't reach).
fn ctrl_c() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let set = flag.clone();
    if let Err(e) = ctrlc::set_handler(move || set.store(true, Ordering::SeqCst)) {
        eprintln!("Ctrl+C can't be caught ({e}): end the local servers by hand");
    }
    flag
}

/// `agora-agent servers …`
fn servers(paths: &Paths, cfg: &mut Config, args: &[String]) -> Result<(), String> {
    use agora_core::local_servers::{self, Manager};
    local_servers::check_all(&cfg.local_servers)?;
    let find = |cfg: &Config, id: Option<&String>| -> Result<usize, String> {
        let id = id.ok_or("which one? give its id (agora-agent servers lists them)")?;
        cfg.local_servers.iter().position(|s| &s.id == id || &s.model == id).ok_or(format!("no local server called {id} in {}", paths.config_file().display()))
    };
    match args.first().map(String::as_str) {
        None => {
            if cfg.local_servers.is_empty() {
                println!("No local servers: add [[local_servers]] entries to {}", paths.config_file().display());
                return Ok(());
            }
            let mut running = 0.0;
            for s in &cfg.local_servers {
                // another process (the app, `serve`) may run it: only its health tells
                let up = local_servers::healthy(s);
                if up {
                    running += s.gpu_gb;
                }
                println!(
                    "{:<10} {:<16} {:<7} {:<24} {:>5} GB  {}{}",
                    if up { "running" } else { "stopped" },
                    s.id,
                    s.kind.as_str(),
                    s.model,
                    s.gpu_gb,
                    if s.shared { "shared" } else { "not shared" },
                    match (s.pinned, s.idle_stop_minutes) {
                        (true, _) | (_, 0) => ", never idle-stopped".to_string(),
                        (_, m) => format!(", stops after {m} idle minutes"),
                    }
                );
            }
            if cfg.gpu_budget_gb > 0.0 {
                println!("GPU memory: {running} of {} GB", cfg.gpu_budget_gb);
            }
            Ok(())
        }
        Some(verb @ ("start" | "test")) => {
            let i = find(cfg, args.get(1))?;
            let s = cfg.local_servers[i].clone();
            if local_servers::healthy(&s) {
                return Err(format!("{} runs already ({} answers)", s.id, s.health));
            }
            let manager = Manager::new();
            manager.configure(cfg.gpu_budget_gb, &cfg.local_servers);
            let since = std::time::Instant::now();
            manager.start(&s.id)?;
            eprintln!("starting {} (at most {} seconds)…", s.id, s.start_timeout_seconds);
            let took = manager.wait_ready(&s.id, since).map_err(|e| format!("{} didn't start: {e}", s.id))?;
            println!("{} answers after {:.1} seconds, at {}", s.id, took.as_secs_f64(), s.base_url);
            if verb == "test" {
                manager.stop(&s.id);
                println!("stopped again");
                return Ok(());
            }
            println!("Ctrl+C stops it.");
            let stop = ctrl_c();
            while !stop.load(Ordering::SeqCst) && manager.list().iter().any(|x| x.id == s.id && x.state == local_servers::State::Ready) {
                std::thread::sleep(Duration::from_millis(200));
            }
            if let Some(e) = manager.list().into_iter().find(|x| x.id == s.id).and_then(|x| x.error) {
                eprintln!("{e}");
            }
            manager.stop(&s.id);
            Ok(())
        }
        Some(verb @ ("pin" | "unpin")) => {
            let i = find(cfg, args.get(1))?;
            cfg.local_servers[i].pinned = verb == "pin";
            cfg.save(paths).map_err(|e| e.to_string())?;
            println!(
                "{} {} (from the next start of the app or `serve`)",
                cfg.local_servers[i].id,
                if verb == "pin" { "is never stopped for being idle" } else { "stops when idle again" }
            );
            Ok(())
        }
        Some("stop") => Err("a server belongs to the program that started it: end `servers start` with Ctrl+C, or stop it in the app's settings; `serve` stops its servers when idle and when it ends".into()),
        Some(other) => Err(format!("unknown: servers {other} (see agora-agent)")),
    }
}

fn client(paths: &Paths, cfg: &Config) -> Option<Client> {
    if !cfg.signed_in() {
        return None;
    }
    Some(Client::new(&cfg.server, Some(config::load_token(paths, &cfg.server)?)))
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() > n { s.chars().take(n).collect::<String>() + "…" } else { s.to_string() }
}

fn print_policy(p: &Policy) {
    if !p.desktop {
        println!("Agora Desktop isn't enabled for this account.");
        return;
    }
    match &p.code {
        Some(c) => println!(
            "code: yes (default image {}, {}, network {})",
            c.default_image,
            if c.approval == "auto" { "runs without asking" } else { "asks before changes" },
            if c.network { "on" } else { "off" }
        ),
        None => println!("code: no"),
    }
    match &p.browser {
        Some(b) => println!(
            "browser: yes ({})",
            if b.allowed_domains.is_empty() { "any site not blocked".to_string() } else { format!("only {}", b.allowed_domains.join(", ")) }
        ),
        None => println!("browser: no"),
    }
    match &p.bridge {
        Some(b) => println!(
            "ssh bridge: yes ({}, {})",
            if b.hosts.is_empty() { "any host".to_string() } else { format!("only {}", b.hosts.join(", ")) },
            if b.approval == "auto" { "runs without asking" } else { "asks before commands" }
        ),
        None => println!("ssh bridge: no"),
    }
    println!("sharing Ollama models: {}", if p.share_models { "yes" } else { "no" });
    if p.connectors.is_empty() {
        println!("local connectors: none");
    }
    for c in &p.connectors {
        println!("local connector: {} ({})", c.name, c.kind);
    }
}
