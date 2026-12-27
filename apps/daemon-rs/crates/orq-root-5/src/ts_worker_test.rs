//! Port of apps/daemon/src/ts-worker.test.ts. What it says about tsx (a plain `new Worker` cannot load a `.ts` module) has no counterpart;
//! the worker's life, which TS leaves to Node, is checked here instead.
use super::*;
use crate::ts_worker_test_fixture as fixture;
use std::cell::RefCell;

/// The worker's first message, or its error's message.
async fn first(worker: Worker<(), String>) -> String {
    let answer = Deferred::new();
    let (said, failed) = (answer.clone(), answer.clone());
    worker.message().once(move |message| {
        said.resolve(message.clone());
    });
    worker.error().once(move |error| {
        failed.resolve(format!("error: {}", error.message()));
    });
    let first = answer.promise().await;
    worker.terminate().detach();
    first
}

/// "a worker on a .ts module loads it with no tsx loader carried over from the daemon (as on Node 20)"
#[rt::test]
async fn a_worker_runs_its_module() {
    assert_eq!(first(start_ts_worker(fixture::run)).await, "loaded 42");
}

/// Every event of a worker until its exit, which is answered.
async fn events<Request: Send + 'static>(worker: &Worker<Request, String>) -> (Vec<String>, i64) {
    let seen: Rc<RefCell<Vec<String>>> = Rc::default();
    let exited = Deferred::new();
    let (messages, errors, exit) = (seen.clone(), seen.clone(), exited.clone());
    worker.message().on(move |message| messages.borrow_mut().push(message.clone()));
    worker.error().on(move |error| errors.borrow_mut().push(format!("error: {}", error.message())));
    worker.exit().on(move |code| {
        exit.resolve(*code);
    });
    let code = exited.promise().await;
    (seen.take(), code)
}

#[rt::test]
async fn messages_come_in_order_before_a_clean_exit() {
    let worker = start_ts_worker(|mut port: WorkerPort<i64, String>| async move {
        while let Some(n) = port.next().await.filter(|n| *n > 0) {
            port.post_message(format!("got {n}"));
        }
        Ok(())
    });
    for n in [1, 2, 0] {
        worker.post_message(n);
    }
    assert_eq!(events(&worker).await, (vec!["got 1".to_owned(), "got 2".to_owned()], 0));
    assert_eq!(worker.terminate().await, 0, "it had ended already");
}

#[rt::test]
async fn a_failing_module_emits_error_then_exits_with_1() {
    let worker = start_ts_worker(|_port: WorkerPort<(), String>| async { Err(Error::new("no luck")) });
    assert_eq!(events(&worker).await, (vec!["error: no luck".to_owned()], 1));
}

#[rt::test]
async fn terminate_ends_a_waiting_worker_and_drops_what_it_still_posts() {
    let worker = start_ts_worker(|mut port: WorkerPort<(), String>| async move {
        port.post_message("early".to_owned());
        port.next().await;
        Ok(())
    });
    let code = worker.terminate();
    assert_eq!(events(&worker).await, (vec![], 1));
    assert_eq!(code.await, 1);
}
