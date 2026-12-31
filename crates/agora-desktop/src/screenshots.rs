//! Renders the app offscreen into PNGs for visual review (`AGORA_SCREENSHOTS=<dir>`), with
//! made-up data instead of a server.

use std::collections::VecDeque;
use std::path::PathBuf;

use agora_core::api::{ChatSummary, LoginStart, Me, Message, Model, ProjectSummary, User};
use agora_core::protocol::{BrowserPolicy, Call, CodePolicy, Connector, Policy, WorkspaceInfo};
use agora_core::tools::{ConnectorState, describe};
use egui_kittest::Harness;
use serde_json::json;

use crate::app::{Activity, App, Connection, Container, NewProject, OpenChat, Screen, State};

fn out_dir() -> Option<PathBuf> {
    std::env::var_os("AGORA_SCREENSHOTS").map(PathBuf::from)
}

/// One renderer at a time: several wgpu devices at once crash some drivers (as DbCraft found).
static RENDER: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn render_lock() -> std::sync::MutexGuard<'static, ()> {
    RENDER.lock().unwrap_or_else(|e| e.into_inner())
}

fn harness(state: State, dark: bool) -> Harness<'static, App> {
    let h = Harness::builder().with_size(egui::vec2(1320.0, 860.0)).with_pixels_per_point(1.5).wgpu().build_eframe(|cc| App::with_state(cc, state));
    h.ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
    h
}

fn save(h: &mut Harness<'_, App>, name: &str) {
    h.run_steps(4);
    let Some(dir) = out_dir() else { return };
    std::fs::create_dir_all(&dir).unwrap();
    let image = h.render().expect("render");
    let path = dir.join(format!("{name}.png"));
    image.save(&path).unwrap();
    eprintln!("wrote {}", path.display());
}

fn policy() -> Policy {
    Policy {
        desktop: true,
        code: Some(CodePolicy { images: vec!["mcr.microsoft.com/devcontainers/*".into()], ..Default::default() }),
        browser: Some(BrowserPolicy { allowed_domains: vec![], blocked_domains: vec!["facebook.com".into()], approval: "ask".into() }),
        connectors: vec![
            Connector {
                id: "1".into(),
                name: "Jira (local)".into(),
                kind: "mcp_stdio".into(),
                description: Some("Tickets of the platform team".into()),
                approval: "ask".into(),
                ..Default::default()
            },
            Connector { id: "2".into(), name: "Outlook".into(), kind: "mcp_stdio".into(), approval: "ask".into(), ..Default::default() },
        ],
        ..Default::default()
    }
}

fn signed_in() -> State {
    let mut s = State {
        screen: Screen::Main,
        server: "https://agora.example.com".into(),
        me: Some(Me {
            user: Some(User { id: "u".into(), name: "Ada Lovelace".into(), email: Some("ada@example.com".into()), role: "member".into() }),
            organization: "Example Corp".into(),
            notice: Some("Conversations are logged. No customer data.".into()),
            web_search: true,
            ..Default::default()
        }),
        models: vec![Model {
            id: "m1".into(),
            name: "Claude Opus 5.5".into(),
            model: "claude-opus-5-5".into(),
            provider: "Anthropic".into(),
            tools: true,
            web_search: true,
            vision: true,
            reasoning: true,
            ..Default::default()
        }],
        model: "m1".into(),
        chats: ["Fix the flaky login test", "Release notes for 2.4", "Compare the two vendor offers", "Why is the build slow?"]
            .iter()
            .enumerate()
            .map(|(i, t)| ChatSummary { id: format!("c{i}"), title: t.to_string(), pinned: i == 1, ..Default::default() })
            .collect(),
        projects: [("p1", "Shop API", true), ("p2", "Staff handbook", false)]
            .iter()
            .map(|(id, name, mine)| ProjectSummary {
                id: id.to_string(),
                name: name.to_string(),
                mine: *mine,
                owner: "Grace Hopper".into(),
                last_chat_at: Some(if *mine { "2026-12-20T10:00:00Z" } else { "2026-12-19T10:00:00Z" }.into()),
                ..Default::default()
            })
            .collect(),
        project: "p1".into(),
        projects_known: true,
        connection: Connection::Online,
        policy: policy(),
        workspace_path: "/home/ada/work/shop-api".into(),
        workspace: Some(WorkspaceInfo {
            name: "shop-api".into(),
            image: "mcr.microsoft.com/devcontainers/rust:1".into(),
            summary: None,
            instructions: None,
            memory: None,
        }),
        recent_workspaces: vec!["/home/ada/work/shop-api".into(), "/home/ada/work/website".into()],
        container: Container::Running,
        connectors: vec![
            ConnectorState { id: "1".into(), name: "Jira (local)".into(), status: "ready", tools: 7, error: None },
            ConnectorState {
                id: "2".into(),
                name: "Outlook".into(),
                status: "failed",
                tools: 0,
                error: Some("`outlook-mcp` isn't installed on this computer (or not on the PATH)".into()),
            },
        ],
        use_code: true,
        use_browser: true,
        side_open: true,
        ..Default::default()
    };
    s.use_connectors.insert("1".into());
    s
}

