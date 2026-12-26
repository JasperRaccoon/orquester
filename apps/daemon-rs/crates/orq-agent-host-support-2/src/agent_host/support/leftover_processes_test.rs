//! Port of apps/daemon/src/agent-host/support/leftover-processes.test.ts
use super::super::leftover_processes_testing::{KernelProcess, drain, mock_proc};
use super::*;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ProviderChild, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_1::agent_host::support::lifeline::{LIFELINE_ARGV0, LIFELINE_SCRIPT};
use rt::Env;
use rt::crypto::random_uuid;
use rt::process::{self, SpawnOptions, Stdio};
use rt::time::{advance, mock_now};
use std::collections::HashMap;

const LAUNCH: &str = "launch-a";
const MARKED: &str = "PATH=/bin\0ORQUESTER_AGENT_LAUNCH=launch-a\0";
const OTHER: &str = "ORQUESTER_AGENT_LAUNCH=launch-b\0";
const BROWSER_DAEMON: &str = "PATH=/bin\0ORQUESTER_AGENT_LAUNCH=launch-a\0AGENT_BROWSER_DAEMON=1\0";

fn led(sid: i64, leader_starttime: i64) -> RecordedSession {
    RecordedSession { sid, leader_starttime }
}

/// `{ environ, starttime, sid }`.
fn row(environ: &str, starttime: i64, sid: i64) -> KernelProcess {
    KernelProcess { environ: environ.into(), starttime, sid, ..Default::default() }
}

/// `{ environ, starttime, sid, pgid }`.
fn grouped(environ: &str, starttime: i64, sid: i64, pgid: i64) -> KernelProcess {
    KernelProcess { pgid: Some(pgid), ..row(environ, starttime, sid) }
}

impl KernelProcess {
    fn ppid(self, ppid: i64) -> Self {
        Self { ppid: Some(ppid), ..self }
    }
    fn comm(self, comm: &str) -> Self {
        Self { comm: Some(comm.into()), ..self }
    }
    fn cmdline(self, cmdline: &str) -> Self {
        Self { cmdline: Some(cmdline.into()), ..self }
    }
    fn dies_on_term(self) -> Self {
        Self { dies_on: Some(SIGTERM), ..self }
    }
}

fn sessions(sessions: &[RecordedSession]) -> LeftoverScope {
    LeftoverScope { sessions: sessions.to_vec(), ..Default::default() }
}

fn stop(session: RecordedSession, grace_ms: Option<i64>) -> StopLeftoversOptions {
    StopLeftoversOptions { launch_id: LAUNCH.into(), scope: sessions(&[session]), grace_ms }
}

fn swept(found: i64, terminated: i64, killed: i64) -> LeftoverSweepResult {
    LeftoverSweepResult { found, terminated, killed }
}

fn pids(found: &[RecordedProcess]) -> Vec<i64> {
    found.iter().map(|entry| entry.pid).collect()
}

fn watcher(command: &str) -> String {
    ["/bin/sh", "-c", LIFELINE_SCRIPT, LIFELINE_ARGV0, "--", command, ""].join("\0")
}

/// finds exactly the processes of a recorded session carrying this launch's marker
#[rt::test]
async fn finds_exactly_the_marked_processes_of_a_recorded_session() {
    let proc = mock_proc([
        (100, row(MARKED, 10, 100)),
        (101, row(MARKED, 11, 100)),
        (102, row(OTHER, 12, 100)),
        (103, row("ORQUESTER_AGENT_LAUNCH=launch-ax\0", 13, 100)),
        (104, row("X_ORQUESTER_AGENT_LAUNCH=launch-a\0", 14, 100)),
        (105, row(MARKED, 15, 105).ppid(1)),
    ]);
    proc.table.borrow_mut().insert(process::pid(), row(MARKED, 1, 100));
    let found = find_leftover_processes(LAUNCH, &sessions(&[led(100, 10)])).await;
    assert_eq!(found, [RecordedProcess { pid: 100, starttime: 10 }, RecordedProcess { pid: 101, starttime: 11 }]);
}

