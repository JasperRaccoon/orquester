//! What the TS suite does not cover: a process whose end arrives together with its start.
use super::*;
use orq_boxes_1::boxes::contracts::BoxProcessEvents;
use rt::process::Signal;
use rt::stream::{PassThrough, Readable, Writable};

/// A process as the link reports one that is over at once: `spawn`, its output and `exit` in one read, with no turn between.
pub(crate) struct ShortProcess {
    pid: Cell<Option<i64>>,
    exit_code: Cell<Option<i64>>,
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    events: BoxProcessEvents,
}
pub(crate) fn short_process(output: &str, code: i64) -> Rc<dyn BoxProcess> {
    let proc = Rc::new(ShortProcess {
        pid: Cell::default(),
        exit_code: Cell::default(),
        stdin: PassThrough::new(),
        stdout: PassThrough::new(),
        stderr: PassThrough::new(),
        events: BoxProcessEvents::new(),
    });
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
impl BoxProcess for ShortProcess {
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
        self.pid.get()
    }
    fn proc_id(&self) -> Option<&str> {
        None
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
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

#[rt::test]
async fn an_exit_right_behind_the_spawn_reaches_the_listeners_of_wait_spawned() {
    let proc = short_process("", 7);
    let exits: Rc<RefCell<Vec<Option<i64>>>> = Rc::default();
    let (seen, running) = (exits.clone(), proc.clone());
    wait_spawned(&*proc, move || _ = running.on_exit(move |code, _| seen.borrow_mut().push(code))).await.unwrap();
    assert_eq!(*exits.borrow(), [Some(7)]);
}