fn conversation() -> OpenChat {
    let user = Message {
        id: "u1".into(),
        role: "user".into(),
        content: "The login test fails every few runs on CI. Can you find out why and fix it?".into(),
        status: "complete".into(),
        ..Default::default()
    };
    let answer = Message {
        id: "a1".into(),
        role: "assistant".into(),
        status: "complete".into(),
        model_name: Some("claude-opus-5-5".into()),
        input_tokens: 18_420,
        output_tokens: 1_260,
        cost_usd: 0.1236,
        duration_ms: Some(41_300),
        parts: vec![
            json!({ "type": "reasoning", "text": "The test probably depends on timing…" }),
            json!({ "type": "agent", "id": "g1", "description": "Find the flaky tests", "prompt": "Search tests/ for sleeps.", "status": "done", "steps": 7, "output": "tests/login.rs sleeps 50 ms before checking the session." }),
            json!({ "type": "tool", "id": "t0", "agent": "g1", "feature": "code", "tool": "search_files", "input": { "pattern": "sleep\\(" }, "status": "done", "output": "tests/login.rs:22" }),
            json!({ "type": "compaction", "id": "c1", "status": "done" }),
            json!({ "type": "tool", "id": "t1", "feature": "code", "tool": "search_files", "input": { "pattern": "fn login_", "glob": "*.rs" }, "status": "done", "output": "tests/login.rs:14:async fn login_expires_session() {" }),
            json!({ "type": "tool", "id": "t2", "feature": "code", "tool": "read_file", "input": { "path": "tests/login.rs" }, "status": "done", "output": "…" }),
            json!({ "type": "tool", "id": "t3", "feature": "code", "tool": "edit_file", "input": { "path": "tests/login.rs", "old": "sleep(Duration::from_millis(50)).await;", "new": "clock.advance(Duration::from_secs(61));" }, "status": "done", "output": "Edited tests/login.rs (around line 22)." }),
            json!({ "type": "tool", "id": "t4", "feature": "code", "tool": "run_command", "input": { "command": "cargo test --test login -- --test-threads 8" }, "status": "done", "output": "running 6 tests\n......\ntest result: ok. 6 passed; 0 failed\n[exit code 0]" }),
            json!({ "type": "tool", "id": "t5", "feature": "code", "tool": "run_command", "input": { "command": "git push origin fix/login-test" }, "status": "denied", "output": "", "error": "The user declined this action." }),
        ],
        content: "The test raced the session clock: it **slept 50 ms** and hoped the session had expired by then, which holds on a fast machine and fails on a busy CI runner.\n\n## What I changed\n\n- `tests/login.rs` now advances the injected clock instead of sleeping:\n\n```rust\nclock.advance(Duration::from_secs(61));\nassert!(session.is_expired());\n```\n\n- No production code changed.\n\n| Run | Before | After |\n|---|---|---|\n| 50× locally | 4 failures | 0 failures |\n\nI did not push the branch, since you declined that. See the [testing guide](https://example.com/testing) for the clock helper.".into(),
        ..Default::default()
    };
    OpenChat { id: Some("c0".into()), title: "Fix the flaky login test".into(), messages: vec![user, answer], ..Default::default() }
}

