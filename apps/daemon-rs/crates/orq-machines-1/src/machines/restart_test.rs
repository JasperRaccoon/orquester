//! Port of apps/daemon/src/machines/restart.test.ts
use super::*;
use orq_boxes_1::boxes::contracts::{BoxExecOptions, BoxProcess, BoxProcessEvents};
use orq_boxes_client_1::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use rt::Result;
use rt::process::Signal;
use rt::stream::{PassThrough, Readable, Writable};
use std::cell::RefCell;

const JASPER: RestartMachine<'static> = RestartMachine { id: "ts:nJASPER", name: "jasper", os: MachineOs::Linux };

#[derive(Clone, Copy)]
struct Exit {
    code: Option<i64>,
    signal: Option<&'static str>,
    stderr: &'static str,
}

struct FakeProcess {
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
impl BoxProcess for FakeProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone().into()
    }
    fn stdout(&self) -> Readable {
        self.stdout.clone().into()
    }
    fn stderr(&self) -> Readable {
        self.stderr.clone().into()
    }
    fn pid(&self) -> Option<i64> {
        None
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        None
    }
    fn signal_code(&self) -> Option<String> {
        None
    }
    fn killed(&self) -> bool {
        false
    }
    fn kill(&self, _signal: Option<Signal>) -> bool {
        false
    }
    fn resize(&self, _cols: i64, _rows: i64) {}
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// An `orq-agent` link whose process ends as `exit` says, after printing `stderr`.
struct FakeLink {
    sys: Rc<BoxSysInfo>,
    exit: Exit,
    ran: RefCell<Vec<BoxExecOptions>>,
}
impl BoxExecLink for FakeLink {
    fn exec_in_box(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        self.ran.borrow_mut().push(options);
        let process = Rc::new(FakeProcess {
            stdin: PassThrough::new(),
            stdout: PassThrough::new(),
            stderr: PassThrough::new(),
            events: BoxProcessEvents::new(),
        });
        let (proc, exit) = (process.clone(), self.exit);
        rt::tick::next_tick(move || {
            proc.stderr.end_with(exit.stderr);
            proc.stdout.end();
            proc.events.emit_exit(exit.code, exit.signal);
        });
        Ok(process)
    }
}
impl RestartLink for FakeLink {
    fn link_connected(&self) -> bool {
        true
    }
    fn link_sys(&self) -> Rc<BoxSysInfo> {
        self.sys.clone()
    }
}

fn link(is_root: bool, can_elevate: bool, exit: Exit) -> FakeLink {
    let sys = BoxSysInfoOverrides { user: Some("jasper".into()), is_root: Some(is_root), can_elevate: Some(can_elevate), ..Default::default() };
    FakeLink { sys: Rc::new(local_sys_info(sys)), exit, ran: RefCell::default() }
}

/// a non-root Linux machine restarts through sudo -n; the link dropping mid-command counts as restarting
#[rt::test]
async fn a_non_root_linux_machine_restarts_through_sudo() {
    let fake = link(false, true, Exit { code: None, signal: Some("SIGHUP"), stderr: "" });
    assert_eq!(restart_machine(JASPER, Some(&fake)).await, RestartMachineResponse { restarting: true, problem: None });
    let ran = fake.ran.borrow();
    assert_eq!(ran[0].command, "sudo");
    assert_eq!(ran[0].args, ["-n", "shutdown", "-r", "now"]);
}

/// without passwordless sudo nothing runs and the account is named; a refused command reports its last line
#[rt::test]
async fn without_passwordless_sudo_nothing_runs() {
    let unelevated = link(false, false, Exit { code: Some(0), signal: None, stderr: "" });
    let refused = restart_machine(JASPER, Some(&unelevated)).await.problem.unwrap();
    assert_eq!(refused.code, MachineProblemCode::SudoUnavailable);
    assert!(refused.message.contains("runs as jasper"));
    assert!(unelevated.ran.borrow().is_empty());

    let failing = link(true, true, Exit { code: Some(1), signal: None, stderr: "Failed to talk to init daemon.\n" });
    let failed = restart_machine(JASPER, Some(&failing)).await;
    assert!(!failed.restarting);
    let problem = failed.problem.unwrap();
    assert_eq!(problem.code, MachineProblemCode::RestartFailed);
    assert!(problem.message.ends_with("Failed to talk to init daemon."), "{}", problem.message);
}
