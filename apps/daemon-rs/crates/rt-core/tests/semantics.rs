use rt_core::{abort::{AbortController, AbortSignal}, blocking, events::Emitter, promise, runtime::{panics, run_test}, spawn, time};
use futures::FutureExt;
use std::{cell::{Cell, RefCell}, panic::AssertUnwindSafe, rc::Rc};

#[test]
fn spawn_runs_to_its_first_await_before_returning_and_outlives_its_handle() {
    run_test(true, async {
        let log = Rc::new(RefCell::new(vec![]));
        let l = log.clone();
        spawn(async move {
            l.borrow_mut().push("start");
            time::sleep(5).await;
            l.borrow_mut().push("end");
        })
        .detach();
        log.borrow_mut().push("after");
        time::advance(5).await;
        assert_eq!(*log.borrow(), ["start", "after", "end"]);
    });
}

/// A stop right after a start is seen by the start: no blocking call, however fast, lets it run on within the caller's turn.
#[test]
fn a_blocking_call_is_never_over_before_the_caller_goes_on() {
    run_test(false, async {
        for _ in 0..2_000 {
            let call = spawn(blocking(|| Ok(1)));
            assert!(!call.is_settled());
            assert_eq!(call.await.unwrap(), 1);
        }
    });
}

#[test]
fn finish_all_starts_and_ends_what_a_failure_would_drop() {
    run_test(true, async {
        let done = RefCell::new(Vec::new());
        let step = |name: &'static str, ms: i64, fails: bool| {
            let done = &done;
            async move {
                done.borrow_mut().push(format!("{name} started"));
                if ms > 0 {
                    time::sleep(ms).await;
                }
                done.borrow_mut().push(format!("{name} ended"));
                if fails { Err(name) } else { Ok(name) }
            }
        };
        // `a` fails before `b` was ever polled; `c` fails later.
        assert_eq!(promise::finish3(step("a", 0, true), step("b", 20, false), step("c", 10, true)).await, Err("a"));
        assert_eq!(done.take(), ["a started", "a ended", "b started", "c started", "c ended", "b ended"]);
        // The failure that came first, not the first in the list.
        assert_eq!(promise::finish_all([step("a", 10, true), step("b", 0, true), step("c", 20, false)]).await, Err("b"));
        assert_eq!(done.take().len(), 6);
        assert_eq!(promise::finish2(step("a", 0, false), step("b", 10, false)).await, Ok(("a", "b")));
    });
}

#[test]
fn race_leaves_the_loser_running() {
    run_test(true, async {
        let done = Rc::new(Cell::new(false));
        let d = done.clone();
        let slow = spawn(async move {
            time::sleep(50).await;
            d.set(true);
            2
        });
        let fast = spawn(async { 1 });
        assert_eq!(promise::race([slow, fast]).await, 1);
        time::advance(50).await;
        assert!(done.get());
    });
}

#[test]
fn an_interval_can_clear_itself_and_a_cleared_timeout_never_fires() {
    run_test(true, async {
        let n = Rc::new(Cell::new(0));
        let slot: Rc<RefCell<Option<time::Timer>>> = Rc::default();
        let (c, s) = (n.clone(), slot.clone());
        *slot.borrow_mut() = Some(time::set_interval(10, move || {
            c.set(c.get() + 1);
            if c.get() == 3 {
                s.borrow().as_ref().unwrap().clear();
            }
        }));
        let never = n.clone();
        time::set_timeout(15, move || never.set(100)).clear();
        time::advance(100).await;
        assert_eq!(n.get(), 3);
    });
}

#[test]
fn mocked_now_moves_with_the_clock() {
    run_test(true, async {
        time::mock_now(1_000);
        time::advance(250).await;
        assert_eq!(time::now_ms(), 1_250);
        // 1.001 s is 1000.9999… ms as a float.
        time::mock_now(0);
        time::advance(1_001).await;
        assert_eq!(time::now_ms(), 1_001);
    });
}