#[test]
fn sign_in() {
    let _lock = render_lock();
    let mut s = State { screen: Screen::SignIn, ..Default::default() };
    s.signin.server = "agora.example.com".into();
    let mut h = harness(s, true);
    save(&mut h, "sign-in");
    let mut s = State { screen: Screen::SignIn, ..Default::default() };
    s.signin.server = "https://agora.example.com".into();
    s.signin.busy = true;
    s.signin.pending =
        Some(LoginStart { user_code: "K7QM-2HXD".into(), verify_url: "https://agora.example.com/desktop/link?code=K7QM-2HXD".into(), ..Default::default() });
    let mut h = harness(s, false);
    save(&mut h, "sign-in-code");
}

#[test]
fn chat_with_tools() {
    let _lock = render_lock();
    for dark in [true, false] {
        let mut s = signed_in();
        s.chat = conversation();
        s.changed = vec![agora_core::tools::checkpoints::Changed { message: "a1".into(), paths: vec!["tests/login.rs".into()] }];
        s.activity = VecDeque::from(vec![
            Activity { id: "t5".into(), feature: "code".into(), summary: "git push origin fix/login-test".into(), status: "denied".into() },
            Activity { id: "t4".into(), feature: "code".into(), summary: "cargo test --test login -- --test-threads 8".into(), status: "ok".into() },
            Activity { id: "t3".into(), feature: "code".into(), summary: "Edit tests/login.rs".into(), status: "ok".into() },
        ]);
        let mut h = harness(s, dark);
        save(&mut h, if dark { "chat-dark" } else { "chat-light" });
    }
}

/// A chat with sub-agents: their chats set in under it in the list and their cards in the answer;
/// then an agent's own chat, whose answer waits for a free place on the server.
#[test]
fn sub_agents() {
    use egui_kittest::kittest::Queryable;
    let _lock = render_lock();
    let with_agents = || {
        let mut s = signed_in();
        let agent = |id: &str, title: &str, answering: bool| ChatSummary {
            id: id.into(),
            title: title.into(),
            parent_id: Some("c0".into()),
            answering,
            ..Default::default()
        };
        s.chats.extend([agent("g1", "Review the fix", false), agent("g2", "Port the other tests", true)]);
        s
    };
    let mut s = with_agents();
    s.chat = conversation();
    let card = |id: &str, chat: &str, kind: Option<&str>, description: &str, status: &str, output: &str| {
        json!({ "type": "agent", "id": id, "chat": chat, "agentType": kind, "background": status == "background", "description": description,
                "prompt": "…", "status": status, "steps": 4, "output": output })
    };
    s.chat.messages[1].parts.insert(0, card("s1", "g1", Some("reviewer"), "Review the fix", "done", "The change is right."));
    s.chat.messages[1].parts.insert(1, card("s2", "g2", None, "Port the other tests", "background", ""));
    let mut h = harness(s, false);
    save(&mut h, "sub-agents");
    assert!(h.query_by_label_contains("runs in the background").is_some());

    let mut s = with_agents();
    let message = |id: &str, role: &str, content: &str, status: &str| Message {
        id: id.into(),
        role: role.into(),
        content: content.into(),
        status: status.into(),
        ..Default::default()
    };
    s.chat = OpenChat {
        id: Some("g2".into()),
        title: "Port the other tests".into(),
        messages: vec![message("u9", "user", "Port the tests in tests/session.rs to the fake clock.", "complete"), message("a9", "assistant", "", "streaming")],
        streaming: Some("a9".into()),
        queued: Some(2),
        parent: Some(agora_core::api::ChatParent { id: "c0".into(), title: "Fix the flaky login test".into() }),
        agent: json!({ "background": true, "reported": false, "worktree": ".worktrees/agent-1a2b3c4d", "branch": "agent/1a2b3c4d" }),
        ..Default::default()
    };
    let mut h = harness(s, false);
    save(&mut h, "sub-agent-chat");
    assert!(h.query_by_label_contains("Sub-agent of").is_some());
    assert!(h.query_by_label_contains("Waiting for a free place on the server (2 ahead)").is_some());
}

