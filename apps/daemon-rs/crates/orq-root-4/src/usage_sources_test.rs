//! Port of apps/daemon/src/usage-sources.test.ts
use crate::usage_sources::{CodexSourceOptions, UsageSource, create_codex_source};
use orq_api_5::api_pkg::AgentUsage;
use rt::date;
use rt::fs::{FileTime, sync};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::rc::Rc;

fn now() -> i64 {
    date::parse_ms("2026-10-25T00:00:00Z").unwrap()
}
fn token_count(percent: i64) -> String {
    let limits = json!({ "primary": { "used_percent": percent, "window_minutes": 300, "resets_at": now() / 1000 + 3600 } });
    json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": limits } }).to_string()
}

struct Fixture {
    home: TempDir,
    path: String,
    source: UsageSource,
}
fn fixture(text: impl AsRef<[u8]>) -> Fixture {
    let home = temp_dir("codex-usage-tail-");
    let path = home.write("sessions/rollout-current.jsonl", text);
    let source = create_codex_source(CodexSourceOptions {
        userhome: home.path().into(),
        codex_home: Some(home.path().into()),
        now: Rc::new(now),
        logger: None,
    });
    Fixture { home, path, source }
}
impl Fixture {
    async fn read(&self) -> Option<AgentUsage> {
        (self.source)().await.unwrap()
    }
    async fn session_percent(&self) -> Option<f64> {
        self.read().await.and_then(|usage| usage.session).map(|window| window.percent)
    }
}

/// Codex fallback finds a reading before multiple chunks of newer non-usage events
#[rt::test]
async fn finds_a_reading_before_chunks_of_newer_events() {
    let noise = json!({ "type": "response_item", "payload": { "text": "tool result".repeat(200) } });
    let w = fixture(format!("{}\r\n{}\r\n{}\r\n{{unfinished", token_count(10), token_count(12), format!("{noise}\r\n").repeat(200)));
    assert_eq!(w.session_percent().await, Some(12.0));
}

/// Codex fallback handles a long token-count record with a split UTF-8 plan
#[rt::test]
async fn a_long_record_with_a_split_utf8_plan() {
    let record = json!({
        "type": "event_msg",
        "ignored": "🦝".repeat(80_000),
        "payload": { "type": "token_count", "rate_limits": { "primary": { "used_percent": 42 }, "plan_type": "pro🦝" } }
    })
    .to_string();
    let split = record.rfind('🦝').unwrap() + 2;
    let text = format!("{record}\n{}", "x".repeat(64 * 1024 + split - record.len() - 1));
    let reading = fixture(text).read().await.unwrap();
    assert_eq!(reading.plan.as_deref(), Some("Pro🦝"));
    assert_eq!(reading.session.unwrap().percent, 42.0);
}

/// Codex fallback preserves the newest matching event even when its rate limits are unusable
#[rt::test]
async fn the_newest_event_counts_even_unusable() {
    let invalid = json!({ "type": "event_msg", "payload": { "type": "token_count", "rate_limits": { "unexpected": true } } });
    let w = fixture(format!("{}\n{invalid}\n", token_count(7)));
    assert_eq!(w.read().await, None, "an older reading in the same rollout must not replace the newest matching event");
    w.home.write("auth.json", json!({ "auth_mode": "chatgpt" }).to_string());
    assert_eq!(w.read().await, Some(AgentUsage { id: "codex".into(), available: true, stale: true, ..Default::default() }));
    let older = w.home.write("sessions/rollout-older.jsonl", format!("{}\n", token_count(19)));
    let at = FileTime::date;
    sync::utimes(&older, at(now() - 3_600_000), at(now() - 3_600_000)).unwrap();
    sync::utimes(&w.path, at(now()), at(now())).unwrap();
    assert_eq!(w.session_percent().await, Some(19.0), "the existing fallback to the next rollout still applies");
}