/// a recycled session id is not ours: its live leader must be the process recorded
#[rt::test]
async fn a_recycled_session_id_is_not_ours() {
    let _proc = mock_proc([(120, row(MARKED, 20, 120)), (121, row(MARKED, 21, 120))]);
    assert_eq!(find_leftover_processes(LAUNCH, &sessions(&[led(120, 10)])).await, []);
}

/// a member whose leader is gone is still its session's
#[rt::test]
async fn a_member_whose_leader_is_gone_is_still_its_sessions() {
    let _proc = mock_proc([(131, row(MARKED, 31, 130))]);
    assert_eq!(pids(&find_leftover_processes(LAUNCH, &sessions(&[led(130, 30)])).await), [131]);
}

/// a pid recycled while it was being read is not matched
#[rt::test]
async fn a_pid_recycled_while_it_was_read_is_not_matched() {
    let proc = mock_proc([(200, row(MARKED, 20, 200))]);
    let table = proc.table.clone();
    proc.hooks.on_environ(move |_| {
        table.borrow_mut().insert(200, row("PATH=/bin\0", 21, 200));
    });
    assert_eq!(find_leftover_processes(LAUNCH, &sessions(&[led(200, 20)])).await, []);
}

/// SIGTERM first; SIGKILL only for what outlived the grace, by a fresh scan of the same sessions
#[rt::test(paused)]
async fn sigterm_first_then_sigkill_for_what_outlived_the_grace() {
    let proc = mock_proc([(300, row(MARKED, 30, 300).dies_on_term()), (301, row(MARKED, 31, 300)), (302, row(OTHER, 32, 300))]);
    let table = proc.table.clone();
    proc.hooks.on_signal(move |pid, signal| {
        if pid == 300 && signal == SIGTERM {
            table.borrow_mut().insert(303, row(MARKED, 33, 300));
        }
    });
    mock_now(0);
    let running = rt::spawn(stop_leftover_processes(stop(led(300, 30), Some(1_000))));
    drain().await;
    advance(999).await;
    drain().await;
    assert_eq!(*proc.signals.borrow(), [(300, SIGTERM), (301, SIGTERM)], "no early escalation");
    advance(1).await;
    assert_eq!(running.await, swept(2, 2, 2));
    assert_eq!(*proc.signals.borrow(), [(300, SIGTERM), (301, SIGTERM), (301, SIGKILL), (303, SIGKILL)]);
    assert!(proc.table.borrow().contains_key(&302));
}

/// the wait ends as soon as everything is gone — a zombie counts as gone
#[rt::test(paused)]
async fn the_wait_ends_as_soon_as_everything_is_gone() {
    let proc = mock_proc([(400, row(MARKED, 40, 400).dies_on_term()), (401, row(MARKED, 41, 400))]);
    let table = proc.table.clone();
    proc.hooks.on_signal(move |pid, signal| {
        if pid == 401 && signal == SIGTERM {
            table.borrow_mut().insert(401, KernelProcess { zombie: true, ..row("", 41, 400) });
        }
    });
    mock_now(0);
    let result = rt::spawn(stop_leftover_processes(stop(led(400, 40), Some(5_000))));
    drain().await;
    assert_eq!(result.peek(), Some(swept(2, 2, 0)));
    assert_eq!(*proc.signals.borrow(), [(400, SIGTERM), (401, SIGTERM)]);
}

/// a pid recycled before its signal is never signalled
#[rt::test]
async fn a_pid_recycled_before_its_signal_is_never_signalled() {
    let proc = mock_proc([(499, row(MARKED, 49, 499).dies_on_term()), (500, row(MARKED, 50, 499).dies_on_term())]);
    let recycled = Rc::new(Cell::new(None));
    let (table, swapped) = (proc.table.clone(), recycled.clone());
    proc.hooks.on_signal(move |pid, _| {
        if swapped.get().is_none() {
            let other = if pid == 499 { 500 } else { 499 };
            swapped.set(Some(other));
            table.borrow_mut().insert(other, row("PATH=/bin\0", 51, 499));
        }
    });
    assert_eq!(stop_leftover_processes(stop(led(499, 49), None)).await, swept(2, 1, 0));
    let recycled = recycled.get().unwrap();
    assert!(proc.table.borrow().contains_key(&recycled));
    assert!(!proc.signals.borrow().iter().any(|(pid, _)| *pid == recycled));
}

