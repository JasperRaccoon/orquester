//! Port of apps/daemon/src/tmux.ts
use indexmap::IndexMap;
use orq_api_5::api_pkg::terminal_stream::TERMINAL_SCROLLBACK_LINES;
use rt::fs::{constants, sync};
use rt::process::{ExecException, ExecFileOptions, SpawnSyncOptions};
use rt::{Env, Error, Regex, Result, path, re, str16};
use std::sync::LazyLock;

/// Prefix for every orquester-owned tmux session (`orq-<uuid>`).
const TMUX_SESSION_PREFIX: &str = "orq-";

/// tmux's stderr when no server listens on the socket (not an error for a listing).
// boxes: exported so desktops in a box read their tmux's listings the same way.
pub static TMUX_NO_SERVER: LazyLock<&'static Regex> =
    LazyLock::new(|| re!(r"no server running|error connecting to .*\((No such file or directory|Connection refused)\)", "i"));

/// Service sessions must stay outside `orq-`, which session reattachment reaps for orphans.
const SERVICE_SESSION_PREFIX: &str = "orqsvc-";

/// Fails unless `name` is inside the service namespace (see [`SERVICE_SESSION_PREFIX`]).
fn assert_service_name(name: &str) -> Result<()> {
    if !name.starts_with(SERVICE_SESSION_PREFIX) {
        return Err(Error::new(format!("service session name must start with \"{SERVICE_SESSION_PREFIX}\" (got \"{name}\")")));
    }
    Ok(())
}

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
    let start = match opts.lines {
        CaptureLines::All => "-".to_owned(),
        CaptureLines::Last(lines) => (-lines.max(0)).to_string(), // "0" | "-N"
    };
    let mut args = owned(&["capture-pane", "-p", "-J", "-S", &start, "-t", name]);
    if opts.escapes {
        args.insert(2, "-e".to_owned()); // colors only when asked
    }
    args
}

/// True if a `tmux` binary is resolvable on PATH. The tmux-backed session manager is the persistence backend, but a stock macOS has no
/// tmux: there we fall back to a direct PTY backend.
pub fn tmux_available() -> bool {
    path_dirs().iter().map(|dir| path::join(&[dir, "tmux"])).any(|candidate| path::is_absolute(&candidate) && executable(&candidate))
}

/// Minimum tmux version the tmux backend needs (see [`tmux_version_ok`]).
const MIN_TMUX_MAJOR: i64 = 3;
const MIN_TMUX_MINOR: i64 = 2;

/// True if `tmux -V` reports >= 3.2, the floor the tmux backend requires: `new-session -e KEY=VAL` and `set-option -g window-size latest`
/// are both 3.2+. On an older tmux [`tmux_available`] is still true, but every create would fail on the unknown `-e` flag. Synchronous, to
/// keep the startup backend selection so; never fails (a missing or odd binary, or an unparseable `-V`, is "not OK": fall back).
pub fn tmux_version_ok() -> bool {
    rt::process::exec_file_sync("tmux", &["-V"], SpawnSyncOptions::default()).is_ok_and(|output| tmux_version_output_ok(&output))
}

/// Whether local or remote `tmux -V` output reports the backend's minimum version.
pub fn tmux_version_output_ok(output: &str) -> bool {
    let Some(found) = re!(r"(\d+)\.(\d+)").exec(output) else {
        return false;
    };
    let major = rt::num::number(found.str(1)) as i64;
    let minor = rt::num::number(found.str(2)) as i64;
    major > MIN_TMUX_MAJOR || (major == MIN_TMUX_MAJOR && minor >= MIN_TMUX_MINOR)
}

