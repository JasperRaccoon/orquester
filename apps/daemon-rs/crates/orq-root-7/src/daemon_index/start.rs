//! Boot and shutdown: every service built, started and stopped in order.
use rt::{Env, LocalBoxFuture, Result};
use std::rc::Rc;

/// What a daemon starts with; everything absent comes from the process.
#[derive(Clone, Debug, Default)]
pub struct StartDaemonOptions {
    pub cwd: Option<String>,
    pub appdir: Option<String>,
    pub env: Option<Env>,
    pub home_dir: Option<String>,
    /// Node's `process.platform` spelling.
    pub platform: Option<String>,
    pub web_dir: Option<String>,
    /// The previous release's web build (env `ORQUESTER_WEB_FALLBACK_DIR`): hashed assets `web_dir` lacks are served from it.
    pub web_fallback_dir: Option<String>,
}

/// [`RunningDaemon::stop`].
pub type StopDaemon = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>;

/// A daemon whose transports serve.
#[derive(Clone)]
pub struct RunningDaemon {
    pub daemon_id: String,
    pub socket_path: String,
    pub workspaces_dir: String,
    /// Stop serving and flush every store. Sessions under tmux and the agent host keep running for the next boot.
    pub stop: StopDaemon,
}

/// Build every service, reattach what outlived the last daemon and start the transports.
pub async fn start_daemon(options: StartDaemonOptions) -> Result<RunningDaemon> {
    let _ = (options, super::daemon_id());
    todo!()
}

/// Parse `--appdir <path>` or `--appdir=<path>` from CLI args.
pub fn parse_appdir(args: &[String]) -> Option<String> {
    if let Some(value) = args.iter().find_map(|arg| arg.strip_prefix("--appdir=")) {
        return Some(value.to_owned());
    }
    let index = args.iter().position(|arg| arg == "--appdir")?;
    args.get(index + 1).filter(|value| !value.is_empty()).cloned()
}