/// off Linux there is no /proc: nothing is read and nothing is signalled
#[rt::test]
async fn off_linux_nothing_is_read_or_signalled() {
    let proc = mock_proc([]);
    proc.set_platform("darwin");
    assert_eq!(stop_leftover_processes(stop(led(100, 10), None)).await, swept(0, 0, 0));
    assert_eq!(record_child_sessions(100).await, []);
    assert!(proc.reads.borrow().is_empty());
    assert!(proc.signals.borrow().is_empty());
}

/// an empty launch id matches nothing
#[rt::test]
async fn an_empty_launch_id_matches_nothing() {
    let _proc = mock_proc([(600, row("ORQUESTER_AGENT_LAUNCH=\0", 60, 600))]);
    assert_eq!(find_leftover_processes("", &sessions(&[led(600, 60)])).await, []);
}

/// recordChildSessions: each child's own session, and the parent's for a child that shares it
#[rt::test]
async fn record_child_sessions_records_each_childs_session() {
    let _proc = mock_proc([
        (700, row(MARKED, 70, 700)),
        (701, row(MARKED, 71, 701).ppid(700)),
        (702, row(MARKED, 72, 702).ppid(700)),
        (703, row(MARKED, 73, 700).ppid(700)),
        (704, row(MARKED, 74, 701).ppid(701)),
    ]);
    let mut sessions = record_child_sessions(700).await;
    sessions.sort_by_key(|session| session.sid);
    assert_eq!(sessions, [led(700, 70), led(701, 71), led(702, 72)]);
    assert_eq!(record_child_sessions(799).await, []);
}

/// recordChildSessions: the CLI's lifeline watcher, in the CLI's own session, records no session
#[rt::test]
async fn record_child_sessions_skips_the_lifeline_watcher() {
    let _proc = mock_proc([
        // A detached CLI leads its own session; its MCP server leads another (fixtures 24, 31).
        (710, row(MARKED, 70, 710).cmdline("/usr/bin/grok\0")),
        (711, row(MARKED, 71, 710).ppid(710).comm("sh").cmdline(&watcher("/usr/bin/grok"))),
        (712, row(MARKED, 72, 712).ppid(710).cmdline("node\0mcp.js\0")),
    ]);
    // Never the CLI's own session: that would put the CLI, and what runs beside it, in scope.
    assert_eq!(record_child_sessions(710).await, [led(712, 72)]);
}

// Scopes beyond a session: the CLI's own group, recorded helper processes

/// a group scope takes this launch's marked members, and spares shared daemons, strangers and the setsid'd
#[rt::test]
async fn a_group_scope_takes_the_marked_members_only() {
    let proc = mock_proc([
        (800, grouped(MARKED, 80, 800, 800)),
        (801, grouped(MARKED, 81, 800, 800).ppid(800)),
        (802, grouped(OTHER, 82, 800, 800)),
        (803, grouped(BROWSER_DAEMON, 83, 800, 800).comm("agent-browser-l")),
        (804, grouped(&format!("{BROWSER_DAEMON}CHROME=1\0"), 84, 800, 800).comm("chrome").ppid(803)),
        (805, grouped(MARKED, 85, 800, 800).comm("tmux: server")),
        (806, grouped(MARKED, 86, 806, 806).ppid(1)),
        (807, grouped(MARKED, 87, 900, 900)),
    ]);
    proc.table.borrow_mut().insert(process::pid(), grouped(MARKED, 1, 800, 800));
    let scope = LeftoverScope { group: Some(RecordedGroup { pgid: 800, leader_starttime: 80 }), ..Default::default() };
    assert_eq!(pids(&find_leftover_processes(LAUNCH, &scope).await), [800, 801]);
}