/// All chats grouped by project: folding a group, and a new chat from a project's heading.
#[test]
fn chats_by_project() {
    use egui_kittest::kittest::Queryable;
    let _lock = render_lock();
    let mut s = signed_in();
    s.project.clear();
    s.chat_group = "project".into();
    for (i, (id, name)) in [(0, ("p1", "Shop API")), (2, ("p2", "Staff handbook"))] {
        s.chats[i].project_id = Some(id.into());
        s.chats[i].project = Some(name.into());
    }
    s.chats[2].unread = true;
    let mut h = harness(s, false);
    save(&mut h, "chats-by-project");
    h.get_by_label("⏷ Staff handbook").click();
    h.run_steps(4);
    assert_eq!(h.state().s.chat_folded, ["project:p2"]);
    assert!(h.query_by_label_contains("Compare the two vendor offers").is_none());
    save(&mut h, "chats-by-project-folded");
    h.get_by_label("New chat in Shop API").click();
    h.run_steps(4);
    assert_eq!(h.state().s.chat.project_id.as_deref(), Some("p1"));
    assert!(h.state().s.project.is_empty(), "the list goes on showing all chats");
}

#[test]
fn slash_commands_and_attachments() {
    let _lock = render_lock();
    let mut s = signed_in();
    s.chat = conversation();
    s.input = "/re".into();
    s.attachments =
        vec![agora_core::api::Attachment { name: "error-screenshot.png".into(), media_type: "image/png".into(), data: String::new(), size: 482_113 }];
    s.policy.general.commands = vec![agora_core::protocol::SlashCommand {
        name: "release".into(),
        description: "Write release notes from the merged pull requests".into(),
        prompt: "Write release notes.".into(),
    }];
    s.commands = agora_core::commands::available(&s.policy, None, std::path::Path::new("/nonexistent"));
    s.commands.push(agora_core::commands::Command {
        name: "review".into(),
        description: "Review a file for bugs".into(),
        prompt: Some("Review $ARGUMENTS".into()),
        source: agora_core::commands::Source::Project,
    });
    let mut h = harness(s, true);
    save(&mut h, "commands");
}

/// The settings; the WSL part shows on Windows (here: with `AGORA_WSL_EXE` set).
#[test]
fn settings() {
    let _lock = render_lock();
    let mut s = signed_in();
    s.settings_open = true;
    s.wsl = true;
    s.wsl_connectors = true;
    s.wsl_distros = Some(Ok(vec!["Ubuntu".into(), "Debian".into()]));
    s.policy.share_models = true;
    let model =
        |model: &str, size: u64, vision: bool, tools: bool| agora_core::ollama::LocalModel { model: model.into(), size, vision, tools, ..Default::default() };
    s.ollama_models = Some(Ok(vec![
        model("gemma3:12b", 8_100_000_000, true, false),
        model("llama3.3:70b", 42_500_000_000, false, true),
        model("qwen3:8b", 5_200_000_000, false, true),
    ]));
    s.shared_models = vec!["llama3.3:70b".into(), "qwen3:8b".into()];
    s.serving = 1;
    let server = |id: &str, kind, gpu_gb, shared| agora_core::local_servers::ServerConfig {
        id: id.into(),
        kind,
        model: id.into(),
        command: "server".into(),
        base_url: "http://127.0.0.1:8080/v1".into(),
        health: "http://127.0.0.1:8080/health".into(),
        gpu_gb,
        shared,
        ..Default::default()
    };
    s.local_servers = vec![
        server("qwen4-35b-a3b", agora_core::local_servers::Kind::Chat, 41.0, true),
        server("qwen3-tts", agora_core::local_servers::Kind::Speech, 6.0, false),
    ];
    s.gpu_budget_gb = 60.0;
    s.update_check = true;
    s.update = crate::app::UpdateState::Available(agora_core::update::Release {
        version: "0.2.0".into(),
        page: "https://github.com/ortic/AgoraDesktop/releases/tag/v0.2.0".into(),
        notes: String::new(),
        zip: Some(agora_core::update::Asset { name: "AgoraDesktop-v0.2.0-windows-x64.zip".into(), url: String::new(), size: 13_000_000, checksum_url: None }),
    });
    let mut h = harness(s, false);
    save(&mut h, "settings");
}

