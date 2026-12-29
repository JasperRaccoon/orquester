use super::*;
use rt::process::signal_listener_count;

fn shell(script: &str, ran: &Rc<Cell<usize>>) -> Rc<Process> {
    let ran = ran.clone();
    Process::launch(ProcessOptions {
        executable_path: "/bin/sh",
        args: &["-c".to_owned(), script.to_owned()],
        env: rt::env::all(),
        pipe: false,
        handle_sigint: false,
        handle_sigterm: true,
        handle_sighup: true,
        on_exit: Box::new(move || {
            ran.set(ran.get() + 1);
            Box::pin(async { Ok(()) })
        }),
    })
    .unwrap()
}

#[rt::test]
async fn close_kills_the_whole_group_and_runs_the_hook_once() {
    let ran = Rc::default();
    let p = shell("sleep 60 & echo child $!; wait", &ran);
    let grandchild: i64 = p.wait_for_line_output(rt::re!(r"^child (\d+)$"), 0).await.unwrap().parse().unwrap();
    assert_eq!([SIGINT, SIGTERM, SIGHUP].map(signal_listener_count), [0, 1, 1]);
    let output = p.child().close_event();
    p.close().await.unwrap();
    assert_eq!(p.child().signal_code(), Some(SIGKILL));
    // Its output ends when nothing of the group holds it any more.
    output.await.unwrap();
    // The kernel marks a process as exiting (`PF_EXITING`, 4, in the seventh field after its name) before it closes its descriptors, and as a zombie
    // only after: at the output's end the first is certain, the second is not.
    let stat = std::fs::read_to_string(format!("/proc/{grandchild}/stat")).unwrap_or_default();
    let flags = stat.rsplit(") ").next().and_then(|fields| fields.split(' ').nth(6)).map(|flags| flags.parse::<u64>().unwrap());
    assert!(flags.is_none_or(|flags| flags & 4 != 0), "{stat}");
    p.close().await.unwrap();
    assert_eq!(ran.get(), 1);
    assert_eq!([SIGTERM, SIGHUP].map(signal_listener_count), [0, 0]);
}

#[rt::test]
async fn an_end_of_its_own_runs_the_hook_too() {
    let ran = Rc::default();
    let p = shell("exit 4", &ran);
    p.has_closed().await.unwrap();
    assert_eq!((ran.get(), p.child().exit_code()), (1, Some(4)));
    p.close().await.unwrap();
    assert_eq!(ran.get(), 1);
}

#[rt::test]
async fn keeps_the_last_thousand_lines_and_finds_one_said_before() {
    let p = shell("i=0; while [ $i -lt 1005 ]; do echo line $i; echo; i=$((i+1)); done; echo last; read x", &Rc::default());
    p.wait_for_line_output(rt::re!("^(last)$"), 0).await.unwrap();
    assert_eq!(p.wait_for_line_output(rt::re!("^line (1004)$"), 1).await.unwrap(), "1004");
    let logs = p.recent_logs();
    assert_eq!(logs.lines().count(), 1000);
    assert!(logs.starts_with("line 6\n"), "{}", &logs[..20]);
    p.close().await.unwrap();
}