/// a group whose live leader is not the recorded one is somebody else's
#[rt::test]
async fn a_group_whose_live_leader_is_another_is_somebody_elses() {
    let _proc = mock_proc([(810, grouped(MARKED, 99, 810, 810)), (811, grouped(MARKED, 91, 810, 810))]);
    let scope = LeftoverScope { group: Some(RecordedGroup { pgid: 810, leader_starttime: 81 }), ..Default::default() };
    assert_eq!(find_leftover_processes(LAUNCH, &scope).await, []);
}

/// recordOwnGroup: only a process that leads its group records one
#[rt::test]
async fn record_own_group_needs_the_group_leader() {
    let _proc = mock_proc([(820, grouped(MARKED, 20, 820, 820)), (821, grouped(MARKED, 21, 1, 1))]);
    assert_eq!(record_own_group(Some(820)).await, Some(RecordedGroup { pgid: 820, leader_starttime: 20 }));
    assert_eq!(record_own_group(Some(821)).await, None, "a CLI spawned into the host's group never sweeps it");
    assert_eq!(record_own_group(Some(829)).await, None);
    assert_eq!(record_own_group(None).await, None);
}

/// recorded processes are looked up by pid alone, under their recorded starttime
#[rt::test]
async fn recorded_processes_are_looked_up_by_pid_alone() {
    let proc = mock_proc([(830, row(MARKED, 30, 1)), (831, row(MARKED, 99, 1)), (832, row(BROWSER_DAEMON, 32, 1))]);
    let processes = [(830, 30), (831, 31), (832, 32)].map(|(pid, starttime)| RecordedProcess { pid, starttime }).to_vec();
    let found = find_leftover_processes(LAUNCH, &LeftoverScope { processes, ..Default::default() }).await;
    assert_eq!(pids(&found), [830]);
    assert!(!proc.reads.borrow().iter().any(|path| path == "/proc"), "no scan of every pid");
}

/// findLaunchRoot: the parent's child carrying this launch's marker
#[rt::test]
async fn find_launch_root_finds_the_marked_child() {
    let _proc = mock_proc([(840, row(MARKED, 40, 1)), (841, row(OTHER, 41, 1).ppid(840)), (842, row(MARKED, 42, 1).ppid(840))]);
    assert_eq!(find_launch_root(LAUNCH, Some(840)).await, Some(RecordedProcess { pid: 842, starttime: 42 }));
    assert_eq!(find_launch_root("launch-c", Some(840)).await, None);
}

/// recordHelperProcesses: the CLI's children and what stays in their session; never a daemon nor below one
#[rt::test]
async fn record_helper_processes_follows_the_clis_children() {
    let proc = mock_proc([
        // The CLI, in the host's session and group (as the Claude SDK spawns it).
        (850, grouped(MARKED, 50, 1, 1)),
        // An MCP server and the server its wrapper started.
        (851, grouped(MARKED, 51, 1, 1).ppid(850)),
        (852, grouped(MARKED, 52, 1, 1).ppid(851)),
        // A helper's child that daemonized away.
        (853, grouped(MARKED, 53, 853, 853).ppid(851)),
        // agent-browser's MCP server, its daemon (same session: a build that stopped detaching) and Chromium.
        (854, grouped(&format!("{MARKED}X_AGENT_BROWSER_DAEMON=1\0"), 54, 1, 1).ppid(850).comm("agent-browser-l")),
        (855, grouped(BROWSER_DAEMON, 55, 1, 1).ppid(854).comm("agent-browser-l")),
        (856, grouped(BROWSER_DAEMON, 56, 1, 1).ppid(855).comm("chrome")),
    ]);
    let cli = RecordedProcess { pid: 850, starttime: 50 };
    let first = record_helper_processes(cli, &[]).await;
    assert_eq!(pids(&first), [851, 852, 854]);

    // Later: the user's shell is a NEW child of the CLI; the MCP server started one more process.
    proc.table.borrow_mut().insert(857, grouped(MARKED, 57, 1, 1).ppid(850));
    proc.table.borrow_mut().insert(858, grouped(MARKED, 58, 1, 1).ppid(852));
    proc.table.borrow_mut().shift_remove(&851);
    let refreshed = record_helper_processes(cli, &first).await;
    assert_eq!(pids(&refreshed), [852, 854, 858]);

    // A CLI gone (or recycled) records nothing new.
    proc.table.borrow_mut().insert(850, row(MARKED, 99, 1));
    assert_eq!(record_helper_processes(cli, &[]).await, []);
}

