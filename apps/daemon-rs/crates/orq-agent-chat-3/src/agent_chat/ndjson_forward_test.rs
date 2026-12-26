//! Port of apps/daemon/src/agent-chat/ndjson-forward.test.ts
use super::*;

/// gzip is accepted by name or wildcard, never at q=0
#[test]
fn gzip_is_accepted_by_name_or_wildcard() {
    let accepts = |header: &str| accepts_gzip(Some(&header.into()));
    assert!(!accepts_gzip(None));
    assert!(!accepts(""));
    assert!(!accepts("identity"));
    assert!(accepts("gzip, deflate, br, zstd"), "a browser's fetch");
    assert!(accepts("GZIP"));
    assert!(accepts("x-gzip"));
    assert!(accepts("br;q=1.0, gzip;q=0.5"));
    assert!(!accepts("gzip;q=0"));
    assert!(!accepts("gzip;q=0, *"), "an explicit refusal beats the wildcard");
    assert!(accepts("*"));
    assert!(!accepts("*;q=0"));
    assert!(accepts_gzip(Some(&HeaderValue::Many(vec!["deflate".into(), "gzip".into()]))));
}

/// a heartbeat goes in only between lines, and only after the idle time
#[rt::test]
async fn a_heartbeat_goes_in_only_between_lines() {
    let now = Rc::new(Cell::new(1_000));
    let clock = now.clone();
    let forwarder = NdjsonForwarder::with_clock(Rc::new(move || clock.get()));
    let output = Rc::new(RefCell::new(String::new()));
    let collected = output.clone();
    forwarder.on_data(move |chunk| collected.borrow_mut().push_str(&String::from_utf8_lossy(chunk)));

    assert!(!forwarder.heartbeat_if_idle(2_500), "not idle long enough yet");
    now.set(now.get() + 2_500);
    assert!(forwarder.heartbeat_if_idle(2_500), "idle at a line start");

    forwarder.write("{\"kind\":\"snap");
    now.set(now.get() + 10_000);
    assert!(!forwarder.heartbeat_if_idle(2_500), "a comment mid-line would corrupt it");
    forwarder.write("shot\"}\n");
    assert!(!forwarder.heartbeat_if_idle(2_500), "bytes just flowed");
    now.set(now.get() + 2_500);
    assert!(forwarder.heartbeat_if_idle(2_500));

    forwarder.end();
    assert!(!forwarder.heartbeat_if_idle(0), "nothing after the end");
    forwarder.once(rt::stream::Event::End).await.unwrap();
    assert_eq!(*output.borrow(), ":hb\n{\"kind\":\"snapshot\"}\n:hb\n");
}
