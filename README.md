# Agora Desktop

[Agora](https://github.com/ortic/Agora) on your computer. Agora is the backend: the models, the
conversations, budgets, the audit trail and the rules live there. This app is a client that adds
what only a program on the computer can do for a model:

- **Code in dev containers.** Open a project folder; the model reads and changes its files and
  runs commands (build, test, git) inside a container that only has that folder.
- **A browser.** The model opens pages, clicks and types in a browser window of its own, with a
  separate profile: not your everyday browser, its cookies or its passwords.
- **Local connectors.** [Model Context Protocol](https://modelcontextprotocol.io) servers on
  your computer (a program the app starts, or a local URL) give the model your local apps and
  resources.
- **An SSH bridge.** A model that works elsewhere (a cloud environment on the server) runs commands
  on hosts only your computer reaches, through your computer's own `ssh`: see [SSH bridge](#ssh-bridge).

And one thing in the other direction:

- **Models of your computer for everyone.** Models of the [Ollama](https://ollama.com) running
  on your computer can be shared with the other people of the Agora server: see
  [Sharing Ollama models](#sharing-ollama-models).

For longer work on code:

- **Project instructions.** `AGENTS.md` (or else `CLAUDE.md`) at the project root is given to the
  model with every message, and so is `instructions.md` in the app's settings folder: your own
  instructions for every project.
- **Project notes.** The model keeps what is worth knowing next time in `.agora/memory.md` in
  the project, and gets it back in later sessions. It is a file like any other: read it, edit
  it, commit it or ignore it.
- **Undo.** Before the model writes or edits a file, the app keeps what it held. "Undo file
  changes" under an answer puts the files back as they were before that answer (and the ones
  after it). What commands change is not covered; use git for that.
- **Command output while it runs.** You see a command's output in the chat as it is printed,
  and so does the model: after 30 seconds (or when the output matches a pattern it waits for)
  it gets what was printed so far while the command goes on, so it can end a build that has
  already failed or carry on once a server is up. Commands can also be started in the
  background (dev servers, watchers) and read later.
- **Projects.** The list above the chats chooses one of your projects on the server
  (instructions and files the model gets with every message), and "New project…" in it makes
  one: name, instructions, files. Sharing and later changes happen in the web app. Its chats are shown, new
  chats go into it, and the folder open with it is opened again when you choose it.
  A new chat also shows its project in the middle of the page, to choose another one there.
  `agora-agent ask --project <name>` does the same from a terminal.
- **Images and PDFs.** Attach them to a message (the Attach button, or drop them on the window);
  the model can also read image and PDF files of the project. Needs a model that reads images.
- **Slash commands.** Type `/` in the message box: `/help`, `/new`, `/compact`, `/undo`,
  `/model <name>`, `/init`, the commands your organization defined, and your own: one Markdown
  file per command in the project's `.agora/commands/` (also `.claude/commands/`) or in
  `commands/` in the app's settings folder. `$ARGUMENTS` in the file stands for what you type
  after the name; a first block between `---` lines may hold `description: …`. Administrators
  can turn commands from files off.
- **Everything about a task in one call.** `collect_files` gives the model the project's
  layout, its files ranked by how much they have to do with the task, and the content of the
  most relevant ones, instead of a round of listing, searching and reading.
- **Everything of a chat the web app has.** Versions: edit a sent message or write an answer
  again, and go between the versions with ‹ › under them. The chat's own instructions, its
  project, pin, rename, save as Markdown (the ⋯ menu above it). Switches for knowledge sources,
  the tools of your services, thinking effort and the cloud environment, remembered per chat.
  Tools of services that wait for you are allowed or declined in the answer. Pictures of
  messages are shown. Messages typed while an answer is written are queued and sent when it
  ends. `/continue 5h`, `/schedule daily 08:00 …`, `/retry`, `/stop`, `/rename`, `/web`,
  `/effort`, `/project`, `/pin`, `/export`. The chat list marks unread chats, answers being
  written and chats waiting for you, and filters by them (≡); the same menu groups it by day or
  by project, in groups that fold, with a + on a project's heading for a new chat in it. The
  window asks for attention when
  an answer ends in the background or a chat waits.
- **Your account** (the person button below the chats): the month's usage against the budget,
  projects (instructions, files, delete), cloud environments (start, stop, restart, keep
  running, make default, create), services and knowledge sources to connect (token or OAuth
  in the browser), devices signed in, and API tokens. Sharing, a cloud environment's files and
  terminal, and administration stay in the web app.
- **Sub-agents and long sessions** happen on the server: a model can hand parts of the work to
  sub-agents, reads run at the same time, and a conversation that outgrows the model's context
  is summarized and continues.

**Administrators decide all of it.** Nothing is available until it is granted in Agora
(*Administration → Desktop*): who may sign in with the app at all, who gets code, who gets the
browser, and each connector, for everyone or for groups. Allowed container images, allowed and
blocked sites, and whether the person confirms each change are set there too. Every tool call is
recorded in Agora (who, which computer, what, how it ended) and in its audit log.

![A conversation in which the model fixed a test in the project's dev container](docs/screenshots/chat.png)

When the organization wants changes confirmed, the app asks before a command runs or a file
changes:

![The app asks before an edit](docs/screenshots/approval.png)

## How it works

```
Agora Desktop ── REST + SSE ──► Agora server ──► model
      ▲                              │
      └──── WebSocket: tool calls ◄──┘
```

The model's tool loop runs on the server. When a model calls a tool that needs the computer, the
server sends the call down the app's WebSocket; the app checks it against the policy it was
given, asks the person if the policy says so, runs it, and sends the result back. The server only
offers a model the tools its user was granted, and only for messages sent from the app itself (the
SSH bridge, while you have it open, also for messages from the web app).

Signing in happens in the browser: the app shows a code, you confirm it in Agora's web app (so
single sign-on works), and the app receives a token for this device. Devices are listed under
*Settings* in the web app and can be signed out there, or by an administrator.

## What is enforced where

  A sub-agent with a chat of its own sits under the chat that started it in the list; its card opens
  that chat, where you can read along and write to it. An answer the server has wait for a free place
  says so.
- **The server** decides what a model is offered: only tools of features the person was granted,
  only for messages this app sent (the SSH bridge excepted), and it refuses blocked sites and hosts before a call leaves. It records
  every call.
- **The app** checks each call against the same policy again, asks you when the policy wants a
  confirmation, starts only allowed images and listed connectors, and leaves pages outside the
  allowed sites. It runs with your rights on your computer: the policy limits what a *model* can
  do through it, not what you can do yourself.
- The dev container is the boundary for code: commands run as a container process with the
  project folder mounted, and with no network if the organization says so. It is not a virtual
  machine; don't open a folder you wouldn't run `docker run -v` on.
- Text on web pages and in files can try to instruct a model. Confirmations exist for that
  reason; an organization that turns them off should restrict sites and network accordingly.

## Install

Windows (x64 and ARM64), per [release](https://github.com/ortic/AgoraDesktop/releases): an installer
(`…-setup.exe`, [Inno Setup](https://jrsoftware.org/isinfo.php), `installer/agora-desktop.iss`) or a
zip; unzip anywhere and start `agora-desktop.exe`. The installer needs no administrator: it installs
for the person into `%LOCALAPPDATA%\Programs\Agora Desktop` (a folder they can write, which the
self-update needs), with a Start menu entry and an uninstaller; a newer setup installs over an older
one. The app updates itself either way: it looks for a new release when it
starts (*Settings → Look for a new version when the app starts*), and *Update to …* in the
settings downloads the zip, checks it against its `.sha256`, puts the new programs in place of the
running ones (the old ones are renamed to `*.old` and removed with the next start) and restarts; in
an installed copy it also sets the version shown in Windows' installed apps.
`agora-agent update` does the same without a window (`--check` only tells). A release is a tag
`v<version>` matching `version` in `Cargo.toml` (the release workflow refuses anything else).

Other systems: from source (Rust 1.95+):

```bash
cargo run --profile fast -p agora-desktop      # the app
cargo run -p agora-core --bin agora-agent      # the same without a window
```

On Linux the build needs the usual GUI headers (`libgtk-3-dev libxkbcommon-dev libwayland-dev`).

For the features: Docker (Docker Desktop, Docker Engine, or Podman with its `docker` command) for
dev containers; Chrome, Edge or Chromium for the browser.

## Dev containers

The app reads `.devcontainer/devcontainer.json` (or `.devcontainer.json`): `image`,
`containerEnv`, `remoteUser` and `postCreateCommand`. Without one, the organization's default
image is used. Projects that *build* their image (`build`, `dockerComposeFile`) need a named
`image` for now. The folder is mounted at `/workspace`; the container is named
`agora-<folder>-<hash>`, is kept between sessions (so installed packages stay) and can be reset
from the app.

On Linux, commands run as the container's user with your user id when the image has one, so new
files are yours. In images with only root, what root creates in the project is handed to you
after each command.

### On Windows: inside WSL

*Settings → Windows Subsystem for Linux → Run dev containers inside WSL* makes the app use the
Docker of a WSL distribution (`wsl.exe -d <distribution> --exec docker …`) instead of one on
Windows, so Docker Desktop isn't needed: install Docker Engine in the distribution. Project
folders can be on a Windows drive (`C:\work\shop` is mounted from `/mnt/c/work/shop`) or inside
WSL (`\\wsl.localhost\Ubuntu\home\you\shop`, which is much faster); a folder of another
distribution than the chosen one is refused. *Start local connectors inside WSL too* runs their
commands there through a login shell, with the connector's environment; `~/` in their arguments
is the home folder in WSL. The browser always runs on Windows. `agora-agent` follows the same
settings (`wsl`, `wsl_distro`, `wsl_connectors` in `config.toml`).

## SSH bridge

A cloud environment runs on the Agora server: it doesn't reach the hosts your computer reaches over
Tailscale, a VPN, the local network or with your SSH keys. The bridge lets the model run commands
there through your computer. Your organization grants it (*Administration → Desktop → SSH bridge*:
for whom, which hosts, whether you confirm commands).

1. *This computer → SSH bridge → Open the bridge*. It is closed whenever the app starts.
2. Send a message in a chat with a cloud environment (or a project open here), in the app or the web
   app. The model gets `bridge_ssh` (a command on a host, with text as its input if need be) and
   `bridge_hosts` (the aliases of your ssh config and the machines of your tailnet).
3. *Bridge log* shows every command, its input and what the host answers, live and by chat. *End*
   stops one command, *End for this chat* also refuses further ones of that chat, *Close the bridge*
   ends everything. While the bridge is open the bar above the chat says so.

Commands run with the `ssh` on your PATH (on Windows the OpenSSH client of Windows, not the one in WSL)
and your `~/.ssh/config`, without agent or port forwarding. Nothing can be typed: keys with a passphrase
must be in your SSH agent, and a host you never connected to is refused until you accepted its key once.
Ending closes the connection; what the command did, or a process that doesn't mind losing its
connection, stays on the host. *Allow commands on this host in this chat* covers that host and user only.
Where the organization lets commands run without asking, whoever uses your Agora account has the reach of
your keys while the bridge is open.

Without a window: `agora-agent serve --bridge` (with `--yes` if commands are to be confirmed).

## Sharing Ollama models

A computer with a good graphics card can offer its models to everyone, without the server
having to reach it. In *Settings → Share models of Ollama on this computer*, tick the models
(the list is what `ollama list` shows, without embedding models). They then appear in
everybody's list of models in Agora, named after the model and this computer, and are used
like any other model: in the web app, in other people's Agora Desktop, through Agora's API.

```
someone's chat ──► Agora server ── WebSocket of this app ──► this app ──► Ollama (127.0.0.1:11434)
```

- An administrator has to allow it first (*Administration → Desktop → Share models*), for
  everyone or for groups. Shared models are ordinary models in *Administration → Models*:
  administrators can rename them, limit them to groups or turn them off there.
- They are offered only while this app (or `agora-agent serve`) is connected. Once a minute
  the app looks whether Ollama still has them; a model that was removed, or an Ollama that
  isn't running, takes them out of the list.
- What people send to such a model, attachments included, passes through this computer and
  is processed by its Ollama. The app answers only for the models that are ticked, and only
  with chat completions: nothing else of Ollama or of the computer is reachable this way.
- The app tells the server the context length Ollama reports for the model. Ollama itself
  may be set to less (`OLLAMA_CONTEXT_LENGTH`) and then cuts long conversations off silently:
  set it to what the computer can hold.
- Stopping an answer ends Ollama's work with the next piece of text it writes, not before.

Without a window: `agora-agent models` lists them, `agora-agent share llama3.3:70b qwen3:8b`
chooses (`agora-agent share` alone: none), `agora-agent serve` offers them. The settings are
`ollama_url` (when Ollama isn't at `http://127.0.0.1:11434`) and `shared_models` in
`config.toml`.

#### Starting Ollama

When models are shared (or the settings list Ollama's models) and nothing answers at
`ollama_url`, the app runs `ollama serve` itself, much as it starts local model servers:

- `ollama_autostart = true` (the default) turns this on; `false` leaves starting Ollama to you.
  *Settings* has a checkbox for it, and an Ollama row with its state (not installed, stopped,
  starting, running — started by the app or elsewhere), Start, Stop and Log.
- `ollama_path` names the `ollama` program. Empty, it is looked for on `PATH`, then in
  `%LOCALAPPDATA%\Programs\Ollama\ollama.exe` (Windows),
  `/Applications/Ollama.app/Contents/Resources/ollama` (macOS) or `/usr/local/bin/ollama` and
  `/usr/bin/ollama` (Linux). Not found, the settings say "Ollama isn't installed" — as
  information while no Ollama models are shared; local servers are not affected.
- It listens where `ollama_url` says (`OLLAMA_HOST` is set from it); an `ollama_url` of another
  computer is never started. It runs in a process group of its own, without a console window
  on Windows, and has 30 seconds to answer `/api/tags`.
- **The app stops only an Ollama it started** — politely, and after 15 seconds by ending its
  process tree — when the app, `agora-agent serve` (Ctrl+C included) or `agora-agent models`
  ends. An Ollama that already answered (the tray app, a service, one in a terminal) is used
  as it runs and never stopped.
- One the app started that ends by itself is started once more by the check of the next
  minute. Ending again within 5 minutes, it is given up: its models leave the list and the
  settings show why, until Start is pressed.
- Its output goes to `ollama.log` in the `logs` folder of the app's data folder (see
  [Settings and files](#settings-and-files)); errors quote its last lines.

### Local model servers

Servers that speak OpenAI's API for chat, speech, images or video (llama-server, a Python
server of a TTS, image or video model) can be run by the app itself: each is a
`[[local_servers]]` entry of `config.toml`, and the app starts it when its model is asked for
and stops it after it was idle (`idle_stop_minutes`, default 10; 0 never). `gpu_budget_gb` is
the GPU memory all of them may use at once: a model that doesn't fit stops idle servers, least
recently used first; if the others are working, the request waits (then fails with "computer
busy"). A server is never stopped in the middle of a request.

```toml
gpu_budget_gb = 60

[[local_servers]]
id = "qwen3-tts"
kind = "speech"                     # chat, speech, image or video
model = "qwen3-tts"                 # the name the server answers to
cwd = 'C:\work\local-ai\qwen3-tts'
command = '.venv\Scripts\python.exe'   # relative paths with a folder are taken from cwd
args = ["server.py", "--host", "127.0.0.1", "--port", "8081"]
base_url = "http://127.0.0.1:8081/v1"  # loopback only
health = "http://127.0.0.1:8081/health"  # answers 200 once the model is loaded
api_key_file = 'tts-api-key.txt'    # optional; added by the app, never sent to the server
gpu_gb = 6
idle_stop_minutes = 30
shared = true
# also: env = { … }, start_timeout_seconds (600), context_length (chat), concurrency (1), pinned
```

- Only commands of this file are run; the server names a model and a path, nothing else. An
  entry whose `base_url` or `health` isn't on 127.0.0.1/localhost is left out.
- Per kind only these paths are passed on (relative to `base_url`): chat `POST /chat/completions`;
  speech `POST /audio/speech`, `GET /audio/voices`; image `POST /images/generations`; video
  `POST /videos`, `GET /videos/{id}`, `GET /videos/{id}/content`.
- Stopping is polite first and kills the whole process tree after 15 seconds (the server runs
  in a process group of its own; on Windows `taskkill /T`). The app, `serve` and Ctrl+C stop
  every server they started. A server that already answers its `health` when it would be started
  is used as it runs and never stopped.
- Chat servers are announced to every server; speech, image and video ones only to a server
  whose policy names their kind in `shareKinds`.
- *Settings → Local model servers* shows their state, GPU memory and requests of the last hour,
  with Start, Stop, Pin, Log and Edit; the budget can be set there. *Add a server…* opens a form
  for a new entry (starting from llama-server, a Python server or a copy of an existing entry, on
  the next free port); Edit changes or removes one. Changing the port changes it in the addresses
  and the arguments. Saved entries take effect at once (a changed one that runs is restarted),
  no restart of the app needed; *Save and start* also loads the model to see that it works.

```bash
agora-agent servers              # list, with state (by their health) and GPU memory
agora-agent servers test qwen4   # start, wait for health, say how long it took, stop
agora-agent servers start qwen4  # start by hand, until Ctrl+C
agora-agent servers pin qwen4    # never idle-stop (unpin)
agora-agent share qwen4 qwen3-tts llama3.3:70b   # local servers (id or model) and Ollama models
```

The connection carries, besides Ollama's `llm` (chat only, also answered by local chat servers):
`model_request { request_id, model, method, path, headers, body | body_base64 }` and
`model_cancel { request_id }` from the server; `model_status { request_id, state }` (`queued`,
`starting`, `running`), `model_response_head { request_id, status, headers }`, binary frames
(one byte: the length of the request id, the id, then at most 256 KB of the answer) and
`model_response_end` or `model_error { request_id, message }` from the app. `models` entries
carry `kind` and `state` besides `contextWindow`.

## Without a window

`agora-agent` signs a computer in and runs the same tools, for build machines or for testing:

```bash
agora-agent login https://agora.example.com
agora-agent status
agora-agent ask --workspace ~/work/shop-api --yes "Run the tests and fix what fails"
agora-agent serve
agora-agent undo --workspace ~/work/shop-api    # put back the files the last answer changed
agora-agent ask --attach error.png "What does this dialog mean?"
agora-agent ask --project "Website relaunch" "Draft the launch mail"
agora-agent ask --workspace ~/work/shop-api "/review src/login.rs"   # a slash command
```

Without `--yes`, calls the policy wants confirmed are declined.

## Settings and files

| What | Where |
|---|---|
| Settings | `~/.config/agora-desktop/config.toml` (Linux), the platform's equivalent elsewhere |
| Sign-in token | the OS keychain; where there is none (e.g. WSL), `credentials` next to the settings, readable only by you |
| The automated browser's profile | `<data dir>/browser` |
| Logs | `<data dir>/logs/agora-desktop.log` |

`AGORA_DESKTOP_HOME` puts all of it in one folder (a second profile, tests). `AGORA_BROWSER`
names the browser's program, `AGORA_CDP` an already running DevTools endpoint, `AGORA_DOCKER` the
docker command.

## What it is built on

The window is [egui](https://github.com/emilk/egui), on the foundation of
[DbCraft](https://github.com/ortic/dbcraft): its theme, its icon set, its window start-up
(wgpu with an OpenGL fallback, X11 under WSLg) and its way of testing by rendering the real app
offscreen. Those parts are copied here, because DbCraft's widget crate also carries its database
drivers; a shared crate for both apps would be the next step.

Layout: `crates/agora-core` (no window: `api.rs` the server's API, `bridge.rs` the WebSocket,
`tools/` code, browser and MCP, `ollama.rs` shared models, `bin/agent.rs`), `crates/agora-desktop` (the app).

## Testing

```bash
cargo test                                             # unit tests and offscreen screenshots
AGORA_SCREENSHOTS=/tmp/shots cargo test -p agora-desktop   # … and keep the pictures
```

`cargo test -p agora-desktop -- --ignored live` drives the real app against a running Agora
whose model follows a script in the prompt; the test's comment says what it needs.

## Not there yet

- The SSH bridge runs commands; it doesn't copy files between a cloud environment and a host (only text, as a
  command's input) and forwards no ports.
- Plan mode and task lists, hooks, skills, notebooks

- Packages for other systems, an app icon, signed programs
- Editing and branching of earlier messages, the knowledge toggle (use the web app)
- Screenshots of pages for the model; the browser works on text
- Syntax highlighting in code blocks
- Running inside WSL was never tried on Windows: on Linux, a stand-in for `wsl.exe` showed that
  every docker call and connector start goes through it, and the code type-checks for Windows
  (`x86_64-pc-windows-gnu`). How `wsl.exe` behaves with a stopped distribution, with paths that
  have unusual characters, and with long-running `docker exec` streams is unverified
- Windows and macOS were compiled by CI at best: the app was developed and run on Linux

## Known weaknesses

Found in a review, not fixed yet:

- The browser is driven through a debugging port on localhost. Other programs on the computer,
  and on Docker Desktop a dev container with network access, can reach it and drive the browser
  outside the policy. Until this uses a pipe, don't grant code with network and the browser
  together to people who open untrusted projects.
- A project's `postCreateCommand` runs when its container is created, without asking, even when
  the policy says commands are confirmed.
- Sites are checked after a page has loaded, in the main tab only: redirects and new tabs can
  reach a blocked site for a moment, and the confirmation for a click names only the element's
  number.
- Turning container network off, or withdrawing a feature, doesn't stop a container or command
  that is already running; containers keep running after sign-out.
- A command's output is not bounded while it runs; signing out while the server is
  unreachable can hang.

## License

MIT or Apache-2.0, at your option.
