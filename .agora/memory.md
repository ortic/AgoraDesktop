# Notes for later sessions

- Build/test: `cargo test` (offscreen screenshots included; `AGORA_SCREENSHOTS=/tmp/shots` keeps the PNGs),
  `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`. A cold build of the app takes minutes.
- The server is the sibling project `/home/agora/projects/agora` (its own `.agora/memory.md` says how to run it).
  `protocol.rs` mirrors the server's `crates/server/src/desktop.rs`; a feature that needs the server is two changes.
- Shared Ollama models (2026-12-13): app side in `crates/agora-core/src/ollama.rs` + `bridge.rs` (`models`, `llm`,
  `llmHead`/`llmChunk`/`llmEnd` messages, policy `shareModels`). Server side was written on the branch
  `desktop-shared-models` of the Agora repo (worktree `.worktrees/desktop-models`) (committed there, not merged).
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
  takes ~5 min. v0.2.0 (first with self-update) released 2026-12-13.
- Windows installer (2026-12-13): `installer/agora-desktop.iss` (Inno Setup, per-user, built in release.yml).
  Its AppId is repeated in `update.rs` (`installed::KEY`): change both or neither. Compile check here: Inno Setup 6
  (32-bit installer from jrsoftware/issrc releases) under Wine works for ISCC; running the setups under Wine didn't.
- Another session may commit in this repo while you build: if rustc says fields you just added are missing, the
  file was briefly reverted and restored with an old mtime — `touch` the sources and build again.
