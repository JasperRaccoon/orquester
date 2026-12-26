//! Port of apps/daemon/src/agent-host/orchestration/orchestrator.replay.test.ts
//!
//! A reconnect with nothing new (`GET …/events?after=<head>`) answers an empty replay without reading the log at all; a reconnect with something new
//! still reads it.
use crate::support::*;
use orq_agent_host_1::agent_host::services::ThreadStore;
use std::cell::Cell;
use std::rc::Rc;

/// "an up-to-date cursor answers an empty replay with no log read; an older one reads it"
#[rt::test]
async fn an_up_to_date_cursor_reads_no_log() {
    let host = test_host();
    let thread_id = thread(&host).await;
    turn(&host, &thread_id, "hello").await;
    let tail_reads = Rc::new(Cell::new(0));
    let (original, reads) = (host.store.original(), tail_reads.clone());
    host.store.overrides.read_tail.set(Rc::new(move |id, after_seq| {
        reads.set(reads.get() + 1);
        original.read_tail(id, after_seq)
    }));
    let whole = read(&host, &thread_id, None).await;
    assert_eq!(whole["kind"], "snapshot");
    let head = whole["thread"]["seq"].as_i64().unwrap();
    assert!(head > 1);

    let up_to_date = read(&host, &thread_id, Some(head)).await;
    assert_eq!(up_to_date, json!({ "kind": "events", "seq": head, "events": [] }));
    assert_eq!(tail_reads.get(), 0, "nothing new: the log is not read");

    let behind = read(&host, &thread_id, Some(head - 1)).await;
    assert_eq!(behind["kind"], "events");
    assert_eq!(list(&behind["events"]).len(), 1);
    assert_eq!(tail_reads.get(), 1);
    stop(&host).await;
}
