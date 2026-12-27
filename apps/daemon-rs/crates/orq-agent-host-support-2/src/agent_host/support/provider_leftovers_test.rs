//! Port of apps/daemon/src/agent-host/support/provider-leftovers.test.ts
use super::super::leftover_processes_testing::{KernelProcess, mock_proc};
use super::*;
use rt::process::SIGTERM;

const LAUNCH: &str = "launch-a";
const MARKED: &str = "PATH=/bin\0ORQUESTER_AGENT_LAUNCH=launch-a\0";
const OTHER: &str = "PATH=/bin\0ORQUESTER_AGENT_LAUNCH=launch-b\0";
const BROWSER_DAEMON: &str = "PATH=/bin\0ORQUESTER_AGENT_LAUNCH=launch-a\0AGENT_BROWSER_DAEMON=1\0";

#[derive(Default)]
struct Warnings(RefCell<Vec<String>>, RefCell<Vec<String>>);
impl ProviderLeftoversLogger for Warnings {
    fn debug(&self, line: &str) {
        self.1.borrow_mut().push(line.to_owned());
    }
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}

fn leftovers_with(env: Env) -> (Rc<ProviderLeftovers>, Rc<Warnings>) {
    let warnings = Rc::new(Warnings::default());
    let options = ProviderLeftoversOptions { env, label: "test".into(), logger: warnings.clone(), grace_ms: None };
    (ProviderLeftovers::new(options), warnings)
}

fn leftovers() -> (Rc<ProviderLeftovers>, Rc<Warnings>) {
    leftovers_with(Env::from([("ORQUESTER_AGENT_LAUNCH".to_owned(), LAUNCH.to_owned())]))
}

/// A process with a parent, in session and group `place`.
fn row(environ: &str, starttime: i64, place: i64, ppid: i64) -> KernelProcess {
    KernelProcess { environ: environ.into(), starttime, sid: place, pgid: Some(place), ppid: Some(ppid), ..Default::default() }
}

fn dying(row: KernelProcess) -> KernelProcess {
    KernelProcess { dies_on: Some(SIGTERM), ..row }
}

/// a CLI that leads its group: its own exit stops the marked members, never a shared daemon nor another launch
#[rt::test]
async fn a_cli_that_leads_its_group_stops_its_marked_members() {
    let proc = mock_proc([
        // `codex app-server`, spawned detached: it leads its group.
        (900, row(MARKED, 90, 900, rt::process::pid())),
        (901, dying(row(MARKED, 91, 900, 900))),
        (902, KernelProcess { comm: Some("agent-browser-l".into()), ..row(BROWSER_DAEMON, 92, 900, 900) }),
        (903, KernelProcess { ppid: None, ..row(OTHER, 93, 900, 1) }),
        (904, row(MARKED, 94, 904, 1)),
    ]);
    let (sweep, warnings) = leftovers();
    sweep.watch_group(Some(900)).await;
    proc.table.borrow_mut().shift_remove(&900); // the CLI crashed: no stop signalled its group
    sweep.sweep().await;
    assert_eq!(*proc.signals.borrow(), [(901, SIGTERM)]);
    assert!(proc.table.borrow().contains_key(&902), "the shared agent-browser daemon survives");
    assert!(warnings.0.borrow().is_empty());
    assert_eq!(*warnings.1.borrow(), ["test: stopped what the agent left running { found: 1, terminated: 1, killed: 0 }"]);
}

/// a CLI in the host's group: only its helpers, recorded at its first init, are stopped — never the user's later work
#[rt::test]
async fn a_cli_in_the_hosts_group_stops_only_its_helpers() {
    let host = rt::process::pid();
    let proc = mock_proc([
        // The Claude CLI, spawned by the SDK into the host's session and group.
        (920, row(MARKED, 20, 1, host)),
        // Its MCP server, and the server that server's wrapper started.
        (921, dying(row(MARKED, 21, 1, 920))),
        (922, dying(row(MARKED, 22, 1, 921))),
        // Another chat's CLI, in the same host group.
        (930, row(OTHER, 30, 1, host)),
        (931, row(OTHER, 31, 1, 930)),
    ]);
    proc.table.borrow_mut().insert(host, KernelProcess { ppid: None, ..row("PATH=/bin\0", 1, 1, 1) });
    let (sweep, _) = leftovers();
    sweep.watch_group(Some(920)).await;
    sweep.record_helpers().await; // the first `system/init`

    // The turn runs a background shell (a new child of the CLI) and a dev server under it.
    proc.table.borrow_mut().insert(923, row(MARKED, 23, 1, 920));
    proc.table.borrow_mut().insert(924, row(MARKED, 24, 1, 923));
    sweep.record_helpers().await; // the turn's `result`

    proc.table.borrow_mut().shift_remove(&920); // the CLI exits
    sweep.sweep().await;
    assert_eq!(*proc.signals.borrow(), [(921, SIGTERM), (922, SIGTERM)]);
    for pid in [host, 923, 924, 930, 931] {
        assert!(proc.table.borrow().contains_key(&pid), "pid {pid} untouched");
    }
}

/// the wrapper's server is caught by a refresh while the wrapper lives, and stopped after the wrapper is gone
#[rt::test]
async fn the_wrappers_server_is_caught_by_a_refresh() {
    let host = rt::process::pid();
    let proc = mock_proc([(940, row(MARKED, 40, 1, host)), (941, row(MARKED, 41, 1, 940))]);
    proc.table.borrow_mut().insert(host, KernelProcess { ppid: None, ..row("PATH=/bin\0", 1, 1, 1) });
    let (sweep, _) = leftovers();
    sweep.record_helpers().await;
    proc.table.borrow_mut().insert(942, dying(row(MARKED, 42, 1, 941)));
    sweep.record_helpers().await;
    proc.table.borrow_mut().shift_remove(&941); // `bun run start` exits; `bun server.ts` is orphaned
    proc.table.borrow_mut().insert(942, dying(row(MARKED, 42, 1, 1)));
    proc.table.borrow_mut().shift_remove(&940);
    sweep.sweep().await;
    assert_eq!(*proc.signals.borrow(), [(942, SIGTERM)]);
}

/// a launch without a marker reads and signals nothing
#[rt::test]
async fn a_launch_without_a_marker_reads_and_signals_nothing() {
    let proc = mock_proc([(950, row("PATH=/bin\0", 50, 950, rt::process::pid()))]);
    let (sweep, _) = leftovers_with(Env::new());
    sweep.watch_group(Some(950)).await;
    sweep.record_helpers().await;
    sweep.sweep().await;
    assert!(proc.signals.borrow().is_empty());
    assert!(!proc.reads.borrow().iter().any(|path| path.ends_with("/environ")));
}

/// a CLI that never recorded anything sweeps nothing
#[rt::test]
async fn a_cli_that_never_recorded_anything_sweeps_nothing() {
    let proc = mock_proc([(960, KernelProcess { ppid: None, ..row(MARKED, 60, 1, 1) })]);
    let (sweep, _) = leftovers();
    sweep.sweep().await;
    assert!(proc.signals.borrow().is_empty());
}