/// the CLI's lifeline watcher is never a helper, nor taken by a sweep of its group
#[rt::test]
async fn the_lifeline_watcher_is_never_a_helper_nor_swept() {
    let proc = mock_proc([
        // The CLI leads its own group (the lifeline wrapper exec'd into it).
        (870, grouped(MARKED, 70, 870, 870).cmdline("/usr/bin/claude\0")),
        // The watcher the wrapper forked before the exec: the CLI's child, marked, in its group.
        (871, grouped(MARKED, 71, 870, 870).ppid(870).comm("sh").cmdline(&watcher("/usr/bin/claude"))),
        // An MCP server.
        (872, grouped(MARKED, 72, 870, 870).ppid(870).cmdline("node\0server.js\0")),
        // A look-alike: another `sh -c` with a different script is no watcher.
        (873, grouped(MARKED, 73, 870, 870).ppid(870).comm("sh").cmdline(&format!("/bin/sh\0-c\0sleep 9\0{LIFELINE_ARGV0}\0"))),
    ]);
    let helpers = record_helper_processes(RecordedProcess { pid: 870, starttime: 70 }, &[]).await;
    assert_eq!(pids(&helpers), [872, 873]);
    let scope = LeftoverScope {
        group: Some(RecordedGroup { pgid: 870, leader_starttime: 70 }),
        processes: vec![RecordedProcess { pid: 871, starttime: 71 }],
        ..Default::default()
    };
    assert_eq!(pids(&find_leftover_processes(LAUNCH, &scope).await), [870, 872, 873]);
    assert!(proc.signals.borrow().is_empty());
}

// The real /proc

/// Whether `pid` is a live (non-zombie) process.
fn alive(pid: i64) -> bool {
    let stat = rt::fs::sync::read_file(&format!("/proc/{pid}/stat")).ok();
    stat.and_then(|bytes| parse_stat(&buffer::to_latin1(&bytes))).is_some_and(|stat| runs(&stat))
}

/// Processes killed at the end of a test, however it ends.
struct KillAtEnd(Vec<i64>);
impl Drop for KillAtEnd {
    fn drop(&mut self) {
        for pid in &self.0 {
            let _ = process::kill(*pid, SIGKILL);
        }
    }
}

fn launch_env(launch_id: &str) -> Env {
    let path = process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    Env::from([("PATH".to_owned(), path), (AGENT_LAUNCH_ENV_VAR.to_owned(), launch_id.to_owned())])
}

