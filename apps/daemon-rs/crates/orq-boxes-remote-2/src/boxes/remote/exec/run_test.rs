//! What the TS suite does not cover: a process whose end arrives together with its start.
use super::*;
use orq_boxes_client_1::boxes::testing::ScriptedProcess;

/// A process as the link reports one that is over at once: `spawn`, its output and `exit` in one read, with no turn between.
pub(crate) fn short_process(output: &str, code: i64) -> Rc<dyn BoxProcess> {
    let proc = ScriptedProcess::new(None, None);
    let (started, output) = (proc.clone(), output.to_owned());
    rt::spawn(async move {
        rt::promise::after_microtasks(12).await;
        started.pid.set(Some(4321));
        started.events.emit_spawn();
        started.stdout.write(output);
        started.stdout.end();
        started.stderr.end();
        started.exit_code.set(Some(code));
        started.events.emit_exit(Some(code), None);
    })
    .detach();
    proc
}

#[rt::test]
async fn an_exit_right_behind_the_spawn_reaches_the_listeners_of_wait_spawned() {
    let proc = short_process("", 7);
    let exits: Rc<RefCell<Vec<Option<i64>>>> = Rc::default();
    let (seen, running) = (exits.clone(), proc.clone());
    wait_spawned(&*proc, move || _ = running.on_exit(move |code, _| seen.borrow_mut().push(code))).await.unwrap();
    assert_eq!(*exits.borrow(), [Some(7)]);
}
