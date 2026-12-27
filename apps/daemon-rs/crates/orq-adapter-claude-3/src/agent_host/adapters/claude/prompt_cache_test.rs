//! Port of apps/daemon/src/agent-host/adapters/claude/prompt-cache.test.ts
//!
//! Idle compaction's input: the prompt-cache lifetime and expiry the Claude adapter stamps on every context reading
//! (`ThreadTokenUsage.prompt_cache_ttl_ms` / `.prompt_cache_expires_at`).
use super::super::fixtures::{counting_ids, fixed_clock, replay_claude_fixture};
use super::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use claude_sdk::SDKMessage;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::claude_prompt_cache_ttl_ms;
use orq_agent_host_boxes_1::agent_host::adapter::Clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, ThreadTokenUsage};
use rt::date::Date;
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const HOUR: i64 = 60 * 60_000;
const MINUTE: i64 = 60_000;

fn readings(events: &[RuntimeEvent]) -> Vec<ThreadTokenUsage> {
    events.iter().filter_map(|event| Some(event.as_thread_token_usage_updated()?.payload.usage.clone())).collect()
}

/// A clock the test moves.
struct MovableClock(RefCell<String>);
impl MovableClock {
    fn new(iso: &str) -> Rc<Self> {
        Rc::new(Self(RefCell::new(iso.to_owned())))
    }
    fn set(&self, iso: &str) {
        *self.0.borrow_mut() = iso.to_owned();
    }
}
impl Clock for MovableClock {
    fn now(&self) -> Date {
        Date::parse(&self.0.borrow())
    }
    fn now_iso(&self) -> String {
        self.0.borrow().clone()
    }
}

fn normalizer(clock: Rc<dyn Clock>) -> ClaudeNormalizer {
    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new("t", clock, counting_ids()));
    normalizer.begin_turn(ClaudeTurnStart { turn_id: "turn-1".into(), ..Default::default() });
    normalizer
}

fn frame(event: Value, parent: Option<&str>) -> SDKMessage {
    json!({ "type": "stream_event", "parent_tool_use_id": parent, "uuid": "u", "session_id": "s", "event": event }).into()
}

fn message_start(id: &str, cache_creation: Value) -> SDKMessage {
    let usage = json!({
        "input_tokens": 10,
        "cache_creation_input_tokens": 2_000,
        "cache_read_input_tokens": 240_000,
        "cache_creation": cache_creation,
        "output_tokens": 1
    });
    let message = json!({ "id": id, "type": "message", "role": "assistant", "content": [], "usage": usage });
    frame(json!({ "type": "message_start", "message": message }), None)
}