/// the real /proc: a recorded session's members are stopped, a daemon and a stranger spared
#[cfg(target_os = "linux")]
#[rt::test]
async fn the_real_proc_a_sessions_members_are_stopped() {
    let launch_id = random_uuid();
    // The CLI stand-in leads its own session (Node's `detached`) and starts a shell in a session of its own, as the Grok CLI does
    // (fixture 24). The shell runs a polite member, a member that ignores SIGTERM (an ignored signal survives `exec`) and a daemon
    // that `setsid`s away. Every one says it is in place only once it is: no timing, no sleep.
    let inner = [
        "sleep 60 & echo polite:$!;",
        r#"sh -c "trap \"\" TERM; echo stubborn:\$\$; exec sleep 60" &"#,
        r#"setsid sh -c "echo daemon:\$\$; exec sleep 60" &"#,
        "echo shell:$$; wait",
    ]
    .join(" ");
    let script = format!("setsid sh -c '{inner}' & wait");
    let cli_options = SpawnOptions {
        detached: true,
        env: Some(launch_env(&launch_id)),
        stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Ignore].into(),
        ..Default::default()
    };
    let cli = process::spawn("sh", &["-c", &script], cli_options).unwrap();
    let mut started = KillAtEnd(vec![cli.pid.unwrap()]);
    let stranger_options =
        SpawnOptions { detached: true, env: Some(launch_env(&random_uuid())), stdio: [Stdio::Ignore; 3].into(), ..Default::default() };
    let stranger = process::spawn("sleep", &["60"], stranger_options).unwrap().pid.unwrap();
    started.0.push(stranger);

    // The `name:pid` lines the tree prints once each member is in place.
    let mut pids: HashMap<String, i64> = HashMap::new();
    let announced = rt::readline::create_interface(&cli.stdout());
    let mut lines = announced.lines();
    while pids.len() < 4 {
        let line = lines.next().await.expect("the tree announces every member").unwrap();
        if let Some((name, pid)) = line.trim().split_once(':') {
            let pid = pid.parse().unwrap();
            started.0.push(pid);
            pids.insert(name.to_owned(), pid);
        }
    }

    let cli_pid = cli.pid.unwrap();
    let sessions = record_child_sessions(cli_pid).await;
    assert!(sessions.iter().any(|session| session.sid == pids["shell"]), "the shell's own session is recorded while its parent lives");
    // The CLI stand-in dies first, as it does before every sweep: its children are reparented to init and only their sessions tie
    // them to it.
    let gone = cli.exited();
    process::kill(cli_pid, SIGKILL).unwrap();
    gone.await.unwrap();
    started.0.retain(|pid| *pid != cli_pid);

    let scope = LeftoverScope { sessions, ..Default::default() };
    let result = stop_leftover_processes(StopLeftoversOptions { launch_id, scope, grace_ms: Some(300) }).await;
    assert_eq!(result.found, 3, "the shell and its two members");
    assert!(!alive(pids["shell"]));
    assert!(!alive(pids["polite"]), "SIGTERM stopped it");
    assert!(!alive(pids["stubborn"]), "SIGKILL after the grace stopped the one ignoring SIGTERM");
    assert!(alive(pids["daemon"]), "a process that daemonized into a session of its own is spared");
    assert!(alive(stranger), "another launch's process is never touched");
}

/// A stand-in CLI through the real lifeline, in its own group; answers once it runs.
async fn launch(thread_id: &str) -> (Rc<ProviderChild>, KillAtEnd) {
    let mut env = launch_env(&random_uuid());
    env.insert(SESSION_ID_ENV_VAR.into(), thread_id.into());
    let args = ["-c", "echo up; exec sleep 600"].map(str::to_owned).to_vec();
    let options = SpawnProviderChildOptions { command: "/bin/sh".into(), args, env, cwd: "/".into(), ..Default::default() };
    let child = spawn_provider_child(options).unwrap();
    let guard = KillAtEnd(vec![-child.pid.unwrap()]);
    child.stdout.once_data().await.unwrap();
    (child, guard)
}

/// an adopting host stops the CLI another host left for the thread, and nothing of another thread (host updates P2.3 R17)
#[cfg(target_os = "linux")]
#[rt::test]
async fn an_adopting_host_stops_the_cli_another_host_left() {
    // Of this run alone: the scan reads every process of the machine.
    let (adopted, another) = (format!("adopted-thread-{}", random_uuid()), format!("another-thread-{}", random_uuid()));
    let (left, _left) = launch(&adopted).await;
    let (other, _other) = launch(&another).await;
    let swept_left = stop_thread_provider_groups(&adopted, StopThreadProviderGroupsOptions { grace_ms: Some(2_000) }).await;
    assert_eq!(swept_left.found, 1, "the CLI, found through its lifeline watcher");
    assert_eq!(left.exited.clone().await.kind(), "signal");
    assert!(!other.has_exited(), "another thread's CLI runs on");
    assert_eq!(stop_thread_provider_groups(&adopted, StopThreadProviderGroupsOptions::default()).await, swept(0, 0, 0));
    left.kill_with(SIGKILL).await;
    other.kill_with(SIGKILL).await;
}
