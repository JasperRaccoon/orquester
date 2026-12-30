<div align="center">

# 🎛️ Orquester

**Your personal, self-hosted cockpit for AI coding agents.**

Run Claude Code, Codex, Antigravity, Gemini CLI and friends in persistent terminals on your own machine or VPS —
then drive them from a desktop app, any browser, or your phone.

[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)
[![TypeScript](https://img.shields.io/badge/TypeScript-5.8-3178C6?logo=typescript&logoColor=white)](https://www.typescriptlang.org/)
[![Node 24](https://img.shields.io/badge/Node-24_LTS-339933?logo=node.js&logoColor=white)](https://nodejs.org/)
[![pnpm](https://img.shields.io/badge/pnpm-10-F69220?logo=pnpm&logoColor=white)](https://pnpm.io/)
[![Electron](https://img.shields.io/badge/Electron-44-47848F?logo=electron&logoColor=white)](https://www.electronjs.org/)
[![PWA](https://img.shields.io/badge/PWA-installable-5A0FC8?logo=pwa&logoColor=white)](#-mobile--pwa)

*A private, self-hosted Coder/Gitpod — local-first, agent-native.*

</div>

---

## Why Orquester?

Coding agents are long-running, chatty processes that want your attention at unpredictable times. Orquester turns them into **sessions you can walk away from**:

- 🔄 **Sessions that never die** — every terminal lives in a daemon-owned, tmux-backed PTY. Close the tab, reload the browser, restart the daemon, switch from desktop to phone: the agent keeps working and the scrollback is intact.
- 🧑‍✈️ **A multi-agent cockpit** — grid view puts several agents, a shell, a git panel and a live browser side by side, each cell resizable.
- 📱 **Your phone is a first-class client** — installable PWA with a terminal key bar, file attach, drag-scroll through agent TUIs, and a web push when an agent needs you.
- 🔔 **End-to-end attention signalling** — agent hooks report *working / waiting / finished* → pulsing tab status dots → push notification on your phone.
- 🖱️ **Design Mode** — a real server-side Chromium streamed into a tab. Click any element of your running app and send its selector, React component chain, computed styles and a screenshot straight into an agent's prompt.

---

## ✨ Feature tour

### 🖥️ Terminals & sessions
- Real PTYs (node-pty) streamed over one multiplexed WebSocket — no per-terminal connection cap, instant reconnect with clean scrollback replay.
- Tabs with drag-reorder, inline rename, per-tab status lights (working / waiting / idle / finished / bell) and account & model badges.
- Drag & drop or paste files/screenshots into a terminal — they upload server-side and their paths are injected into the agent prompt.
- Bracketed multi-line pastes, Shift+Enter for newlines in agent prompts, selection-aware copy shortcuts that don't break Ctrl+C.
- Grid view: every open tab visible at once with drag-resizable rows/columns, persisted per project.

### 🤖 Agent registry & accounts
- One-click install/update for supported agents, with live version detection and enable-on-detect for everything else on your PATH.
- Multiple managed Claude/Codex/Grok accounts — run different tabs under different subscriptions, with a default per agent.
- Usage widget: rolling 5-hour and weekly quota gauges, reset countdowns, token counts and cost per day/model for Claude Code & Codex.
- **Grok**: install xAI's **Grok Build** agent in one click, and link your Grok account with a device-code flow as a managed account — no API key, tokens stay on the host — with its weekly credit pool in the usage widget.
- **Agent config** (Settings): manage each agent's own global MCP servers, skills, plugins, marketplaces, hooks, slash commands and instruction file for Claude Code, Codex, Grok and OpenCode — add (write, import from Git, upload, or copy from another agent), edit, switch on/off and delete, without asking a session to edit config files. Writes go to the CLIs' native files and reach every managed account; secret env values never leave the host.

### 🎙️ Voice dictation

- Click the microphone in an agent chat or press **Ctrl/Cmd+Shift+D**. Confirm the destination and model download once, then start dictating. Tap the shortcut to toggle or hold it to talk. Stop to insert at the cursor, **Esc** to discard, or **Send** to finish transcription and submit. Each recording lasts up to half an hour. You can change chat, tab or project while it records or transcribes: the text goes to the message of the chat it was started in, and a reload picks up what was cut short.
- Drop, paste or pick an audio file (a WhatsApp voice note, an MP3) and choose **Transcribe** or **Attach as file**; **Settings → Voice** can make that choice for you.
- **Settings → Voice** lets you test your microphone locally, pick a language or use automatic detection, add dictionary entries and choose a model. Nemotron Streaming 3.5 gives live previews. Whisper Large v3 Turbo favors accuracy and Whisper Small needs less disk space. All three support English and Spanish.
- **Echo cancellation** is off by default. Some browsers cut out parts of your speech when music plays in another tab, even with headphones. Turn it on in **Settings → Voice** if your microphone picks up sound from your speakers.
- The connected Orquester daemon downloads the selected model and Silero from Hugging Face and verifies their checksums. Audio travels over the authenticated connection and stays in the server's memory; the browser keeps its own copy of a recording only until the text arrives or you discard it. A failed transcription can be retried from the same chat until dismissed. The model unloads after five idle minutes. Web recording requires HTTPS or localhost and [microphone access through your proxy](deploy/README.md#voice-dictation).
- The audio processing and voice capture code adapt [T3 Code](https://github.com/pingdotgg/t3code) under its [MIT license](LICENSE-T3Code).

### 🧩 Agent Profiles
Every skill, MCP server, plugin, hook and instruction an agent loads costs context in every chat. **Agent Profiles** are Orquester-owned kits for one kind of work ("Developer", "Editor", "Research"): a chat started with a profile loads **only** that profile's items, on Claude Code, Codex, Grok and OpenCode alike.

- **Global vs profile** — a chat without a profile is *Global* and behaves exactly as before: the agent's own setup, edited in Settings → Agent config. A profile chat gets none of it: only the profile's instructions, skills, MCP servers, plugins, hooks and commands for that agent, plus what every chat keeps — the project's own files (`AGENTS.md`/`CLAUDE.md`, `.mcp.json`, `.claude/skills`, `.agents/skills`, …), runtime settings carried over from Global (model, approval and permission policy, env), the agent's built-in tools, the chat's account and login, Orquester's in-chat tools, and shared history (resume and fork work as in Global).
- **Library** — the right rail's *Agent Profiles* section: create, edit, duplicate, export/import and delete profiles; add items by hand, *Import from Global*, from Git / .zip / .md, or copy them from another profile. Each item has an agent scope ("all agents", "Claude only"); plugins and hooks belong to one agent. A per-agent readiness line shows when a profile is being prepared or failed to prepare. MCP secret values stay on the host and never leave it in exports.
- **Composer chip** — next to the account chip, showing the profile or "Global". The choice is remembered per agent (and per daemon) for new chats; a remembered profile the daemon no longer has is forgotten — with a notice when a launch hits it, never a silent Global launch — and picking Global always clears it. Picking another profile in a running chat restarts the agent with it and keeps the conversation (only while the agent is idle). New tabs, resumed conversations, forks and account switches carry the profile too.
- **Automation** — the MCP endpoint's `create_session` and `fork_session` take an optional `profile` (an id or a name; a fork keeps the original's unless told otherwise, `null`/`"global"` for Global), `get_session` and `list_sessions` report each chat's profile, and `list_agents` lists the profiles with their per-agent readiness. Workflow agent blocks have a profile picker (absent = Global). These launches are unattended: a profile that is missing, deleted or not ready **fails the call or the block with the reason** instead of falling back to Global. Deleting a profile lists the workflows whose agent blocks use it and asks before going ahead. Details: [`docs/orquester-mcp.md`](docs/orquester-mcp.md) (`create_session`, `ProfileView`, workflows).
- **What happens behind it** — Orquester prepares agent-native files per profile in the background (Codex: one home per account and profile, seeded so the first chat starts instantly) and checks the profile again before every agent start, so an edit applies at the chat's next restart. A profile that cannot be prepared **fails the launch with the reason**; it never silently runs as Global. Deleting a profile switches its open chats to Global at their next start, with a notice in the chat; chats started unattended (by automation) fail instead.
- **Per agent** — *Claude* keeps the account's config dir and loads the kit through launch options (the profile's skills and commands as a generated plugin, globally installed plugins switched off); *Codex* runs in its own prepared `CODEX_HOME` linked to the account's login and history, with `~/.agents/skills` switched off per thread; *Grok* runs in a prepared `GROK_HOME` using the account's login in place, with Claude-installed plugins denied by name; *OpenCode* runs on its own `opencode serve` per project and profile version.
- **Known limits** — Claude and Grok may keep the previous profile's instructions after a switch until the conversation is compacted. OpenCode profile chats lose a repo's `CLAUDE.md` fallback (repos with `AGENTS.md` are unaffected) and still read `~/.opencode`; OpenCode npm plugins cannot be added. OpenCode has no hook items (use a plugin). Profiles control context, not access: an MCP server in a profile has the same machine access as anywhere else.

### 🌐 Browser tabs (Design Mode)
- Per-project headless Chromium, screencast into a tab with full keyboard/mouse/touch forwarding and desktop ⇄ mobile viewport toggle.
- Element picker: batch up clicks on your running app, add a comment and an intent (fix / change / question), and deliver a formatted "Design Feedback" block — screenshots included — into any agent session.
- **Embedded Chrome DevTools**: the browser's own version-matched DevTools frontend, proxied by the daemon, docked in a resizable split.
- Dev-server URL sniffing: Vite/Next/CRA banners in your terminals become one-click browser suggestions.

### 🪟 Desktop tabs (Linux GUI apps)
- Run Linux GUI apps on the server in a tab: a virtual X display (TigerVNC + Openbox) streamed with noVNC, with keyboard, mouse and touch, and several apps sharing one display with a window bar to switch between them.
- Sound: PulseAudio → Opus over its own WebSocket, decoded with WebCodecs (WASM fallback for older Safari).
- Apps survive daemon restarts and redeploys in their own tmux session; the MCP can open desktops and launch apps too.

### 📁 Files, git & todos
- File browser + CodeMirror 6 editor with language auto-detect, fuzzy filename search and ripgrep-style content search (regex, globs, whole-word) that skip gitignored files unless the search toggle includes them.
- Rich previews: images, PDF, audio/video, sandboxed HTML, ZIP/RAR/7z/tar listings, and a virtualized sortable **Parquet viewer**.
- Upload files or whole folders (with conflict resolution), download any file, or download a folder as a server-zipped archive.
- GitHub-Desktop-style git tab: stage/unstage, diffs, suggested commit messages, branch switcher, ahead/behind counts, fetch/pull/push, paged history.
- Notion-style todo lists scoped to a project or workspace, synced through the daemon to every client.

### 🔑 Git hosting identities
- Connect multiple GitHub, Bitbucket Cloud and Bitbucket Server/Data Center accounts; each workspace commits and pushes as its own identity via server-generated SSH keys (uploaded to the provider for you) and git `includeIf`.
- Tokens enable repo listing/creation, cloning from a picker or a pasted URL, and CLI auth inside that workspace's terminals — they never cross the wire and never appear on a command line.
- Self-hosted Bitbucket is first class: custom CA bundle, context paths, `links.clone`-driven URLs, and a manual key-paste fallback when the instance won't accept key uploads over its API.

### 📱 Mobile & PWA
- **Unsent messages follow you**: a chat's draft — text, quotes and uploaded files — is the same on every device connected to the server. Start it on the computer, finish it on the phone.
- Installable PWA with offline app shell, visual-viewport-aware layout (nothing hides under the soft keyboard), and instant wake-from-sleep reconnect.
- Mobile key bar (Esc / Tab / ⌃C / ⌃D / arrows / ↵), font sizing, file attach, and one-finger scroll that works inside full-screen agent TUIs.
- Web Push (VAPID) when an agent needs input or finishes — debounced, per-session, with a test button.

### 🔌 MCP server built in
The daemon exposes a Streamable-HTTP **MCP endpoint** (`POST /mcp`, on the authenticated remote transport) so *other* agents can drive your agent chat sessions the way you do in the GUI: open, resume and configure Claude Code, Codex, Antigravity, OpenCode and Grok sessions, send messages with attachments and get the reply back, answer questions and approvals, read transcripts and diffs, wait for a session to need attention, and check usage and cost — plus shared todos and saved prompts, sandboxed file and git reads, automated workflows, desktop tabs, Agent Profiles, and each agent CLI's global config (MCP servers, skills, plugins, hooks, commands, instruction file). The same tool catalog serves the agents chatting *inside* Orquester (their own `orquester` server), where every tool is Read, Act or Admin and Admin changes wait for your approval card; Orquester keeps this full-trust endpoint out of those chats. Setup and the tool reference: [`docs/orquester-mcp.md`](docs/orquester-mcp.md); the in-chat side: [`apps/daemon/src/session-tools/README.md`](apps/daemon/src/session-tools/README.md).

### 🧩 Embeddable chat
Every Orquester serves its agent-chat GUI as a web component other apps load at runtime (`<orquester-agent-chat>`, public under `/embed/`): the host's backend relays a chat's frames and the element renders them exactly as Orquester does, themable through `--orq-*` CSS variables, with no Orquester credentials in the browser. Contract: [`docs/embed-agent-chat.md`](docs/embed-agent-chat.md).

---

## 🧰 What can it launch?

| Category | Entries |
|---|---|
| **Agents** | Claude Code · Codex · Antigravity CLI · Gemini CLI · DeepSeek · OpenCode · Grok Build |
| **Shells** | Bash · Zsh · Fish · Nushell · PowerShell · cmd · sh |
| **File explorers** | Nautilus · Dolphin · Thunar · Nemo · PCManFM · Caja · Explorer · system fallback |
| **Browsers** | Chrome · Chromium · Brave · Edge · Vivaldi · Firefox · system fallback |

Install supported agents from **Settings → Harnesses**. Claude Code and Antigravity use their official installers. Orquester also detects executables on PATH.

### Google Antigravity

1. Install Antigravity CLI (`agy` 1.5.1 or later) on the daemon host.
2. In a terminal as the daemon user, run `agy acp --gemini-dir .gemini-orquester --login`. Complete Google's sign-in and enter any return code only in the CLI.
3. In **Settings → Harnesses → Antigravity**, check sign-in and load the models. Open **+ → Antigravity** in a local project. Tool requests need approval by default.

Orquester launches Google's unmodified [ACP server](https://antigravity.google/docs/ide/extensions/acp/) for each chat. The CLI manages its own login, with a dedicated Gemini directory under the host user's home. Automatic checks use `session/list`. An explicit model refresh opens a temporary session in an empty directory to discover model and thinking-level options without sending a prompt.

Antigravity uses the host's System login in Global chats. Managed account switching, Agent Profiles, boxes and conversation rewind are unavailable. Keep a personal subscription for one user. See [Google's Antigravity terms](https://antigravity.google/terms/).

---

## 🏗️ Architecture

One **daemon owns everything** — PTYs, files, git, browsers, push. Clients are thin views over the same wire protocol.

```mermaid
flowchart LR
    subgraph clients [Thin clients]
        D[🖥️ Electron desktop]
        W[🌍 Web SPA / PWA]
        M[📱 Phone]
        A[🤖 External agents via MCP]
    end

    subgraph daemon [Orquester daemon — Fastify + tsx]
        S[Sessions & PTYs]
        R[Agent registry]
        F[Files · Git · Todos]
        B[Headless Chromium + DevTools proxy]
        P[Web Push]
    end

    T[tmux server<br/>sessions survive restarts]

    D -- unix socket --> daemon
    W -- HTTPS + WS<br/>via Caddy --> daemon
    M -- PWA + Push --> daemon
    A -- /mcp --> daemon
    S --> T
```

- **Two transports, one server**: an always-on Unix socket (desktop, trusted) and an opt-in, hot-reloadable HTTP transport (remote web, bearer-auth) — flip remote access on/off without touching running sessions.
- **tmux-backed persistence**: commands live in a dedicated tmux server, so a daemon restart or redeploy reattaches to every running agent. Falls back to direct node-pty where tmux < 3.2 (stock macOS) — sessions then don't survive restarts.
- **State is plain JSON** under one appdir (`~/.orquester` by default); the one SQLite file, the agent host's thread index, is a disposable cache rebuilt from the chat logs.
- **External agents over MCP**: `POST /mcp` (remote transport only) drives chat sessions as an in-process client of the daemon's own REST API — the same routes and gates the GUI uses, no terminal keystrokes. One tool catalog (`apps/daemon/src/mcp/catalog/`) serves it and the in-chat `orquester` server the agent host gives every chat (`apps/daemon/src/session-tools/`), with tiers and approval cards on the chat side (every chat gets every tool; there are no per-chat tool switches). See [`docs/orquester-mcp.md`](docs/orquester-mcp.md).

### Monorepo layout

| Package | Role |
|---|---|
| `apps/daemon` | The core: Fastify HTTP/WS + Unix-socket server owning sessions, registry, accounts, files, browsers, push, MCP |
| `apps/daemon-rs` | The Rust port of `apps/daemon`, which deployed hosts and the packaged desktop app run |
| `apps/desktop` | Electron shell that runs its own daemon |
| `apps/web` | Vite SPA — thin remote client + PWA |
| `packages/ui` | Shared React UI (zustand, xterm.js, CodeMirror) used by both clients |
| `packages/api` | Pure TypeScript wire contracts |
| `packages/config` | Appdir layout, defaults, zod schemas |
| `packages/registry` | Static catalog of launchable shells/agents/IDEs/explorers/browsers |

Packages import each other's TypeScript **source** directly, and `apps/daemon` runs via `tsx` without a build step. Deployed hosts and the packaged desktop app run its Rust port, [`apps/daemon-rs`](apps/daemon-rs/README.md), compiled by GitHub for each push to `main` (or by the deploy, when there is no such build) and by the desktop build.

---

## 🚀 Getting started

**Prerequisites:** Node 24 LTS · pnpm 10 · tmux ≥ 3.2 (optional but strongly recommended — it's what makes sessions survive restarts).

```sh
git clone git@github.com:JasperRaccoon/orquester.git
cd orquester
pnpm install          # postinstall fixes node-pty's exec bit

# Option A — desktop app (Electron + its own daemon), sandboxed in ./.stage
pnpm dev

# Option B — daemon + web client
pnpm dev:daemon       # daemon on 127.0.0.1:47831, sandboxed in ./.stage
pnpm dev:web          # Vite SPA on http://127.0.0.1:5173
```

The `dev` scripts run against `./.stage`, a committed sandbox appdir, so experiments never touch your real `~/.orquester` (the stage login password is `123456` — dev sandbox only, never used in production). Use `pnpm dev:bare` / `pnpm dev:daemon:bare` to run against the real appdir.

| Script | What it does |
|---|---|
| `pnpm dev` | Desktop app with the TypeScript daemon (or a built Rust one: `ORQUESTER_DAEMON_BIN=<path>`), staged |
| `pnpm dev:daemon` | Daemon only, `tsx watch`, staged |
| `pnpm dev:web` | Web SPA pointed at the local daemon |
| `pnpm build` | Builds the web SPA and packages the desktop app for this machine (Linux AppImage or macOS dmg), with the Rust daemon inside: needs [Rust](https://rustup.rs) and a C compiler |
| `pnpm check:changed` | Typecheck and tests for what you changed — **the pre-commit gate** |
| `pnpm check`, `pnpm test` | Typecheck and tests across the monorepo: CI runs them on every pull request and push to `main`, not you |

---

## ☁️ Self-hosting on a VPS

Orquester ships a complete single-command deployment story for Ubuntu:

```sh
cp deploy/targets.conf.example deploy/targets.conf   # define your host(s)
./deploy.sh provision myvps    # fresh VPS → running daemon behind Caddy + TLS + ufw
./deploy.sh deploy all         # routine updates: fetch, install, build, restart, smoke test
./deploy.sh verify all         # health, service state, live bundle hash
./deploy.sh rollback myvps <sha>
./deploy.sh rotate-password myvps
```

What you get on the box:

- **The Rust daemon**, downloaded or compiled for each release before the switch. One line in `daemon.env` runs the TypeScript daemon instead, on the same data.
- **systemd-hardened daemon** (`ProtectSystem=strict`, unprivileged user, read-only code in `/opt`) with `KillMode=process` — restarts and redeploys leave the tmux server and all your agent sessions running.
- **Caddy** as the only public face: automatic Let's Encrypt TLS, HSTS, strict CSP, WebSocket upgrades; the daemon itself stays on loopback and `ufw` allows only 22 + 443.
- **Post-deploy browser smoke test** that loads the deployed SPA headlessly — with clean *and* legacy localStorage fixtures — and fails the deploy on any page error.
- **One-click self-update**: the daemon checks hourly whether it is behind its repository's `main` on GitHub; the UI says so and updates the server from Settings → General (same cycle as `./deploy.sh deploy`, run by a root systemd unit), then reloads.
- **Automatic revert**: a release that does not report healthy within 10 minutes after its restart is switched back to the previous one (restarted, health-checked), and the deploy still fails loudly. The running version and commit are in the deploy output and the authenticated `GET /api/info`.

See [`deploy/`](deploy/) and `AGENTS.md` for the full reference.

---

## 🔐 Security model

Single-user by design, and honest about it:

- **Revocable sessions, not a password-equivalent bearer.** Signing in exchanges the password (sent once, bcrypt-checked on the daemon) for a random session token; the daemon stores only its SHA-256 digest, and the client stores only the token. Each device and each named API token is listed in Settings → Server and can be revoked on its own; device sessions lapse after 30 idle days, and a password change signs every device out. Bearers are compared in constant time with one identical 401 for every failure mode.
- **Escalating per-IP login throttle** behind Caddy's forwarded IP — every wrong password counts, one check per IP at a time — on top of whatever fail2ban you run.
- **Secrets stay home**: SSH private keys, git-hosting tokens (GitHub PATs, Bitbucket API tokens) and the VAPID push key are 0600 on disk and never returned by any API; `?token=` credentials are redacted from logs; daemon env vars are stripped from session environments.
- **Sandboxed filesystem API**: every path is realpath-checked against the workspaces root — no traversal, no symlink escapes; folder zips store symlinks instead of following them.
- **Transport asymmetry**: daemon config writes and shutdown are Unix-socket-only; the MCP endpoint and DevTools proxy exist only on the authenticated remote transport.

---

## 📄 License

[MIT](LICENSE) © 2026 JasperDev

<div align="center">
<sub>Made by JasperDev - Forked from Sammwy's orquester</sub>
</div>
