//! Port of apps/daemon/src/boxes/remote/desktop/tmux.ts
//!
//! The tmux service sessions of VM desktops: the same calls the daemon's `Tmux` makes for host desktops ([`DesktopTmux`]), run in the box on a private
//! tmux server (`tmux -L`), apart from the box user's own and from box terminals'. Argv only, never a shell string; nothing secret is ever in it (an
//! app's command and env travel in its env file).
use async_trait::async_trait;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_desktops_1::desktops::manager::{DesktopTmux, NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow};
use orq_boxes_remote_2::boxes::remote::exec::run::{BoxRunError, BoxRunErrorCode, BoxRunOptions, BoxRunResult, run_in_box};
use orq_root_5::tmux::TMUX_NO_SERVER;
use rt::env::Env;
use rt::{Error, Result, num, re, str16};
use std::rc::Rc;

/// The private tmux server VM desktops run on.
pub const BOX_DESKTOP_TMUX_SERVER: &str = "orquester-desktops";

const SERVICE_SESSION_PREFIX: &str = "orqsvc-";
const TMUX_TIMEOUT_MS: i64 = 15_000;
/// A listing's output is the box's to say: never more than this.
const TMUX_OUTPUT_BYTES: usize = 1024 * 1024;

/// Fails unless `name` is in the service namespace, as the host's `Tmux` does.
fn assert_service_name(name: &str) -> Result<()> {
    if name.starts_with(SERVICE_SESSION_PREFIX) {
        return Ok(());
    }
    Err(Error::new(format!("service session name must start with \"{SERVICE_SESSION_PREFIX}\" (got \"{name}\")")))
}

fn env_args(env: &Env) -> impl Iterator<Item = String> {
    env.iter().filter(|(_, value)| !value.contains('\n')).flat_map(|(key, value)| ["-e".to_owned(), format!("{key}={value}")])
}

/// A tmux failure's stderr ("" for one that never ran: the link, a missing binary).
fn stderr_of(error: &Error) -> &str {
    error.downcast_ref::<BoxRunError>().map_or("", |error| &error.stderr)
}

/// tmux could not be run at all in the box (not installed yet): no server, so no sessions. A dropped link is NOT this (it must never read as "none").
fn tmux_missing(error: &Error) -> bool {
    match error.downcast_ref::<BoxRunError>() {
        Some(BoxRunError { code: Some(BoxRunErrorCode::Exit(code)), .. }) => *code == 127,
        _ => error.code() == Some("ENOENT"),
    }
}

/// What a failed start says: tmux's own words, else the error's.
fn start_failure(what: &str, error: &Error) -> Error {
    let stderr = str16::trim(stderr_of(error));
    let message = error.message();
    Error::new(format!("tmux {what} (service) failed in the VM: {}", if stderr.is_empty() { &message } else { stderr }))
}

/// tmux in a box, over its link.
pub struct BoxDesktopTmux {
    connection: Rc<dyn Fn() -> Result<Rc<dyn BoxConnection>>>,
    server: String,
}
impl BoxDesktopTmux {
    /// `connection`: the live link, or why there is none. `server`: default [`BOX_DESKTOP_TMUX_SERVER`].
    pub fn new(connection: Rc<dyn Fn() -> Result<Rc<dyn BoxConnection>>>, server: Option<String>) -> Rc<Self> {
        Rc::new(Self { connection, server: server.unwrap_or_else(|| BOX_DESKTOP_TMUX_SERVER.into()) })
    }
    async fn run(&self, connection: &dyn BoxConnection, args: &[String]) -> Result<BoxRunResult> {
        let args: Vec<&str> = ["-L", &self.server].into_iter().chain(args.iter().map(String::as_str)).collect();
        run_in_box(connection, "tmux", &args, BoxRunOptions { timeout: Some(TMUX_TIMEOUT_MS), max_buffer: Some(TMUX_OUTPUT_BYTES), ..Default::default() }).await
    }
    /// [`Self::run`] over the live link, or why there is none.
    async fn run_linked(&self, args: &[String]) -> Result<BoxRunResult> {
        let connection = (self.connection)()?;
        self.run(&*connection, args).await
    }
}
#[async_trait(?Send)]
impl DesktopTmux for BoxDesktopTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        assert_service_name(&opts.name)?;
        let mut args: Vec<String> = ["new-session", "-d", "-s", &opts.name].map(String::from).into();
        if let Some(window_name) = opts.window_name.filter(|name| !name.is_empty()) {
            args.extend(["-n".to_owned(), window_name]);
        }
        args.extend(["-c".to_owned(), opts.cwd]);
        args.extend(env_args(&opts.env));
        args.extend(["--".to_owned(), opts.bin]);
        args.extend(opts.args);
        self.run_linked(&args).await.map_err(|error| start_failure("new-session", &error))?;
        Ok(())
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        assert_service_name(&opts.session)?;
        let mut args: Vec<String> = ["new-window", "-d", "-t", &format!("={}:", opts.session), "-n", &opts.name, "-c", &opts.cwd].map(String::from).into();
        args.extend(env_args(&opts.env));
        args.extend(["--".to_owned(), opts.bin]);
        args.extend(opts.args);
        self.run_linked(&args).await.map_err(|error| start_failure("new-window", &error))?;
        Ok(())
    }
    /// Live service sessions named `prefix…`; none without a server. Any other failure (the link) is an error.
    async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        assert_service_name(prefix)?;
        let stdout = match self.run_linked(&["list-sessions", "-F", "#{session_name}"].map(String::from)).await {
            Ok(result) => result.stdout,
            Err(error) if TMUX_NO_SERVER.test(stderr_of(&error)) || tmux_missing(&error) => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        Ok(stdout.split('\n').map(str16::trim).filter(|name| name.starts_with(prefix)).map(String::from).collect())
    }
    /// Windows of a service session; none when the session (or server) is gone, an error on any other failure.
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        assert_service_name(session)?;
        let args = ["list-windows", "-t", &format!("={session}"), "-F", "#{pane_pid} #{window_name}"].map(String::from);
        let stdout = match self.run_linked(&args).await {
            Ok(result) => result.stdout,
            Err(error) => {
                let stderr = stderr_of(&error);
                if TMUX_NO_SERVER.test(stderr) || re!(r"can't find session", "i").test(stderr) || tmux_missing(&error) {
                    return Ok(vec![]);
                }
                return Err(error);
            }
        };
        // pid > 1: a garbled line must never make init look like a pane.
        let window = |line: &str| {
            let (pid, name) = line.split_once(' ')?;
            let pane_pid = if pid.is_empty() { None } else { num::safe_int(num::number(pid)) }?;
            (pane_pid > 1).then(|| ServiceWindow { name: name.to_owned(), pane_pid })
        };
        Ok(stdout.split('\n').filter_map(window).collect())
    }
    /// Kill a session by its exact name; a gone one, or a link that drops during the command, is no error; a link already down is.
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        let connection = (self.connection)()?;
        // Gone already, or the link dropped.
        _ = self.run(&*connection, &["kill-session", "-t", &format!("={name}")].map(String::from)).await;
        Ok(())
    }
}