/// The PATH a session's command should run with. The daemon's own PATH is intentionally narrow: under systemd it excludes the per-user bin
/// dirs modern dev tools install into (`~/.local/bin`, `~/.bun/bin`, `~/.cargo/bin`, `~/.deno/bin`, `~/go/bin`). Those are prepended
/// (deduped; they win) and the inherited PATH is kept as the tail.
///
/// A tmux pane inherits the environment of the CLIENT process that ran `tmux new-session` (here, the daemon), NOT the per-session
/// `-e KEY=VAL` vars, for PATH: so this goes into the new-session client's env, or, for the direct PTY backend, the child's.
pub fn session_path() -> String {
    let home = rt::os::homedir();
    let extras = [&[".local", "bin"][..], &[".bun", "bin"], &[".cargo", "bin"], &[".deno", "bin"], &["go", "bin"]]
        .map(|dirs| dirs.iter().fold(home.clone(), |at, dir| path::join(&[&at, dir])));
    let inherited = path_dirs();
    let mut dirs: Vec<String> = extras.into_iter().filter(|dir| !inherited.contains(dir)).collect();
    dirs.extend(inherited);
    dirs.join(&path::DELIMITER.to_string())
}

/// `$PATH`'s entries, without the empty ones.
fn path_dirs() -> Vec<String> {
    rt::env::get("PATH").unwrap_or_default().split(path::DELIMITER).filter(|dir| !dir.is_empty()).map(str::to_owned).collect()
}

const NON_INTERACTIVE_SHELLS: [&str; 2] = ["false", "nologin"];

fn executable(path: &str) -> bool {
    sync::access(path, constants::X_OK).is_ok()
}

fn usable_shell(path: &str) -> bool {
    !path.is_empty() && path::is_absolute(path) && !NON_INTERACTIVE_SHELLS.contains(&path::basename(path).as_str()) && executable(path)
}

/// The daemon often runs as a locked-down service user whose account shell is `/usr/sbin/nologin`. That is right for login security, but
/// child TUIs such as opencode consult `$SHELL` when spawning subprocesses, and nologin makes the session exit at once: advertise a real
/// shell inside Orquester-managed PTYs.
fn session_shell() -> Option<String> {
    if let Some(shell) = rt::env::get("SHELL").filter(|shell| usable_shell(shell)) {
        return Some(shell);
    }
    first_of(&["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/usr/bin/zsh", "/bin/sh", "/usr/bin/sh"], usable_shell)
}

fn first_of(candidates: &[&str], usable: fn(&str) -> bool) -> Option<String> {
    candidates.iter().find(|candidate| usable(candidate)).map(|&candidate| candidate.to_owned())
}

fn owned(args: &[&str]) -> Vec<String> {
    args.iter().map(|&arg| arg.to_owned()).collect()
}

/// POSIX-compatible shell used to run shell-wrapped launch commands.
pub fn session_command_shell() -> Option<String> {
    first_of(&["/bin/bash", "/usr/bin/bash", "/bin/sh", "/usr/bin/sh"], usable_shell)
}

/// POSIX `env` binary used to force child env vars through persistent tmux servers.
pub fn session_env_command() -> Option<String> {
    first_of(&["/usr/bin/env", "/bin/env"], executable)
}