/// The dialog that adds a local model server, over the settings; and changing one.
#[test]
fn local_server_form() {
    let _lock = render_lock();
    let mut s = signed_in();
    s.settings_open = true;
    s.policy.share_models = true;
    let existing = agora_core::local_servers::ServerConfig {
        id: "qwen3-tts".into(),
        kind: agora_core::local_servers::Kind::Speech,
        model: "qwen3-tts".into(),
        cwd: "/home/ada/local-ai/qwen3-tts".into(),
        command: ".venv/bin/python".into(),
        args: vec!["server.py".into(), "--host".into(), "127.0.0.1".into(), "--port".into(), "8081".into()],
        base_url: "http://127.0.0.1:8081/v1".into(),
        health: "http://127.0.0.1:8081/health".into(),
        gpu_gb: 6.0,
        shared: true,
        ..Default::default()
    };
    s.local_servers = vec![existing];
    s.gpu_budget_gb = 60.0;
    let mut form = crate::server_form::ServerForm::new(&s.local_servers);
    form.cfg.model = "gemma3-27b".into();
    form.cfg.id = "gemma3-27b".into();
    form.cfg.cwd = "/home/ada/local-ai/llama".into();
    form.args = form.args.replace("model.gguf", "models/gemma-3-27b-Q4_K_M.gguf").replace("MODEL", "gemma3-27b");
    form.cfg.gpu_gb = 20.0;
    form.cfg.shared = true;
    let edit = crate::server_form::ServerForm::edit(0, &s.local_servers[0]);
    s.server_form = Some(form);
    let mut h = harness(s, false);
    save(&mut h, "local-server-add");
    h.state_mut().s.server_form = Some(edit);
    save(&mut h, "local-server-edit");
}

#[test]
fn new_project() {
    let _lock = render_lock();
    let mut s = signed_in();
    s.new_project = Some(NewProject {
        name: "Checkout rewrite".into(),
        description: "Moving the checkout to the new payment provider".into(),
        instructions: "We write Rust 2024. Money is always in minor units.\nAsk before changing the public API.".into(),
        files: vec!["/home/ada/docs/payment-api.pdf".into(), "/home/ada/docs/decisions.md".into()],
        ..Default::default()
    });
    let mut h = harness(s, true);
    save(&mut h, "new-project");
}

#[test]
fn new_chat_and_restricted_account() {
    use egui_kittest::kittest::Queryable;
    let _lock = render_lock();
    let mut s = signed_in();
    s.chat.project_id = Some("p1".into());
    let mut h = harness(s, true);
    save(&mut h, "new-chat");
    // the project is chosen in the middle of the page
    let mut s = signed_in();
    s.project.clear();
    let mut h = harness(s, false);
    save(&mut h, "new-chat-no-project");
    h.get_by_label("No project: choose one").click();
    save(&mut h, "new-chat-choose-project");
    h.get_by_label_contains("shared by").click();
    h.run_steps(4);
    assert_eq!(h.state().s.chat.project_id.as_deref(), Some("p2"));
    save(&mut h, "new-chat-project");
    h.get_by_label("Project: Staff handbook");
    // an account that was granted the app, but neither code nor the browser
    let mut s = signed_in();
    s.policy = Policy { desktop: true, ..Default::default() };
    s.workspace = None;
    s.connectors.clear();
    let mut h = harness(s, false);
    save(&mut h, "restricted");
}

