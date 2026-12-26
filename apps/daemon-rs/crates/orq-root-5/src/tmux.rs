//! Port of apps/daemon/src/tmux.ts
use indexmap::IndexMap;
use orq_api_5::api_pkg::terminal_stream::TERMINAL_SCROLLBACK_LINES;
use rt::{Regex, Result};
use std::sync::LazyLock;

/// Prefix for every orquester-owned tmux session (`orq-<uuid>`).
const TMUX_SESSION_PREFIX: &str = "orq-";

/// tmux's stderr when no server listens on the socket (not an error for a listing).
// boxes: exported so desktops in a box read their tmux's listings the same way.
pub static TMUX_NO_SERVER: LazyLock<&'static Regex> =
    LazyLock::new(|| rt::re!(r"no server running|error connecting to .*\((No such file or directory|Connection refused)\)", "i"));

/// Service sessions must stay outside `orq-`, which session reattachment reaps for orphans.
const SERVICE_SESSION_PREFIX: &str = "orqsvc-";

/// Derive the tmux session name from a session id.
// boxes: exported so box terminals name their in-box tmux sessions the same way.
pub fn tmux_name(id: &str) -> String {
    format!("{TMUX_SESSION_PREFIX}{id}")
}

/// A command (and its `;` separator) to put in front of a `new-session`: the history a pane keeps is fixed when the pane is created, from
/// the global `history-limit`, so it is set on the same tmux invocation, just before. A replay then holds as many lines as the client's
/// scrollback instead of tmux's default 2,000. Panes created earlier keep the limit they were created with.
// boxes: exported so box terminals size their in-box panes' history the same way.
pub fn history_limit_args() -> Vec<String> {
    ["set-option", "-g", "history-limit", &TERMINAL_SCROLLBACK_LINES.to_string(), ";"].map(str::to_owned).to_vec()
}

/// How much of a pane's history a capture takes. TS: `number | "all"`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureLines {
    #[default]
    All,
    /// The last N rows of the history above the current screen; 0 (or less): the current screen only.
    Last(i64),
}

/// [`capture_args`]'s and [`Tmux::capture_pane`]'s options. The default is the terminal replay: colors, full history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureOptions {
    /// Keep color escapes (`-e`).
    pub escapes: bool,
    pub lines: CaptureLines,
}
impl Default for CaptureOptions {
    fn default() -> Self {
        Self { escapes: true, lines: CaptureLines::All }
    }
}

/// Build the `capture-pane` argv. Pure (testable without tmux). `name` is the full `orq-<id>`.
// boxes: exported so box terminals capture their in-box panes with the same argv.
pub fn capture_args(name: &str, opts: CaptureOptions) -> Vec<String> {
    todo!()
}

/// True if a `tmux` binary is resolvable on PATH. The tmux-backed session manager is the persistence backend, but a stock macOS has no
/// tmux: there we fall back to a direct PTY backend.
pub fn tmux_available() -> bool {
    todo!()
}

/// Minimum tmux version the tmux backend needs (see [`tmux_version_ok`]).
const MIN_TMUX_MAJOR: i64 = 3;
const MIN_TMUX_MINOR: i64 = 2;

/// True if `tmux -V` reports >= 3.2, the floor the tmux backend requires: `new-session -e KEY=VAL` and `set-option -g window-size latest`
/// are both 3.2+. On an older tmux [`tmux_available`] is still true, but every create would fail on the unknown `-e` flag. Synchronous, to
/// keep the startup backend selection so; never fails (a missing or odd binary, or an unparseable `-V`, is "not OK": fall back).
pub fn tmux_version_ok() -> bool {
    todo!()
}

/// Whether local or remote `tmux -V` output reports the backend's minimum version.
pub fn tmux_version_output_ok(output: &str) -> bool {
    todo!()
}

