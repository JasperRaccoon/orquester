//! Port of apps/daemon/src/providers/rate-gate.test.ts
//!
//! The per-host rate gate: the pause a 429 starts, how background and interactive requests meet it, and the slot cap. Time is an
//! injected clock; nothing here sleeps or reaches a forge.
use super::{DEFAULT_RATE_PAUSE_MS, HostRateGate, HostRateGateOptions, RequestMode, rate_gate_for, reset_rate_gates};
use crate::providers::types::{GitRemoteError, GitRemoteErrorKind, MAX_RETRY_AFTER_MS, ProviderCreds};
use rt::{Deferred, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// An injected clock and a gate on it.
fn gate(label: &str, slots: Option<usize>) -> (Rc<Cell<i64>>, Rc<HostRateGate>) {
    let time = Rc::new(Cell::new(1_000_000));
    let now = time.clone();
    let options = HostRateGateOptions { slots, now: Some(Rc::new(move || now.get())), ..Default::default() };
    (time, Rc::new(HostRateGate::new(label, options)))
}

async fn limited(retry_after_ms: Option<f64>) -> Result<&'static str> {
    let error = GitRemoteError::new(429, "Bitbucket GET /x → 429: rate limit exceeded.", GitRemoteErrorKind::RateLimited);
    Err(error.with_http_status(429).with_retry_after_ms(retry_after_ms).into())
}
#[track_caller]
fn remote<T>(result: Result<T>) -> GitRemoteError {
    result.err().expect("a failure").downcast_ref::<GitRemoteError>().expect("a GitRemoteError").clone()
}

/// a 429 pauses the host for its Retry-After; background and interactive requests then fail fast
#[rt::test]
async fn a_429_pauses_the_host() {
    let (time, gate) = gate("Bitbucket", None);
    let error = remote(gate.run(RequestMode::Background, || limited(Some(30_000.0))).await);
    assert_eq!(error.retry_after_ms, Some(30_000.0));
    assert_eq!(gate.paused_for_ms(), 30_000.0);

    let sent = Cell::new(0);
    let request = || async {
        sent.set(sent.get() + 1);
        Ok("ok")
    };
    time.set(time.get() + 10_000);
    let error = remote(gate.run(RequestMode::Background, request).await);
    assert_eq!((error.kind, error.status), (GitRemoteErrorKind::RateLimited, 429));
    assert_eq!(error.retry_after_ms, Some(20_000.0), "the poller waits out what is left of the pause");
    let error = remote(gate.run(RequestMode::Interactive, request).await);
    assert_eq!(error.kind, GitRemoteErrorKind::RateLimited);
    assert_eq!(error.retry_after_ms, Some(20_000.0));
    assert_eq!(sent.get(), 0, "nothing reached the host while it was paused");

    time.set(time.get() + 20_000);
    assert_eq!(gate.run(RequestMode::Background, request).await.unwrap(), "ok", "the pause is released at its end");
    assert_eq!(sent.get(), 1);
}

/// a 429 with no usable Retry-After pauses for 60 s and says so on the error
#[rt::test]
async fn a_429_without_retry_after_pauses_60_s() {
    let (_, gate) = gate("Bitbucket", None);
    let error = remote(gate.run(RequestMode::Background, || limited(None)).await);
    assert_eq!(error.kind, GitRemoteErrorKind::RateLimited);
    assert_eq!(error.retry_after_ms, Some(DEFAULT_RATE_PAUSE_MS));
    assert_eq!(gate.paused_for_ms(), 60_000.0);
}

/// a pause is extended, never shortened, and other failures start none
#[rt::test]
async fn a_pause_is_never_shortened() {
    let (time, gate) = gate("GitHub", None);
    gate.pause(Some(120_000.0));
    gate.pause(Some(5_000.0));
    assert_eq!(gate.paused_for_ms(), 120_000.0);
    time.set(time.get() + 120_000);
    let boom = || async { Err::<(), _>(GitRemoteError::new(502, "boom", GitRemoteErrorKind::Upstream).with_http_status(500).into()) };
    assert_eq!(remote(gate.run(RequestMode::Background, boom).await).kind, GitRemoteErrorKind::Upstream);
    assert_eq!(gate.paused_for_ms(), 0.0);
}

