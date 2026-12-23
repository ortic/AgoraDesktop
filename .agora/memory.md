# Notes for later sessions

- Build/test: `cargo test` (offscreen screenshots included; `AGORA_SCREENSHOTS=/tmp/shots` keeps the PNGs),
  `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`. A cold build of the app takes minutes.
- The server is the sibling project `/home/agora/projects/agora` (its own `.agora/memory.md` says how to run it).
  `protocol.rs` mirrors the server's `crates/server/src/desktop.rs`; a feature that needs the server is two changes.
- Shared Ollama models (2026-12-13): app side in `crates/agora-core/src/ollama.rs` + `bridge.rs` (`models`, `llm`,
  `llmHead`/`llmChunk`/`llmEnd` messages, policy `shareModels`). Server side was written on the branch
  `desktop-shared-models` of the Agora repo (worktree `.worktrees/desktop-models`) (merged into master 2026-12-13).
- No Ollama in this environment: tests use a stand-in TCP server (see `ollama.rs` tests).
- Other sessions may edit this working tree at the same time: never `git add -A`; stage only your own files and
  hunks, and verify a commit in a throwaway worktree (`git worktree add /tmp/verify HEAD`, `CARGO_TARGET_DIR` of the main tree).
- Shared models end-to-end check: test server of the Agora branch in `/home/agora/shared-models-test/` (README.txt there),
  `device-token.sh` gives a token; put it in `$AGORA_DESKTOP_HOME/config/credentials` with `server`/`device_id`/`ollama_url`
  in `config.toml`, run `agora-agent share …` + `serve` against a fake Ollama (a small Python HTTP server).
- Feature parity with the web app / Android (2026-12-13): the Android client (`/home/agora/projects/agoraandroid`,
  `data/Api.kt`, `ui/AppViewModel.kt`) is the quickest spec of the server's REST calls. Account window: `account.rs`
  (pages load `Value`s, `Event::Account`/`AccountDone`). Chat branches: `OpenChat.tree` holds all messages.
- Self-update (2026-12-13): `crates/agora-core/src/update.rs` reads GitHub's latest release of ortic/AgoraDesktop
  (public, no token); only Windows zips exist, so elsewhere it only tells. The swap (rename running exe to `.old`)
  was never run on Windows itself. Version = Cargo.toml's; release.yml refuses a tag that differs.
  Releasing: bump `[workspace.package] version`, commit, `git tag -a vX.Y.Z` + push the tag; Release workflow
  takes 5-12 min (ARM64 last). v0.2.0 (first with self-update) released 2026-12-13; v0.3.0 (web-app parity) same day; v0.4.0 (first with installers) same day; v0.5.0 (local model servers) same day; v0.6.0 (Ollama auto-start, icon, waiting-chat link) same day; v0.7.0 (local server add/edit dialog) 2026-12-14; v0.8.0 (SSH bridge) 2026-12-23.
  Don't `gh run watch` a release in one command: the tool call times out after 300 s — poll in steps.
- The server side of shared models was merged into Agora's master (c63491e, 2026-12-13); the server has no
  releases/tags, deploying it is separate.
- Windows installer (2026-12-13): `installer/agora-desktop.iss` (Inno Setup, per-user, built in release.yml).
  Its AppId is repeated in `update.rs` (`installed::KEY`): change both or neither. Compile check here: Inno Setup 6
  (32-bit installer from jrsoftware/issrc releases) under Wine works for ISCC; running the setups under Wine didn't.
- Another session may commit in this repo while you build: if rustc says fields you just added are missing, the
  file was briefly reverted and restored with an old mtime — `touch` the sources and build again.
- Local model servers (2026-12-13, commit 6bd59ba, design "running and sharing local model servers"): app side of
  plan steps 1–3 + a first settings section in `local_servers.rs`/`bridge.rs`. Server side on Agora's branch
  `desktop-local-servers` (merged into master 2026-12-13, cc64593). E2E:
  /home/agora/shared-models-test/local-servers-e2e.sh. Open: tray icon, "starting…" in the chat. Add/edit form: `server_form.rs`
  (2026-12-14); edits `s.local_servers` + `apply_settings()` = live, no restart.
  Rust's empty float `sum()` is -0.0 (shows "-0 GB"): fold from 0.0.
- macOS CI pitfalls: Python's `http.server.HTTPServer` hangs in its bind (getfqdn) — test stand-ins use
  `socketserver.TCPServer`; ports from `bind(:0)` can repeat unless the listeners are held together. macOS jobs
  sometimes wait 15 min for a runner and get cancelled: `gh run rerun <id> --failed`.
- Ollama auto-start (2026-12-13, commit 0b7569f): `crates/agora-core/src/ollama_server.rs` (`Supervisor` in `Host`,
  `host.ollama()`). Config `ollama_autostart` is the newtype `config::On` (default true; derive(Default) would give false).
  Its tests use a fake `ollama` Python script (unix only) and a lookup that sees only `ollama_path`, so a real Ollama
  of the machine is never found. `agora-agent models` with a fake on PATH is a quick manual check.
- App icon (2026-12-13, b2be955): `crates/agora-desktop/assets/icon.{svg,png,ico}` = the web app's favicon. Window icon
  via `with_icon` in main.rs; `build.rs` embeds the .ico + version info on Windows (winresource; cross builds use
  mingw windres — `wrestool -l` on the .exe shows it). Installer: `SetupIconFile`. Change all three from the SVG.
- SSH bridge (2026-12-23): `crates/agora-core/src/ssh_bridge.rs` (log, exec), `Host::run_bridge`, window in `bridge_log.rs`; policy
  `bridge`, message `{"type":"bridge","open":…}`. Server side merged into Agora's master 2026-12-23 (28ddfcb,
  migration 0024): deploy it before the app has any use for it. User's choice: SSH is the main focus; must be visible and endable in the app.
  Its E2E test needs `sshd -f` with an ABSOLUTE config path (it re-execs from `/`).
