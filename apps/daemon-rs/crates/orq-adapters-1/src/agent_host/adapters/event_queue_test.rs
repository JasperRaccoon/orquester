use super::*;

/// No TS counterpart: a Rust future can be dropped while it is parked, a JS promise cannot.
#[rt::test]
async fn a_dropped_next_loses_no_value() {
    let queue = Rc::new(AsyncEventQueue::<i64>::default());
    let mut parked = Box::pin(queue.next());
    assert!(futures_poll(&mut parked).await.is_none());
    queue.push(1);
    queue.push(2);
    drop(parked);
    // One that got nothing leaves no waiter behind to swallow the next value.
    assert_eq!((queue.next().await, queue.next().await), (Some(1), Some(2)));
    let mut parked = Box::pin(queue.next());
    assert!(futures_poll(&mut parked).await.is_none());
    drop(parked);
    queue.push(3);
    queue.close();
    queue.push(4);
    assert_eq!((queue.next().await, queue.next().await), (Some(3), None));
}

/// Polls `future` once.
async fn futures_poll<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
    std::future::poll_fn(|cx| {
        std::task::Poll::Ready(match std::pin::Pin::new(&mut *future).poll(cx) {
            std::task::Poll::Ready(value) => Some(value),
            std::task::Poll::Pending => None,
        })
    })
    .await
}