/// at most `slots` requests are in flight; the rest queue, and a pause started meanwhile refuses them
#[rt::test]
async fn at_most_slots_requests_are_in_flight() {
    let (_, gate) = gate("Bitbucket", Some(2));
    let started = Rc::new(RefCell::new(Vec::new()));
    let start = |name: &'static str, mode: RequestMode, answer: Promise<Result<&'static str>>| {
        let (gate, started) = (gate.clone(), started.clone());
        rt::spawn(async move {
            let request = || {
                started.borrow_mut().push(name);
                answer
            };
            gate.run(mode, request).await
        })
    };
    let [first, second, third] = [Deferred::new(), Deferred::new(), Deferred::new()];
    let a = start("a", RequestMode::Background, first.promise());
    let b = start("b", RequestMode::Background, second.promise());
    let c = start("c", RequestMode::Background, third.promise());
    let d = start("d", RequestMode::Interactive, Promise::resolved(Ok("d")));
    rt::promise::tick().await;
    assert_eq!(*started.borrow(), ["a", "b"]);

    first.resolve(Ok("a"));
    assert_eq!(a.await.unwrap(), "a");
    rt::promise::tick().await;
    assert_eq!(*started.borrow(), ["a", "b", "c"], "a freed slot goes to the next in line");

    // A 429 elsewhere pauses the host while `d` still queues: `d` is refused rather than sent into the limit.
    gate.pause(Some(15_000.0));
    second.resolve(Ok("b"));
    assert_eq!(b.await.unwrap(), "b");
    assert_eq!(remote(d.await).retry_after_ms, Some(15_000.0));
    third.resolve(Ok("c"));
    assert_eq!(c.await.unwrap(), "c");
    assert_eq!(*started.borrow(), ["a", "b", "c"]);
}

/// Not in TS, where a promise is never dropped: a caller that stops waiting, queued or sent, leaves no slot taken.
#[rt::test]
async fn a_dropped_request_gives_its_slot_back() {
    let (_, gate) = gate("Bitbucket", Some(1));
    let never = Deferred::<Result<()>>::new();
    {
        let mut sent = Box::pin(gate.run(RequestMode::Background, || never.promise()));
        let mut queued = Box::pin(gate.run(RequestMode::Background, || never.promise()));
        assert!(rt::time::timeout(1, async { (&mut sent).await }).await.is_none());
        assert!(rt::time::timeout(1, async { (&mut queued).await }).await.is_none());
        drop(queued);
    }
    let next = gate.run(RequestMode::Background, || async { Ok("ok") });
    assert_eq!(rt::time::timeout(1_000, next).await.expect("a free slot").unwrap(), "ok");
}

/// gates are per host and per account, and an unlimited gate never queues
#[rt::test]
async fn gates_are_per_host_and_account() {
    reset_rate_gates();
    let of = |host: &str, label: &str, token: Option<&str>| {
        let creds = token.map(|token| ProviderCreds { token: token.into(), email: Some("a@x".into()), ..Default::default() });
        rate_gate_for(host, label, creds.as_ref(), HostRateGateOptions::default())
    };
    of("bitbucket.org", "Bitbucket", Some("t1")).pause(Some(30_000.0));
    let paused = of("BITBUCKET.org", "Bitbucket", Some("t1"));
    let error = remote(paused.run(RequestMode::Background, || async { Ok(panic!("a paused account must not send")) }).await.map(|(): ()| ()));
    assert_eq!(error.kind, GitRemoteErrorKind::RateLimited);
    for independent in [
        of("bitbucket.org", "Bitbucket", Some("t2")),
        of("bitbucket.org", "Bitbucket", None),
        of("bb.corp.example", "Bitbucket Server", Some("t1")),
    ] {
        assert_eq!(independent.run(RequestMode::Background, || async { Ok("ok") }).await.unwrap(), "ok");
    }

    let open = Rc::new(HostRateGate::new("GitHub", HostRateGateOptions { slots: Some(usize::MAX), ..Default::default() }));
    let held: Vec<Deferred<Result<&str>>> = (0..10).map(|_| Deferred::new()).collect();
    let running = Rc::new(Cell::new(0));
    let runs: Vec<_> = held
        .iter()
        .map(|held| {
            let (open, running, answer) = (open.clone(), running.clone(), held.promise());
            rt::spawn(async move {
                let request = || {
                    running.set(running.get() + 1);
                    answer
                };
                open.run(RequestMode::Background, request).await
            })
        })
        .collect();
    rt::promise::tick().await;
    assert_eq!(running.get(), 10);
    for held in &held {
        held.resolve(Ok("x"));
    }
    rt::promise::all(runs).await.unwrap();
}

/// a pause never runs past an hour, whatever Retry-After asks for
#[rt::test]
async fn a_pause_never_runs_past_an_hour() {
    let (time, gate) = gate("Bitbucket Server (bb.corp.example)", None);
    // A DC admin's bucket answering Retry-After: 1 week.
    assert!(gate.run(RequestMode::Background, || limited(Some(7.0 * 24.0 * 3_600_000.0))).await.is_err());
    assert_eq!(gate.paused_for_ms(), MAX_RETRY_AFTER_MS);
    assert_eq!(MAX_RETRY_AFTER_MS, 3_600_000.0);
    gate.pause(Some(rt::num::MAX_SAFE_INTEGER as f64));
    assert_eq!(gate.paused_for_ms(), MAX_RETRY_AFTER_MS);
    time.set(time.get() + MAX_RETRY_AFTER_MS as i64);
    let answer = gate.run(RequestMode::Interactive, || async { Ok("ok") }).await;
    assert_eq!(answer.unwrap(), "ok", "a user's request goes out again after the hour");
}
