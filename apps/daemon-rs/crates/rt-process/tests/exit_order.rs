//! What a child wrote before it ended is heard before its `exit`, as in Node (libuv dispatches SIGCHLD last).
use rt_process::process::{SpawnOptions, spawn};
use std::{cell::RefCell, rc::Rc};

#[test]
fn output_written_before_the_end_is_heard_before_exit() {
    rt_core::runtime::run_test(false, async {
        for i in 0..150 {
            let child = spawn("/bin/sh", &["-c", "echo why >&2; exit 3"], SpawnOptions::default()).unwrap();
            let heard = Rc::new(RefCell::new(String::new()));
            let h = heard.clone();
            child.stderr().on_data(move |d| h.borrow_mut().push_str(&String::from_utf8_lossy(d)));
            let (h, at_exit) = (heard.clone(), Rc::new(RefCell::new(String::new())));
            let a = at_exit.clone();
            child.once_exit(move |_, _| *a.borrow_mut() = h.borrow().clone());
            // Busy the loop, so the output and the end are both waiting when it next polls.
            std::thread::sleep(std::time::Duration::from_millis(4));
            child.exited().await.unwrap();
            assert_eq!(*at_exit.borrow(), "why\n", "run {i}");
        }
    });
}