#[test]
fn an_any_signal_nobody_holds_still_calls_its_listeners() {
    let (n, a, b) = (Rc::new(Cell::new(0)), AbortController::new(), AbortController::new());
    let m = n.clone();
    // Of the inner signal nothing is left but what the outer one took from it.
    AbortSignal::any(&[AbortSignal::any(&[a.signal()]), b.signal()]).on_abort(move |_| m.set(m.get() + 1));
    a.abort();
    b.abort();
    assert_eq!(n.get(), 1);
}

#[test]
fn abort_listeners_run_once_and_a_listener_may_emit_again() {
    run_test(false, async {
        let c = AbortController::new();
        let n = Rc::new(Cell::new(0));
        let m = n.clone();
        c.signal().on_abort(move |_| m.set(m.get() + 1));
        c.abort();
        c.abort();
        assert_eq!((n.get(), c.signal().wait().await.name().to_string()), (1, "AbortError".to_string()));
        let e: Emitter<u32> = Emitter::new();
        let (again, sum) = (e.clone(), Rc::new(Cell::new(0)));
        let s = sum.clone();
        e.on(move |v| {
            s.set(s.get() + v);
            if *v == 1 {
                again.emit(&2);
            }
        });
        e.emit(&1);
        assert_eq!(sum.get(), 3);
    });
}

/// `class Child extends Parent`: `instanceof` holds for both, and only for them.
#[test]
fn an_error_subclass_is_its_parent_too() {
    use rt_core::ErrorClass;
    struct Parent(i64);
    impl ErrorClass for Parent {
        fn name(&self) -> std::borrow::Cow<'static, str> {
            "Parent".into()
        }
        fn message(&self) -> String {
            "p".into()
        }
    }
    struct Child(Parent);
    impl ErrorClass for Child {
        fn name(&self) -> std::borrow::Cow<'static, str> {
            "Child".into()
        }
        fn message(&self) -> String {
            self.0.message()
        }
        fn base(&self) -> Option<&dyn ErrorClass> {
            Some(&self.0)
        }
    }
    let child: rt_core::Error = Child(Parent(7)).into();
    assert!(child.is::<Child>());
    assert_eq!(child.downcast_ref::<Parent>().map(|parent| parent.0), Some(7));
    let parent: rt_core::Error = Parent(1).into();
    assert!(parent.is::<Parent>() && !parent.is::<Child>());
    assert!(!rt_core::Error::new("plain").is::<Parent>());
}

#[test]
fn a_panic_in_a_task_reaches_whoever_waits_for_it() {
    run_test(true, async {
        let mut told = panics();
        let doomed = spawn(async {
            promise::tick().await;
            if true {
                panic!("a task's panic");
            }
        });
        let waiter = spawn({
            let doomed = doomed.clone();
            async move { doomed.await }
        });
        let waited = AssertUnwindSafe(waiter.clone()).catch_unwind().await;
        assert!(waited.is_err() && doomed.is_settled() && waiter.is_settled());
        // Other tests of this process may panic too.
        while !told.recv().await.unwrap().contains("semantics.rs") {}
    });
}

#[test]
fn a_queue_moves_on_after_a_task_that_panicked() {
    run_test(true, async {
        let queue = RefCell::new(promise::Promise::resolved(()));
        let later = promise::enqueue_on(&queue, async {
            promise::tick().await;
            if true {
                panic!("a later poll");
            }
        });
        assert_eq!(promise::enqueue_on(&queue, async { 1 }).await, 1);
        assert!(AssertUnwindSafe(later).catch_unwind().await.is_err());
        let at_once = std::panic::catch_unwind(AssertUnwindSafe(|| {
            promise::enqueue_on(&queue, async {
                if true {
                    panic!("the first poll");
                }
            })
        }));
        assert!(at_once.is_err());
        assert_eq!(promise::enqueue_on(&queue, async { 2 }).await, 2);
    });
}