#[test]
fn approvals() {
    let _lock = render_lock();
    let call = |tool: &str, input: serde_json::Value| Call {
        id: "1".into(),
        chat_id: "c0".into(),
        message_id: "a1".into(),
        feature: "code".into(),
        connector_id: None,
        tool: tool.into(),
        input,
        approval: "ask".into(),
    };
    for (name, call) in [
        ("approve-command", call("run_command", json!({ "command": "cargo test --test login -- --test-threads 8" }))),
        (
            "approve-edit",
            call(
                "edit_file",
                json!({ "path": "tests/login.rs", "old": "    sleep(Duration::from_millis(50)).await;", "new": "    clock.advance(Duration::from_secs(61));\n    assert!(session.is_expired());" }),
            ),
        ),
    ] {
        let mut s = signed_in();
        s.chat = conversation();
        let (tx, _rx) = std::sync::mpsc::channel();
        s.approvals.push_back((describe(&call, None), tx));
        let mut h = harness(s, true);
        save(&mut h, name);
    }
}

/// Two versions of an answer, a server tool waiting for the person, a queued message, the
/// chat list's markers and the composer's switches.
#[test]
fn branches_server_approval_and_queue() {
    let _lock = render_lock();
    let mut s = signed_in();
    let mut chat = conversation();
    let mut again = chat.messages[1].clone();
    again.id = "a1b".into();
    again.created_at = "2026-12-13T10:00:00Z".into();
    again.status = "streaming".into();
    again.content = "Looking at the Jira ticket first.".into();
    again.parts = vec![
        json!({ "type": "tool", "id": "s1", "connector": "Jira", "tool": "create_issue", "input": { "project": "SHOP", "title": "Flaky login test" }, "status": "asking" }),
    ];
    chat.messages[1].created_at = "2026-12-13T09:00:00Z".into();
    chat.messages[0].parent_id = None;
    chat.messages[1].parent_id = Some("u1".into());
    again.parent_id = Some("u1".into());
    chat.tree = vec![chat.messages[0].clone(), chat.messages[1].clone(), again.clone()];
    chat.messages[1] = again;
    chat.streaming = Some("a1b".into());
    chat.pinned = true;
    chat.schedule = Some(json!({ "label": "daily 08:00", "next": "2026-12-14T08:00:00+01:00", "prompt": "Check CI" }));
    s.chat = chat;
    s.queued = vec![crate::app::Queued { id: None, text: "Also look at the logout test.".into(), files: 0 }];
    s.chats[0].answering = true;
    s.chats[2].unread = true;
    s.chats[3].schedule = Some(json!({ "label": "weekly" }));
    s.waiting.insert("c1".into());
    s.sources = vec!["Confluence".into()];
    s.mcp_servers = vec!["Jira".into()];
    s.use_mcp = true;
    s.effort = Some("high".into());
    let mut h = harness(s, true);
    save(&mut h, "branches-and-server-approval");
}

#[test]
fn account() {
    let _lock = render_lock();
    let mut s = signed_in();
    let mut a = crate::account::Account { page: Some(crate::account::Page::Usage), ..Default::default() };
    a.data.insert(
        crate::account::Page::Usage,
        json!({
            "budget": { "limit": 50.0, "source": "your group", "spent": 18.4 },
            "models": [
                { "model": "Claude Opus 5.5", "requests": 412, "inputTokens": 3_200_000, "outputTokens": 210_000, "costUsd": 15.2 },
                { "model": "Claude Haiku 5.5", "requests": 980, "inputTokens": 1_100_000, "outputTokens": 90_000, "costUsd": 3.2 }
            ],
            "days": [
                { "day": "2026-12-11", "costUsd": 6.1, "requests": 300 },
                { "day": "2026-12-12", "costUsd": 9.8, "requests": 610 },
                { "day": "2026-12-13", "costUsd": 2.5, "requests": 120 }
            ]
        }),
    );
    s.account = Some(a);
    let mut h = harness(s, false);
    save(&mut h, "account-usage");
}

