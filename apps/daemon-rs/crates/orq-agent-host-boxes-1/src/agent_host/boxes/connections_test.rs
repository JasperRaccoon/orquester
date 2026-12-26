//! `connections.rs` has no TS suite of its own: what a box that cannot be reached, or is not back yet, costs a launch.
use super::*;
use orq_boxes_client_1::boxes::testing::local_box_connection;
use rt::abort::AbortController;
use std::cell::Cell;

fn code(error: &Error) -> &str {
    assert!(error.is::<BoxLaunchError>());
    error.code().unwrap()
}

#[rt::test(paused)]
async fn a_launch_waits_for_a_box_that_reconnects_until_its_deadline() {
    let local = local_box_connection(Default::default());
    let connection: Rc<dyn BoxConnection> = local.clone();
    wait_box_connected(&connection, Default::default()).await.unwrap();
    local.set_connected(false);
    let late = wait_box_connected(&connection, Default::default()).await.unwrap_err();
    assert_eq!(code(&late), "BOX_NOT_CONNECTED");
    assert!(late.message().starts_with("The project's box is not connected right now"));

    let waiting = connection.clone();
    let back = rt::spawn(async move { wait_box_connected(&waiting, Default::default()).await });
    local.set_connected(true);
    back.await.unwrap();

    local.set_connected(false);
    let abort = AbortController::new();
    let options = WaitBoxConnectedOptions { timeout_ms: None, signal: Some(abort.signal()) };
    let (waiting, stop) = (connection.clone(), options.clone());
    let stopped = rt::spawn(async move { wait_box_connected(&waiting, stop).await });
    abort.abort();
    assert_eq!(stopped.await.unwrap_err().message(), "Stopped waiting for the box to connect.");
    assert_eq!(wait_box_connected(&connection, options).await.unwrap_err().message(), "Stopped waiting for the box to connect.");
}

#[rt::test]
async fn a_box_is_opened_once_and_again_only_after_a_failure() {
    let box_ = HostThreadBox { box_id: "box-1".into(), socket_path: "/relay.sock".into(), ..Default::default() };
    let unreachable = BoxConnectionPool::new(None).open(&box_).await.err().unwrap();
    assert_eq!(code(&unreachable), "BOX_UNAVAILABLE");

    let opens = Rc::new(Cell::new(0));
    let counted = opens.clone();
    let pool = BoxConnectionPool::new(Some(Rc::new(move |socket_path, box_id| {
        assert_eq!((socket_path, box_id), ("/relay.sock", "box-1"));
        counted.set(counted.get() + 1);
        let first = counted.get() == 1;
        Box::pin(async move {
            if first {
                return Err(Error::new("no socket"));
            }
            let connection: Rc<dyn BoxConnection> = local_box_connection(Default::default());
            Ok(connection)
        })
    })));
    // Two at once share the one attempt, and its failure.
    let (one, two) = (pool.open(&box_), pool.open(&box_));
    assert_eq!(one.await.err().unwrap().message(), "Could not reach the project's box: no socket");
    assert_eq!(code(&two.await.err().unwrap()), "BOX_UNAVAILABLE");
    assert_eq!(opens.get(), 1);
    assert!(pool.opened().await.is_empty());
    let first = pool.get(&box_, Default::default()).await.unwrap();
    let again = pool.get(&box_, Default::default()).await.unwrap();
    assert!(Rc::ptr_eq(&first, &again));
    assert_eq!((opens.get(), pool.opened().await.len()), (2, 1));
}