fn message_delta(output_tokens: i64) -> SDKMessage {
    let usage = json!({
        "input_tokens": 10,
        "cache_creation_input_tokens": 2_000,
        "cache_read_input_tokens": 240_000,
        "output_tokens": output_tokens
    });
    frame(json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" }, "usage": usage }), None)
}

/// reads 1h before 5m, from the top level or the last iteration, and unknown without a write
#[test]
fn reads_1h_before_5m_from_the_top_level_or_the_last_iteration() {
    let ttl = |usage: Value| claude_prompt_cache_ttl_ms(Some(&usage));
    assert_eq!(ttl(json!({ "cache_creation": { "ephemeral_1h_input_tokens": 5, "ephemeral_5m_input_tokens": 9 } })), Some(HOUR));
    assert_eq!(ttl(json!({ "cache_creation": { "ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 9 } })), Some(5 * MINUTE));
    assert_eq!(ttl(json!({ "cache_creation": { "ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 0 } })), None);
    let iterations = json!([
        { "cache_creation": { "ephemeral_5m_input_tokens": 3 } },
        { "cache_creation": { "ephemeral_1h_input_tokens": 3 } }
    ]);
    assert_eq!(ttl(json!({ "iterations": iterations })), Some(HOUR));
    assert_eq!(ttl(json!({ "input_tokens": 5 })), None);
    assert_eq!(ttl(Value::Null), None);
}

/// fixture 15: the 1h write on message_start expires an hour after the request
#[test]
fn fixture_15_the_1h_write_expires_an_hour_after_the_request() {
    let events = replay_claude_fixture("15-rate-limits-and-usage.ndjson").events;
    let stamped = readings(&events).into_iter().find(|usage| usage.prompt_cache_expires_at.is_some()).expect("a stamped reading");
    // `fixed_clock(None)` is the request's arrival; the capture wrote `ephemeral_1h_input_tokens: 26045`.
    assert_eq!(stamped.prompt_cache_ttl_ms, Some(HOUR));
    assert_eq!(stamped.prompt_cache_expires_at.as_deref(), Some("2026-09-21T01:00:00.000Z"));
}

/// measures from the request's start, not from its response; a 5m write expires five minutes after it
#[test]
fn measures_from_the_requests_start_not_from_its_response() {
    let clock = MovableClock::new("2026-10-22T10:00:00.000Z");
    let normalizer = normalizer(clock.clone());
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_5m_input_tokens": 2_000, "ephemeral_1h_input_tokens": 0 })));
    clock.set("2026-10-22T10:00:40.000Z");
    let usage = &readings(&normalizer.handle_message(&message_delta(500)))[0];
    assert_eq!(usage.prompt_cache_ttl_ms, Some(5 * MINUTE));
    assert_eq!(usage.prompt_cache_expires_at.as_deref(), Some("2026-10-22T10:05:00.000Z"));
}

/// every later reading carries the latest request's expiry; a request that wrote nothing makes it unknown
#[test]
fn every_later_reading_carries_the_latest_requests_expiry() {
    let clock = MovableClock::new("2026-10-22T10:00:00.000Z");
    let normalizer = normalizer(clock.clone());
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_1h_input_tokens": 2_000, "ephemeral_5m_input_tokens": 0 })));
    normalizer.handle_message(&message_delta(500));
    // The authoritative context read after the result knows nothing of the cache: carried over.
    let response = json!({ "totalTokens": 250_000, "rawMaxTokens": 1_000_000 });
    let context = &readings(&normalizer.apply_context_usage(&response, Some("turn-1")))[0];
    assert_eq!(context.prompt_cache_expires_at.as_deref(), Some("2026-10-22T11:00:00.000Z"));

    // The next request, served whole from the cache: no entry written, expiry unknown.
    clock.set("2026-10-22T10:20:00.000Z");
    normalizer.handle_message(&message_start("m2", json!({ "ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 0 })));
    let cached = &readings(&normalizer.handle_message(&message_delta(900)))[0];
    assert_eq!(cached.prompt_cache_expires_at, None);
    assert_eq!(cached.prompt_cache_ttl_ms, None);

    // A later request that writes again: a fresh expiry, from its own start.
    clock.set("2026-10-22T10:30:00.000Z");
    normalizer.handle_message(&message_start("m3", json!({ "ephemeral_1h_input_tokens": 4_000, "ephemeral_5m_input_tokens": 0 })));
    let fresh = &readings(&normalizer.handle_message(&message_delta(1_200)))[0];
    assert_eq!(fresh.prompt_cache_expires_at.as_deref(), Some("2026-10-22T11:30:00.000Z"));
}

/// a message held for its turn and replayed into it keeps its own request time
#[test]
fn a_message_held_and_replayed_keeps_its_own_request_time() {
    let clock = MovableClock::new("2026-10-22T10:00:00.000Z");
    let normalizer = normalizer(clock.clone());
    // The same message_start seen twice (held, then replayed): timed once.
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_1h_input_tokens": 2_000 })));
    clock.set("2026-10-22T10:00:30.000Z");
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_1h_input_tokens": 2_000 })));
    let usage = &readings(&normalizer.handle_message(&message_delta(500)))[0];
    assert_eq!(usage.prompt_cache_expires_at.as_deref(), Some("2026-10-22T11:00:00.000Z"));
}

/// only the expiry moving is still a new reading
#[test]
fn only_the_expiry_moving_is_still_a_new_reading() {
    let clock = MovableClock::new("2026-10-22T10:00:00.000Z");
    let normalizer = normalizer(clock.clone());
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_1h_input_tokens": 2_000 })));
    assert_eq!(readings(&normalizer.handle_message(&message_delta(500))).len(), 1);
    clock.set("2026-10-22T10:10:00.000Z");
    normalizer.handle_message(&message_start("m2", json!({ "ephemeral_1h_input_tokens": 2_000 })));
    let same = &readings(&normalizer.handle_message(&message_delta(500)))[0];
    assert_eq!(same.prompt_cache_expires_at.as_deref(), Some("2026-10-22T11:10:00.000Z"));
}

/// a subagent's request never moves the conversation's cache, and a compaction forgets it
#[test]
fn a_subagents_request_never_moves_the_cache_and_a_compaction_forgets_it() {
    let normalizer = normalizer(fixed_clock(Some("2026-10-22T10:00:00.000Z")));
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_1h_input_tokens": 2_000 })));
    let sub = json!({ "id": "sub", "usage": { "cache_creation": { "ephemeral_5m_input_tokens": 9 } } });
    normalizer.handle_message(&frame(json!({ "type": "message_start", "message": sub }), Some("toolu_1")));
    let usage = &readings(&normalizer.handle_message(&message_delta(500)))[0];
    assert_eq!(usage.prompt_cache_ttl_ms, Some(HOUR));

    // The boundary's own reading waits for its summary frame; the next reading after it shows the cache forgotten.
    let compact_metadata = json!({ "trigger": "manual", "pre_tokens": 250_000, "post_tokens": 20_000 });
    normalizer.handle_message(
        &json!({ "type": "system", "subtype": "compact_boundary", "uuid": "b", "session_id": "s", "compact_metadata": compact_metadata })
            .into(),
    );
    let response = json!({ "totalTokens": 20_000, "rawMaxTokens": 1_000_000 });
    let after = &readings(&normalizer.apply_context_usage(&response, Some("turn-1")))[0];
    assert_eq!(after.used_tokens, 20_000);
    assert_eq!(after.prompt_cache_expires_at, None);
}

/// Not in TS: a reading's keys stand in the order in which TS puts each kind of reading together (events.ndjson keeps it).
#[test]
fn a_readings_keys_stand_as_ts_sets_them() {
    let keys = |events: &[RuntimeEvent]| rt::json::to_value(&readings(events)[0]).as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
    let normalizer = normalizer(MovableClock::new("2026-10-22T10:00:00.000Z"));
    normalizer.handle_message(&message_start("m1", json!({ "ephemeral_5m_input_tokens": 2_000 })));
    assert_eq!(keys(&normalizer.handle_message(&message_delta(500))), "usedTokens,promptCacheTtlMs,promptCacheExpiresAt");
    let answer = json!({ "totalTokens": 300_000, "rawMaxTokens": 1_000_000, "isAutoCompactEnabled": true, "autoCompactThreshold": 900_000 });
    let asked = normalizer.apply_context_usage(&answer, None);
    assert_eq!(keys(&asked), "usedTokens,compactsAutomatically,maxTokens,autoCompactAtTokens,promptCacheTtlMs,promptCacheExpiresAt");
}