fn wait_until(h: &mut Harness<'_, App>, what: &str, done: impl Fn(&App) -> bool) {
    let start = std::time::Instant::now();
    while !done(h.state()) {
        assert!(start.elapsed() < std::time::Duration::from_secs(90), "timed out waiting for {what}");
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    h.run_steps(3);
}

/// The real app against a running Agora: `AGORA_DESKTOP_HOME` holds a signed-in profile,
/// `AGORA_E2E_WORKSPACE` a project folder, and the server's model follows the `SCRIPT:` in the
/// prompt (see the README's section on testing). Code changes must be set to ask.
#[test]
#[ignore = "needs a running Agora server with a scripted model"]
fn live() {
    use egui_kittest::kittest::Queryable;
    let _lock = render_lock();
    let paths = agora_core::config::Paths::detect().unwrap();
    let workspace = std::env::var("AGORA_E2E_WORKSPACE").expect("AGORA_E2E_WORKSPACE");
    let mut h = Harness::builder().with_size(egui::vec2(1320.0, 860.0)).with_pixels_per_point(1.5).wgpu().build_eframe(|cc| App::new(cc, Some(paths)));
    h.ctx.set_theme(egui::Theme::Dark);
    wait_until(&mut h, "the session", |a| a.s.me.is_some() && a.s.connection == Connection::Online && a.s.policy.desktop && !a.s.model.is_empty());
    assert!(h.state().s.policy.code.is_some(), "code isn't granted to the test account");
    h.state_mut().open_workspace(&workspace);
    wait_until(&mut h, "the project", |a| a.s.workspace.is_some() || a.s.workspace_error.is_some());
    assert_eq!(h.state().s.workspace_error, None);

    h.state_mut().s.input = r#"SCRIPT: [{"tool":"read_file","args":{"path":"README.md"}},{"tool":"run_command","args":{"command":"echo from the window > gui.txt && cat gui.txt"}},{"tool":"run_command","args":{"command":"rm gui.txt"}}]"#.into();
    h.state_mut().send();
    wait_until(&mut h, "the first approval", |a| !a.s.approvals.is_empty());
    assert_eq!(h.state().s.approvals[0].0.detail, "echo from the window > gui.txt && cat gui.txt");
    save(&mut h, "live-approval");
    h.get_by_label("Allow").click();
    wait_until(&mut h, "the second approval", |a| a.s.approvals.front().is_some_and(|r| r.0.detail == "rm gui.txt"));
    assert!(std::path::Path::new(&workspace).join("gui.txt").exists(), "the approved command didn't run");
    h.get_by_label("Decline").click();
    wait_until(&mut h, "the answer", |a| a.s.chat.streaming.is_none() && a.s.chat.messages.len() == 2);
    let answer = h.state().s.chat.messages[1].clone();
    assert_eq!(answer.status, "complete");
    assert!(answer.content.contains("from the window"), "{}", answer.content);
    assert!(answer.content.contains("The user declined this action."), "{}", answer.content);
    let statuses: Vec<&str> = answer.parts.iter().filter(|p| p["type"] == "tool").map(|p| p["status"].as_str().unwrap_or_default()).collect();
    assert_eq!(statuses, ["done", "done", "denied"]);
    assert!(std::path::Path::new(&workspace).join("gui.txt").exists(), "the declined command ran");
    wait_until(&mut h, "the chat list", |a| !a.s.chats.is_empty());
    save(&mut h, "live-done");
    std::fs::remove_file(std::path::Path::new(&workspace).join("gui.txt")).unwrap();
}

/// Making a project in the window of the real app, against a running Agora (as `live`):
/// `AGORA_E2E_FILE` is a text file to add to it.
#[test]
#[ignore = "needs a running Agora server with a scripted model"]
fn live_project() {
    use egui_kittest::kittest::Queryable;
    let _lock = render_lock();
    let paths = agora_core::config::Paths::detect().unwrap();
    let file = std::path::PathBuf::from(std::env::var("AGORA_E2E_FILE").expect("AGORA_E2E_FILE"));
    let mut h = Harness::builder().with_size(egui::vec2(1320.0, 860.0)).with_pixels_per_point(1.5).wgpu().build_eframe(|cc| App::new(cc, Some(paths)));
    wait_until(&mut h, "the session", |a| a.s.me.is_some() && !a.s.model.is_empty() && a.s.projects_known);
    let name = format!("Made in the window {}", std::process::id());
    h.state_mut().s.new_project =
        Some(NewProject { name: name.clone(), instructions: "WINDOW-INSTR".into(), files: vec![file, "/nonexistent/gone.txt".into()], ..Default::default() });
    h.run_steps(3);
    save(&mut h, "live-new-project");
    h.get_by_label("Create").click();
    wait_until(&mut h, "the project", |a| a.s.new_project.is_none());
    let made = h.state().s.projects.iter().find(|p| p.name == name).cloned().expect("the project is in the list");
    assert_eq!(h.state().s.project, made.id, "the new project is the one chosen");
    assert!(h.state().s.notice.as_deref().is_some_and(|n| n.contains("gone.txt")), "{:?}", h.state().s.notice);
    // a chat started now belongs to it
    h.state_mut().s.input = "hello from the new project".into();
    h.state_mut().send();
    wait_until(&mut h, "the answer", |a| a.s.chat.streaming.is_none() && a.s.chat.messages.len() == 2);
    wait_until(&mut h, "the chat list", |a| a.s.chats.len() == 1);
    assert_eq!(h.state().s.chats[0].project_id.as_deref(), Some(made.id.as_str()));
    save(&mut h, "live-project-chat");
}

/// The SSH bridge: closed and open in the side panel, its log, and the question before a command.
#[test]
fn ssh_bridge() {
    use agora_core::protocol::BridgePolicy;
    use agora_core::ssh_bridge::Status;
    let _lock = render_lock();
    let state = || {
        let mut s = signed_in();
        s.policy.bridge = Some(BridgePolicy { hosts: vec!["*.example.ts.net".into()], approval: "ask".into() });
        s
    };
    let mut h = harness(state(), false);
    save(&mut h, "bridge-closed");
    h.state_mut().set_ssh_bridge(true);
    // the organization's policy hasn't arrived at the tools: it stays closed
    assert!(!h.state().host.ssh().is_open());
    let host = h.state().host.clone();
    host.set_policy(state().policy);
    h.state_mut().set_ssh_bridge(true);
    let ssh = host.ssh();
    assert!(ssh.is_open());
    let chat = h.state().s.chats[0].id.clone();
    ssh.begin("b1", &chat, "deploy@web-1.example.ts.net", "systemctl status shop --no-pager", "").unwrap();
    ssh.running("b1");
    ssh.append("b1", "● shop.service - Shop\n     Active: failed (Result: exit-code)\n");
    ssh.finish("b1", Status::Exited(3));
    ssh.begin("b2", "elsewhere", "root@db.example.ts.net", "rm -rf /var/lib/postgresql", "").unwrap();
    ssh.finish("b2", Status::Declined);
    let ended = ssh.begin("b3", &chat, "deploy@web-1.example.ts.net", "journalctl -u shop -f", "").unwrap();
    ssh.running("b3");
    ssh.append("b3", "Dec 23 10:14:02 web-1 shop[812]: could not connect to db.example.ts.net:5432\n");
    h.state_mut().s.bridge_log_open = true;
    save(&mut h, "bridge-log");
    {
        use egui_kittest::kittest::Queryable;
        h.get_by_label("End").click();
        h.run_steps(2);
    }
    assert!(ended.load(std::sync::atomic::Ordering::SeqCst), "the End button ends the command");
    ssh.finish("b3", Status::Ended);
    h.state_mut().set_ssh_bridge(false);
    assert!(!ssh.is_open());

    let call = Call {
        id: "1".into(),
        chat_id: "c0".into(),
        message_id: "a1".into(),
        feature: "bridge".into(),
        connector_id: None,
        tool: "bridge_ssh".into(),
        input: json!({ "host": "deploy@web-1.example.ts.net", "command": "sudo tee /etc/shop.conf >/dev/null && sudo systemctl restart shop && sleep 2 && systemctl is-active shop && curl -fsS https://web-1.example.ts.net/health/with/a/long/path/that/has/no/spaces/at/all/and/goes/on?verbose=true&format=json | jq .status", "stdin": "db = db.example.ts.net\n" }),
        approval: "ask".into(),
    };
    let mut s = state();
    let (tx, _rx) = std::sync::mpsc::channel();
    s.approvals.push_back((describe(&call, None), tx));
    let mut h = harness(s, true);
    save(&mut h, "approve-bridge");
}
