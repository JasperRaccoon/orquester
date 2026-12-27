//! The queue's ordering, which TS leaves to `Promise.then` (no TS test of its own).
use super::*;
use rt::Error;

/// A task never runs on its caller's stack, tasks run one at a time in arrival order, and a failure stays its own promise's.
#[rt::test]
async fn runs_one_task_at_a_time_past_a_failure() {
    let queue = create_serial_queue();
    let seen: Rc<RefCell<Vec<&str>>> = Rc::default();
    let gate: Deferred = create_deferred();
    let (log, open) = (seen.clone(), gate.promise());
    let first = queue.run(move || async move {
        log.borrow_mut().push("first starts");
        open.await?;
        log.borrow_mut().push("first ends");
        Err::<(), _>(Error::new("first failed"))
    });
    let log = seen.clone();
    let second = queue.run(move || async move {
        log.borrow_mut().push("second");
        Ok(2)
    });
    assert!(seen.borrow().is_empty());
    rt::promise::after_microtasks(8).await;
    assert_eq!(*seen.borrow(), ["first starts"]);
    gate.resolve(Ok(()));
    assert_eq!(second.await.unwrap(), 2);
    assert_eq!(first.await.unwrap_err().message(), "first failed");
    assert_eq!(*seen.borrow(), ["first starts", "first ends", "second"]);
}

/// `drain` waits for tasks queued right after it was called and for tasks queued by tasks.
#[rt::test]
async fn drain_waits_for_tasks_queued_by_tasks() {
    let queue = create_serial_queue();
    let drained = queue.drain();
    let seen: Rc<RefCell<Vec<&str>>> = Rc::default();
    let (inner, log) = (queue.clone(), seen.clone());
    queue
        .run(move || async move {
            log.borrow_mut().push("outer");
            let nested = log.clone();
            inner
                .run(move || async move {
                    rt::promise::after_microtasks(8).await;
                    nested.borrow_mut().push("nested");
                    Ok(())
                })
                .detach();
            Ok(())
        })
        .detach();
    drained.await;
    assert_eq!(*seen.borrow(), ["outer", "nested"]);
}
