//! Port of apps/daemon/src/machines/restart.ts
//!
//! Restart a paired machine (owner only, `machine_routes::restart`): its `orq-agent` runs the OS's own restart command over the box link. Windows'
//! service runs elevated, so `shutdown.exe` needs nothing more; Linux and macOS need root or passwordless `sudo -n` (Orquester never prompts). The
//! machine then drops off the tailnet and comes back Ready on its own, like after any restart.
use orq_api_5::api_pkg::{BoxSysInfo, MachineOs, MachineProblem, MachineProblemCode, MachineSummary, RestartMachineResponse};
use orq_boxes_1::boxes::contracts::BoxConnection;
use orq_root_4::boxes::service::box_exec::{BoxCommandSpec, BoxExecLink, RunBoxCommandOptions, run_box_command};
use rt::abort::AbortSignal;
use rt::{re, str16};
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
    let name = machine.name;
    let problem = |code: MachineProblemCode, message: String, fix: String| RestartMachineResponse {
        restarting: false,
        problem: Some(MachineProblem { code, machine_id: Some(machine.id.to_owned()), message, fix: Some(fix) }),
    };
    let restarting = RestartMachineResponse { restarting: true, problem: None };
    let Some(link) = link.filter(|link| link.link_connected()) else {
        return problem(
            MachineProblemCode::MachineAsleep,
            format!("{name} isn't connected to Orquester, so it can't be restarted from here."),
            format!("Restart {name} by hand, or Wake it if it is asleep."),
        );
    };
    let sys = link.link_sys();
    let Some(spec) = restart_command(machine.os, &sys) else {
        let user = &sys.user;
        return problem(
            MachineProblemCode::SudoUnavailable,
            format!("orq-agent on {name} runs as {user}, who has no passwordless sudo, so it can't restart the machine."),
            format!("Give {user} passwordless sudo for shutdown on {name}, or restart it by hand."),
        );
    };
    match run_box_command(link, spec, RunBoxCommandOptions { signal: AbortSignal::timeout(RESTART_TIMEOUT_MS), on_line: None }).await {
        Ok(result) => {
            // A link that dropped mid-command (`SIGHUP`, no exit code) is the machine going down.
            let Some(code) = result.code.filter(|code| *code != 0) else { return restarting };
            let last = re!(r"\r?\n").split(str16::trim(&result.tail)).last().map(|line| str16::trim(line)).unwrap_or("");
            let message = if last.is_empty() {
                format!("The restart command on {name} failed (exit {code}).")
            } else {
                format!("{name} refused the restart: {}", str16::slice(last, 0, 300))
            };
            problem(MachineProblemCode::RestartFailed, message, format!("Restart {name} by hand."))
        }
        // Timed out or could not start: if the link is gone, the restart is under way.
        Err(_) if !link.link_connected() => restarting,
        Err(_) => problem(MachineProblemCode::RestartFailed, format!("The restart command on {name} didn't answer."), format!("Restart {name} by hand.")),
    }
}

fn restart_command(os: MachineOs, sys: &BoxSysInfo) -> Option<BoxCommandSpec> {
    let run = |command: &str, args: &[&str]| BoxCommandSpec {
        command: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        ..Default::default()
    };
    // Five seconds' grace so the command answers before Windows goes down.
    if os == MachineOs::Windows {
        return Some(run("shutdown.exe", &["/r", "/t", "5"]));
    }
    if sys.is_root {
        return Some(run("shutdown", &["-r", "now"]));
    }
    sys.can_elevate.then(|| run("sudo", &["-n", "shutdown", "-r", "now"]))
}

#[cfg(test)]
#[path = "restart_test.rs"]
mod restart_test;
