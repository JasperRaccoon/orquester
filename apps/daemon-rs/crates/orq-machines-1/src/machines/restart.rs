//! Port of apps/daemon/src/machines/restart.ts
//!
//! Restart a paired machine (owner only, `machine_routes::restart`): its `orq-agent` runs the OS's own restart command over the box link. Windows'
//! service runs elevated, so `shutdown.exe` needs nothing more; Linux and macOS need root or passwordless `sudo -n` (Orquester never prompts). The
//! machine then drops off the tailnet and comes back Ready on its own, like after any restart.
use orq_api_5::api_pkg::{BoxSysInfo, MachineOs, MachineSummary, RestartMachineResponse};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_root_4::boxes::service::box_exec::BoxExecLink;
use std::rc::Rc;

/// Long enough for `shutdown` to queue the restart; the link usually drops before it returns.
const RESTART_TIMEOUT_MS: i64 = 30_000;

/// TS `Pick<BoxConnection, "connected" | "sys" | "exec">`: every [`BoxConnection`] is one, and a test double can be just this.
pub trait RestartLink: BoxExecLink {
    /// [`BoxConnection::connected`].
    fn link_connected(&self) -> bool;
    /// [`BoxConnection::sys`].
    fn link_sys(&self) -> Rc<BoxSysInfo>;
}
impl<T: BoxConnection + ?Sized> RestartLink for T {
    fn link_connected(&self) -> bool {
        self.connected()
    }
    fn link_sys(&self) -> Rc<BoxSysInfo> {
        self.sys()
    }
}

/// The machine [`restart_machine`] restarts: TS `Pick<MachineSummary, "id" | "name" | "os">`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestartMachine<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub os: MachineOs,
}
impl<'a> From<&'a MachineSummary> for RestartMachine<'a> {
    fn from(machine: &'a MachineSummary) -> Self {
        Self { id: &machine.id, name: &machine.name, os: machine.os }
    }
}

/// Run the restart command over `link` (`None`: never connected). Every failure is a problem in the answer.
pub async fn restart_machine<L: RestartLink + ?Sized>(machine: RestartMachine<'_>, link: Option<&L>) -> RestartMachineResponse {
    todo!()
}