/// The daemon's environment with everything a user session must NOT inherit removed: tmux's own `$TMUX`/`$TMUX_PANE` (which would trip
/// tmux's nesting guard) and the daemon's `ORQUESTER_*` configuration, notably the web credentials loaded from the systemd
/// EnvironmentFile. Without this scrub every terminal or agent could read them out of its own environment. The daemon's own env is
/// untouched. `SHELL` names a usable shell even when the service account's is `nologin`.
pub fn session_env_base() -> IndexMap<String, String> {
    let mut env: IndexMap<String, String> =
        rt::env::all().into_iter().filter(|(key, _)| key != "TMUX" && key != "TMUX_PANE" && !key.starts_with("ORQUESTER_")).collect();
    if let Some(shell) = session_shell() {
        env.insert("SHELL".to_owned(), shell);
    }
    env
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

/// What a finished tmux command answered.
#[derive(Default)]
struct ExecResult {
    code: i64,
    stdout: String,
    stderr: String,
}

/// `-e KEY=VAL` for each variable. tmux rejects a value containing a newline and would fail the whole launch: those are dropped.
fn env_args(env: &IndexMap<String, String>) -> Vec<String> {
    env.iter().filter(|(_, value)| !value.contains('\n')).flat_map(|(key, value)| ["-e".to_owned(), format!("{key}={value}")]).collect()
}

fn failure(what: &str, result: &ExecResult) -> Error {
    Error::new(format!("tmux {what} failed ({}): {}", result.code, str16::trim(&result.stderr)))
}

/// `Number(text)` of a word that may be missing.
fn number(text: Option<&str>) -> f64 {
    text.map_or(f64::NAN, rt::num::number)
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

    /// Runs `tmux -S <socket> <args…>` and answers its exit code. An error only for arguments that cannot be passed at all (a NUL byte).
    ///
    /// [`session_env_base`] strips `$TMUX`/`$TMUX_PANE` (tmux's nesting guard, when the daemon runs inside a pane) and the daemon's
    /// `ORQUESTER_*` secrets: the new-session client's env is what a pane inherits.
    async fn run(&self, args: Vec<String>, env_override: Env) -> Result<ExecResult> {
        let mut env = session_env_base();
        env.extend(env_override);
        let args: Vec<String> = ["-S".to_owned(), self.socket.clone()].into_iter().chain(args).collect();
        let running = rt::process::exec_file("tmux", &args, ExecFileOptions { max_buffer: Some(16 * 1024 * 1024), env: Some(env), ..Default::default() });
        let started = running.child.is_some();
        match running.await {
            Ok(output) => Ok(ExecResult { code: 0, stdout: output.stdout, stderr: output.stderr }),
            Err(error) if !started => Err(error),
            Err(error) => Ok(match error.downcast_ref::<ExecException>() {
                Some(failed) => ExecResult { code: failed.exit_code.unwrap_or(1), stdout: failed.stdout.clone(), stderr: failed.stderr.clone() },
                None => ExecResult { code: 1, ..Default::default() },
            }),
        }
    }

    /// [`Self::run`] with nothing added to the env, for a caller without a `Result`: what cannot run at all failed.
    async fn control(&self, args: &[&str]) -> ExecResult {
        self.run(owned(args), Env::default()).await.unwrap_or(ExecResult { code: 1, ..Default::default() })
    }

    /// [`Self::run`] for a client whose command runs in a new pane. The pane inherits THIS client's PATH, not the one of the `-e` vars, so
    /// the session PATH is set here to expose user-local tools. `what` names the command in the error.
    async fn launch(&self, what: &str, args: Vec<String>) -> Result<()> {
        let result = self.run(args, Env::from([("PATH".to_owned(), session_path())])).await?;
        if result.code != 0 {
            return Err(failure(what, &result));
        }
        Ok(())
    }

    /// Create a detached session that runs `bin args…` inside tmux. The size seeds the pane; `window-size latest` (set once on the server)
    /// then lets the attaching client drive resizes.
    pub async fn new_session(&self, opts: NewSessionOptions) -> Result<()> {
        let mut args = history_limit_args();
        args.extend(owned(&["new-session", "-d", "-s", &tmux_name(&opts.id), "-x", &opts.cols.to_string(), "-y", &opts.rows.to_string(), "-c", &opts.cwd]));
        args.extend(env_args(&opts.env));
        args.extend(["--".to_owned(), opts.bin]);
        args.extend(opts.args);
        self.launch("new-session", args).await
    }

    /// The argv for a streaming attach PTY: `tmux -S <socket> attach -t orq-<id>`.
    pub fn attach_args(&self, id: &str) -> Vec<String> {
        vec!["-S".to_owned(), self.socket.clone(), "attach".to_owned(), "-t".to_owned(), tmux_name(id)]
    }

    /// Visible + scrollback text of a session's pane ("" if gone). The default options preserve the xterm replay path: colors, full
    /// history, and for a full-screen TUI the enter-alt-screen sequence in front of its visible grid. Agent reads pass `escapes: false`
    /// (plain text) and `lines` to bound the range.
    pub async fn capture_pane(&self, id: &str, opts: CaptureOptions) -> String {
        // A full-screen TUI runs in the terminal's ALTERNATE screen. capture-pane records the cells but not the DEC private mode that put the
        // pane there: replayed verbatim they land in a (re)connecting client's NORMAL buffer, and every later redraw paints into a buffer that
        // does not match the snapshot. So the enter-alt-screen sequence goes in front, and the visible grid is captured as it is: no -J (it
        // would merge full-width rows) and no -S (the alt screen has no scrollback). Only for the colored replay path: agent reads want plain
        // text.
        if opts.escapes {
            let alt = str16::trim(&self.control(&["display-message", "-p", "-t", &tmux_name(id), "#{alternate_on}"]).await.stdout) == "1";
            if alt {
                let result = self.control(&["capture-pane", "-p", "-e", "-t", &tmux_name(id)]).await;
                // ESC[?1049h enters (and clears) the alt screen, ESC[H homes the cursor. Always sent, even with an empty capture, so the live
                // redraws that follow land in the right buffer.
                return format!("\x1b[?1049h\x1b[H{}", if result.code == 0 { &result.stdout } else { "" });
            }
        }
        let args = capture_args(&tmux_name(id), opts);
        let result = self.run(args, Env::default()).await.unwrap_or(ExecResult { code: 1, ..Default::default() });
        if result.code == 0 { result.stdout } else { String::new() }
    }

    /// True if a live session named `orq-<id>` exists on this server.
    pub async fn has_session(&self, id: &str) -> bool {
        self.control(&["has-session", "-t", &tmux_name(id)]).await.code == 0
    }

    /// Ids (the `<id>` part of `orq-<id>`) of every live orquester session.
    pub async fn list_sessions(&self) -> Vec<String> {
        let result = self.control(&["list-sessions", "-F", "#{session_name}"]).await;
        if result.code != 0 {
            // No server running yet: nothing to reattach.
            return Vec::new();
        }
        result.stdout.split('\n').filter_map(|line| str16::trim(line).strip_prefix(TMUX_SESSION_PREFIX)).map(str::to_owned).collect()
    }

    /// Current window size of every live orquester session, by id: what reattaching restores when the on-disk record predates persisted
    /// sizes. (The height is the pane area, so reattaching at it leaves the pane at most a row shorter; the next resize corrects it.)
    pub async fn window_sizes(&self) -> IndexMap<String, TerminalSize> {
        let mut sizes = IndexMap::new();
        let result = self.control(&["list-windows", "-a", "-F", "#{session_name} #{window_width} #{window_height}"]).await;
        if result.code != 0 {
            return sizes;
        }
        for line in result.stdout.split('\n') {
            let mut words = str16::trim(line).split(' ');
            let (name, cols, rows) = (words.next(), number(words.next()), number(words.next()));
            if let Some(id) = name.and_then(|name| name.strip_prefix(TMUX_SESSION_PREFIX))
                && cols > 0.0
                && rows > 0.0
            {
                sizes.insert(id.to_owned(), TerminalSize { cols: cols as i64, rows: rows as i64 });
            }
        }
        sizes
    }

    /// Pane pids of every live orquester session, by id (a session with split panes yields several). A tmux-backed session's command is a
    /// child of the tmux SERVER, not of the daemon, so these are the only roots a /proc walk can reach it from. Service sessions are left
    /// out, as in [`Self::list_sessions`].
    pub async fn pane_pids(&self) -> IndexMap<String, Vec<i64>> {
        let mut panes: IndexMap<String, Vec<i64>> = IndexMap::new();
        let result = self.control(&["list-panes", "-a", "-F", "#{session_name} #{pane_pid}"]).await;
        if result.code != 0 {
            // No server running: nothing to walk.
            return panes;
        }
        for line in result.stdout.split('\n') {
            let mut words = str16::trim(line).split(' ');
            let (name, pid) = (words.next(), number(words.next()));
            let Some(id) = name.and_then(|name| name.strip_prefix(TMUX_SESSION_PREFIX)) else {
                continue;
            };
            // pid > 1, not > 0: a garbled line that parsed as 1 would make init the root of the "our processes" tree, the whole box killable.
            if !rt::num::is_integer(pid) || pid <= 1.0 {
                continue;
            }
            panes.entry(id.to_owned()).or_default().push(pid as i64);
        }
        panes
    }

    /// Pid of the tmux server on this socket, or `None` when none is running.
    pub async fn server_pid(&self) -> Option<i64> {
        let result = self.control(&["display-message", "-p", "#{pid}"]).await;
        if result.code != 0 {
            return None;
        }
        let pid = rt::num::number(&result.stdout);
        (rt::num::is_integer(pid) && pid > 0.0).then_some(pid as i64)
    }

    /// Terminal size of each client attached to session `orq-<id>` (none when it is gone).
    pub async fn client_sizes(&self, id: &str) -> Vec<TerminalSize> {
        let result = self.control(&["list-clients", "-t", &tmux_name(id), "-F", "#{client_width} #{client_height}"]).await;
        if result.code != 0 {
            return Vec::new();
        }
        let sizes = result.stdout.split('\n').map(|line| {
            let mut words = str16::trim(line).split(' ');
            (number(words.next()), number(words.next()))
        });
        sizes.filter(|(cols, rows)| *cols > 0.0 && *rows > 0.0).map(|(cols, rows)| TerminalSize { cols: cols as i64, rows: rows as i64 }).collect()
    }

    /// Make every session follow the most-recent attached client's size.
    pub async fn set_window_size_latest(&self) {
        self.control(&["set-option", "-g", "window-size", "latest"]).await;
    }

    /// Unset any leftover secret vars (`prefix`; `ORQUESTER_` when `None`) from the tmux SERVER's global environment. It is captured from
    /// whichever client first started the server, and a new session COPIES it, so scrubbing the new-session client's env alone is not
    /// enough on a server that an older daemon started. Idempotent.
    pub async fn scrub_global_secrets(&self, prefix: Option<&str>) {
        let prefix = prefix.unwrap_or("ORQUESTER_");
        let result = self.control(&["show-environment", "-g"]).await;
        if result.code != 0 {
            return;
        }
        // show-environment prints `VAR=value`, or `-VAR` for an already-unset var.
        let names = result.stdout.split('\n').map(|line| line.split('=').next().unwrap_or_default()).map(|name| name.strip_prefix('-').unwrap_or(name));
        for key in names.filter(|key| key.starts_with(prefix)) {
            self.control(&["set-environment", "-g", "-u", key]).await;
        }
    }

    /// The value of `key` a new pane inherits from outside its session env: the server's GLOBAL environment, or, when no server is running
    /// yet, this client's env, which the starting new-session copies into the global one. (Measured on tmux 3.4: a pane gets global env +
    /// the session's `-e` vars, and PATH from the new-session client.) `None` when the variable is unset there.
    pub async fn inherited_env_value(&self, key: &str) -> Option<String> {
        let result = self.control(&["show-environment", "-g", key]).await;
        if result.code != 0 {
            return if TMUX_NO_SERVER.test(&result.stderr) { session_env_base().get(key).cloned() } else { None };
        }
        // `KEY=value`, or `-KEY` for a variable marked unset.
        let line = result.stdout.strip_suffix('\n').unwrap_or(&result.stdout);
        line.strip_prefix(key)?.strip_prefix('=').map(str::to_owned)
    }

    /// Kill a session (used to reap orphans / forget on close).
    pub async fn kill_session(&self, id: &str) {
        self.control(&["kill-session", "-t", &tmux_name(id)]).await;
    }

    /// Create a detached *service* session that runs `bin args…`. Unlike [`Self::new_session`] the name is the caller's, and it MUST live in
    /// the `orqsvc-` namespace (an error otherwise), so the reaper, which scans `orq-` names, never sees or kills it.
    pub async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        assert_service_name(&opts.name)?;
        let mut args = owned(&["new-session", "-d", "-s", &opts.name]);
        if let Some(name) = opts.window_name.filter(|name| !name.is_empty()) {
            args.extend(["-n".to_owned(), name]);
        }
        args.extend(["-c".to_owned(), opts.cwd]);
        args.extend(env_args(&opts.env));
        args.extend(["--".to_owned(), opts.bin]);
        args.extend(opts.args);
        self.launch("new-session (service)", args).await
    }

    /// Names of the live service sessions whose names start with `prefix`, which must itself be inside the `orqsvc-` namespace, so a caller
    /// reaping what this returns can never reach a user session. Empty when no server runs; any other failure is an error: a caller that
    /// reaps on "absent" must never read a broken tmux as an empty one.
    pub async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        assert_service_name(prefix)?;
        let result = self.run(owned(&["list-sessions", "-F", "#{session_name}"]), Env::default()).await?;
        if result.code != 0 {
            if TMUX_NO_SERVER.test(&result.stderr) {
                return Ok(Vec::new());
            }
            return Err(failure("list-sessions", &result));
        }
        Ok(result.stdout.split('\n').map(str16::trim).filter(|name| name.starts_with(prefix)).map(str::to_owned).collect())
    }

    /// Open a detached window running `bin args…` in an existing service session.
    pub async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        assert_service_name(&opts.session)?;
        let mut args = owned(&["new-window", "-d", "-t", &format!("={}:", opts.session), "-n", &opts.name, "-c", &opts.cwd]);
        args.extend(env_args(&opts.env));
        args.extend(["--".to_owned(), opts.bin]);
        args.extend(opts.args);
        self.launch("new-window (service)", args).await
    }

    /// Every window of a service session. Empty when the session (or server) is gone; an error on any other failure.
    pub async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        assert_service_name(session)?;
        // Pid first: a window name may contain spaces (and tmux rewrites a tab in -F output), so the name is everything after the first space.
        let result = self.run(owned(&["list-windows", "-t", &format!("={session}"), "-F", "#{pane_pid} #{window_name}"]), Env::default()).await?;
        if result.code != 0 {
            if TMUX_NO_SERVER.test(&result.stderr) || re!(r"can't find session", "i").test(&result.stderr) {
                return Ok(Vec::new());
            }
            return Err(failure("list-windows", &result));
        }
        let mut windows = Vec::new();
        for line in result.stdout.split('\n') {
            let Some((pid, name)) = line.split_once(' ').filter(|(pid, _)| !pid.is_empty()) else {
                continue;
            };
            let pane_pid = rt::num::number(pid);
            // pid > 1: a garbled line must never make init look like a pane.
            if rt::num::is_integer(pane_pid) && pane_pid > 1.0 {
                windows.push(ServiceWindow { name: name.to_owned(), pane_pid: pane_pid as i64 });
            }
        }
        Ok(windows)
    }

    /// True if a live service session with this exact name exists on this server; false when it, or the server, does not. Any other failure
    /// is an error: a caller that acts on "gone" (the agent host supervisor moves a host's chats elsewhere) must never read a broken tmux
    /// as an absent one.
    pub async fn has_service_session(&self, name: &str) -> Result<bool> {
        let result = self.run(owned(&["has-session", "-t", &format!("={name}")]), Env::default()).await?;
        if result.code == 0 {
            return Ok(true);
        }
        if TMUX_NO_SERVER.test(&result.stderr) || re!(r"can't find session|session not found", "i").test(&result.stderr) {
            return Ok(false);
        }
        Err(failure("has-session", &result))
    }

    /// Kill a service session by its exact name.
    pub async fn kill_service_session(&self, name: &str) {
        self.control(&["kill-session", "-t", &format!("={name}")]).await;
    }
}

#[cfg(test)]
#[path = "tmux_test.rs"]
mod tmux_test;

#[cfg(test)]
#[path = "tmux_history_limit_test.rs"]
mod tmux_history_limit_test;

#[cfg(test)]
#[path = "tmux_service_session_test.rs"]
mod tmux_service_session_test;

#[cfg(test)]
#[path = "tmux_service_window_test.rs"]
mod tmux_service_window_test;
