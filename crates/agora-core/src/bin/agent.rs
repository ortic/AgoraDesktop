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
  agora-agent share [<model> …]       share these Ollama models with the people of the server
                                      (no model: share none); they answer while `serve` or the app runs
  agora-agent update [--check]        install the newest version of Agora Desktop (--check: only tell)

Options:
  --workspace <folder>   the project folder for code tools (default: none)
  --browser              let the answer use the browser
  --connectors           let the answer use every local connector
  --model <name>         model to ask (default: the server's default)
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
            if !names.is_empty() {
                let all = agora_core::ollama::list(&cfg.ollama_url)?;
                if let Some(unknown) = names.iter().find(|n| !all.iter().any(|m| &m.model == *n)) {
                    return Err(format!("Ollama has no model called {unknown}: see agora-agent models"));
                }
            }
            cfg.shared_models = names;
            cfg.save(&paths).map_err(|e| e.to_string())?;
            match cfg.shared_models.len() {
                0 => println!("No models are shared."),
                n => println!("{n} shared while `agora-agent serve` or the app is connected, if your organization allows it (agora-agent status)."),
            }
            Ok(())
        }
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
                if policy.share_models {
                    let shared = host.shared_models();
                    let names = shared.iter().map(|m| m.model.as_str()).collect::<Vec<_>>().join(", ");
                    eprintln!("[shared models] {}", if shared.is_empty() { "none (agora-agent share <model>)" } else { &names });
                }
                eprintln!("Connected. Ctrl+C ends.");
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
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
            if failed.load(Ordering::SeqCst) { Err("the answer failed".into()) } else { Ok(()) }
        }
        "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command {other}\n\n{USAGE}")),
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
    println!("sharing Ollama models: {}", if p.share_models { "yes" } else { "no" });
    if p.connectors.is_empty() {
        println!("local connectors: none");
    }
    for c in &p.connectors {
        println!("local connector: {} ({})", c.name, c.kind);
    }
}
