use super::*;
use rt::abort::AbortController;

async fn slot(pool: &Rc<SlotPool>) -> SlotRelease {
    pool.acquire(&AbortController::new().signal(), AcquireOptions::default()).await.unwrap()
}

#[rt::test]
async fn slots_go_to_the_waiters_in_order_and_an_aborted_one_leaves_the_queue() {
    let pool = create_slot_pool(1);
    let first = slot(&pool).await;
    let gone = AbortController::new();
    let live = AbortController::new();
    let second = pool.acquire(&gone.signal(), AcquireOptions::default());
    let third = pool.acquire(&live.signal(), AcquireOptions::default());
    let fourth = pool.acquire(&live.signal(), AcquireOptions::default());

    gone.abort();
    assert!(second.await.is_err_and(|error| error.is::<SlotAbortedError>()));
    first();
    // Giving the same slot back again frees nothing more.
    first();
    let third = third.await.unwrap();
    assert!(fourth.peek().is_none(), "one slot, one holder");
    third();
    fourth.await.unwrap()();
    slot(&pool).await;
}

#[rt::test]
async fn work_that_already_runs_takes_a_slot_past_the_cap() {
    let pool = create_slot_pool(1);
    let signal = AbortController::new().signal();
    let first = slot(&pool).await;
    let forced = pool.acquire(&signal, AcquireOptions { force: true }).await.unwrap();
    let waiting = pool.acquire(&signal, AcquireOptions::default());
    first();
    assert!(waiting.peek().is_none(), "the forced slot still fills the pool");
    forced();
    assert!(waiting.await.is_ok());
}