/// The PATH a session's command should run with. The daemon's own PATH is intentionally narrow: under systemd it excludes the per-user bin
/// dirs modern dev tools install into (`~/.local/bin`, `~/.bun/bin`, `~/.cargo/bin`, `~/.deno/bin`, `~/go/bin`). Those are prepended
/// (deduped; they win) and the inherited PATH is kept as the tail.
///
/// A tmux pane inherits the environment of the CLIENT process that ran `tmux new-session` (here, the daemon), NOT the per-session
/// `-e KEY=VAL` vars, for PATH: so this goes into the new-session client's env, or, for the direct PTY backend, the child's.
pub fn session_path() -> String {
    todo!()
}

/// POSIX-compatible shell used to run shell-wrapped launch commands.
pub fn session_command_shell() -> Option<String> {
    todo!()
}

/// POSIX `env` binary used to force child env vars through persistent tmux servers.
pub fn session_env_command() -> Option<String> {
    todo!()
}

/// The daemon's environment with everything a user session must NOT inherit removed: tmux's own `$TMUX`/`$TMUX_PANE` (which would trip
/// tmux's nesting guard) and the daemon's `ORQUESTER_*` configuration, notably the web credentials loaded from the systemd
/// EnvironmentFile. Without this scrub every terminal or agent could read them out of its own environment. The daemon's own env is
/// untouched. `SHELL` names a usable shell even when the service account's is `nologin`.
pub fn session_env_base() -> IndexMap<String, String> {
    todo!()
}

/// [`Tmux::new_session`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewSessionOptions {
    pub id: String,
    pub cols: i64,
    pub rows: i64,
    pub cwd: String,
    /// Set in the session (`-e`); a value containing a newline is dropped, as tmux would refuse the whole launch.
    pub env: IndexMap<String, String>,
    pub bin: String,
    pub args: Vec<String>,
}

/// [`Tmux::new_service_session`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewServiceSessionOptions {
    /// Used verbatim; must start with `orqsvc-`.
    pub name: String,
    pub cwd: String,
    /// As in [`NewSessionOptions::env`].
    pub env: IndexMap<String, String>,
    pub bin: String,
    pub args: Vec<String>,
    /// Name of the first window (`-n`; also turns off tmux's automatic rename for it).
    pub window_name: Option<String>,
}

/// [`Tmux::new_service_window`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewServiceWindowOptions {
    /// The service session to open it in; must start with `orqsvc-`.
    pub session: String,
    /// `-n` turns off automatic renaming, so the name stays the caller's key.
    pub name: String,
    pub cwd: String,
    /// As in [`NewSessionOptions::env`].
    pub env: IndexMap<String, String>,
    pub bin: String,
    pub args: Vec<String>,
}

/// A size in cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalSize {
    pub cols: i64,
    pub rows: i64,
}

/// A window of a service session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceWindow {
    pub name: String,
    /// The pid of its (active) pane.
    pub pane_pid: i64,
}

/// Thin wrapper over a dedicated tmux server addressed by a fixed `-S <socket>`. Clones address the same server. All calls run tmux with an
/// args array (never a shell string) because session ids, cwds and env values originate from client input. A method that returns no
/// `Result` treats a failing tmux as "nothing there".
///
/// A caller whose tests fake tmux declares the calls it makes as a trait of its own (as the TS callers do) and implements it for this.
#[derive(Clone, Debug)]
pub struct Tmux {
    socket: String,
}
impl Tmux {
    pub fn new(socket: impl Into<String>) -> Self {
        Self { socket: socket.into() }
    }

    /// Create a detached session that runs `bin args…` inside tmux. The size seeds the pane; `window-size latest` (set once on the server)
    /// then lets the attaching client drive resizes.
    pub async fn new_session(&self, opts: NewSessionOptions) -> Result<()> {
        todo!()
    }

    /// The argv for a streaming attach PTY: `tmux -S <socket> attach -t orq-<id>`.
    pub fn attach_args(&self, id: &str) -> Vec<String> {
        vec!["-S".to_owned(), self.socket.clone(), "attach".to_owned(), "-t".to_owned(), tmux_name(id)]
    }

