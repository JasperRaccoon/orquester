//! Port of apps/daemon/src/boxes/remote/desktop/tmux.ts
//!
//! The tmux service sessions of VM desktops: the same calls the daemon's `Tmux` makes for host desktops ([`DesktopTmux`]), run in the box on a private
//! tmux server (`tmux -L`), apart from the box user's own and from box terminals'. Argv only, never a shell string; nothing secret is ever in it (an
//! app's command and env travel in its env file).
use async_trait::async_trait;
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_desktops_1::desktops::manager::{DesktopTmux, NewServiceSessionOptions, NewServiceWindowOptions, ServiceWindow};
use rt::Result;
use std::rc::Rc;

/// The private tmux server VM desktops run on.
pub const BOX_DESKTOP_TMUX_SERVER: &str = "orquester-desktops";

const SERVICE_SESSION_PREFIX: &str = "orqsvc-";
const TMUX_TIMEOUT_MS: i64 = 15_000;
/// A listing's output is the box's to say: never more than this.
const TMUX_OUTPUT_BYTES: i64 = 1024 * 1024;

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
}
#[async_trait(?Send)]
impl DesktopTmux for BoxDesktopTmux {
    async fn new_service_session(&self, opts: NewServiceSessionOptions) -> Result<()> {
        todo!()
    }
    async fn new_service_window(&self, opts: NewServiceWindowOptions) -> Result<()> {
        todo!()
    }
    /// Live service sessions named `prefix…`; none without a server. Any other failure (the link) is an error.
    async fn list_service_sessions(&self, prefix: &str) -> Result<Vec<String>> {
        todo!()
    }
    /// Windows of a service session; none when the session (or server) is gone, an error on any other failure.
    async fn list_service_windows(&self, session: &str) -> Result<Vec<ServiceWindow>> {
        todo!()
    }
    /// Kill a session by its exact name; a gone one (or a link that dropped) is no error, as on the host.
    async fn kill_service_session(&self, name: &str) -> Result<()> {
        todo!()
    }
}