    /// Visible + scrollback text of a session's pane ("" if gone). The default options preserve the xterm replay path: colors, full
    /// history, and for a full-screen TUI the enter-alt-screen sequence in front of its visible grid. Agent reads pass `escapes: false`
    /// (plain text) and `lines` to bound the range.
    pub async fn capture_pane(&self, id: &str, opts: CaptureOptions) -> String {
        todo!()
    }

    /// True if a live session named `orq-<id>` exists on this server.
    pub async fn has_session(&self, id: &str) -> bool {
        todo!()
    }

    /// Ids (the `<id>` part of `orq-<id>`) of every live orquester session.
    pub async fn list_sessions(&self) -> Vec<String> {
        todo!()
    }

    /// Current window size of every live orquester session, by id: what reattaching restores when the on-disk record predates persisted
    /// sizes. (The height is the pane area, so reattaching at it leaves the pane at most a row shorter; the next resize corrects it.)
    pub async fn window_sizes(&self) -> IndexMap<String, TerminalSize> {
        todo!()
    }

    /// Pane pids of every live orquester session, by id (a session with split panes yields several). A tmux-backed session's command is a
    /// child of the tmux SERVER, not of the daemon, so these are the only roots a /proc walk can reach it from. Service sessions are left
    /// out, as in [`Self::list_sessions`].
    pub async fn pane_pids(&self) -> IndexMap<String, Vec<i64>> {
        todo!()
    }

    /// Pid of the tmux server on this socket, or `None` when none is running.
    pub async fn server_pid(&self) -> Option<i64> {
        todo!()
    }

    /// Terminal size of each client attached to session `orq-<id>` (none when it is gone).
    pub async fn client_sizes(&self, id: &str) -> Vec<TerminalSize> {
        todo!()
    }

    /// Make every session follow the most-recent attached client's size.
    pub async fn set_window_size_latest(&self) {
        todo!()
    }

    /// Unset any leftover secret vars (`prefix`; `ORQUESTER_` when `None`) from the tmux SERVER's global environment. It is captured from
    /// whichever client first started the server, and a new session COPIES it, so scrubbing the new-session client's env alone is not
    /// enough on a server that an older daemon started. Idempotent.
    pub async fn scrub_global_secrets(&self, prefix: Option<&str>) {
        todo!()
    }

    /// The value of `key` a new pane inherits from outside its session env: the server's GLOBAL environment, or, when no server is running
    /// yet, this client's env, which the starting new-session copies into the global one. (Measured on tmux 3.4: a pane gets global env +
    /// the session's `-e` vars, and PATH from the new-session client.) `None` when the variable is unset there.
    pub async fn inherited_env_value(&self, key: &str) -> Option<String> {
        todo!()
    }

    /// Kill a session (used to reap orphans / forget on close).
    pub async fn kill_session(&self, id: &str) {
        todo!()
    }

    /// Create a detached *service* session that runs `bin args…`. Unlike [`Self::new_session`] the name is the caller's, and it MUST live in
    /// the `orqsvc-` namespace (an error otherwise), so the reaper, which scans `orq-` names, never sees or kills it.
    pub async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        todo!()
    }

    /// Names of the live service sessions whose names start with `prefix`, which must itself be inside the `orqsvc-` namespace, so a caller
    /// reaping what this returns can never reach a user session. Empty when no server runs; any other failure is an error: a caller that
    /// reaps on "absent" must never read a broken tmux as an empty one.
    pub async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        todo!()
    }

    /// Open a detached window running `bin args…` in an existing service session.
    pub async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        todo!()
    }

    /// Every window of a service session. Empty when the session (or server) is gone; an error on any other failure.
    pub async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        todo!()
    }

    /// True if a live service session with this exact name exists on this server; false when it, or the server, does not. Any other failure
    /// is an error: a caller that acts on "gone" (the agent host supervisor moves a host's chats elsewhere) must never read a broken tmux
    /// as an absent one.
    pub async fn has_service_session(&self, name: &str) -> Result<bool> {
        todo!()
    }

    /// Kill a service session by its exact name.
    pub async fn kill_service_session(&self, name: &str) {
        todo!()
    }
}
