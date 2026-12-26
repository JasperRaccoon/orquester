//! Port of apps/daemon/src/agent-host/adapters/claude/fixtures.ts
//!
//! Claude adapter: the fixture replay harness (spec §9).
//!
//! `apps/daemon/test/fixtures/claude/*.ndjson` is real traffic captured from the CLI. This module replays one of those files through
//! [`ClaudeNormalizer`] exactly as the live session would drive it, so a replay test asserts the normalised `RuntimeEvent` sequence
//! against reality rather than against the design's guesses. Shared by the adapter replay and lifecycle tests; it panics on a bad fixture.
use super::normalize::{ClaudeNormalizer, ClaudeTurnStart, NormalizerOptions};
use claude_sdk::SDKMessage;
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen};
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeEvent;
use rt::date::Date;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::rc::Rc;

/// Where the captures are.
pub const CLAUDE_FIXTURES_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../daemon/test/fixtures/claude");

/// What one line of a capture holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FixtureLineKind {
    #[serde(rename = "sdk-message")]
    SdkMessage,
    #[serde(rename = "input")]
    Input,
    #[serde(rename = "canUseTool")]
    CanUseTool,
    #[serde(rename = "canUseToolResult")]
    CanUseToolResult,
    #[serde(rename = "control")]
    Control,
    #[serde(rename = "note")]
    Note,
}

/// One line of a capture.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FixtureLine {
    #[serde(default)]
    pub t: f64,
    pub kind: FixtureLineKind,
    #[serde(default)]
    pub data: Value,
}

/// The lines of one capture (`01-init-plain-text.ndjson`), blank ones skipped.
#[track_caller]
pub fn read_claude_fixture(name: &str) -> Vec<FixtureLine> {
    let path = format!("{CLAUDE_FIXTURES_DIR}/{name}");
    let raw = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let lines = raw.split('\n').filter(|line| !rt::str16::trim(line).is_empty());
    lines.map(|line| json::parse_as(line).unwrap_or_else(|error| panic!("{path}: {}", error.message()))).collect()
}

struct FixedClock {
    iso: String,
}
impl Clock for FixedClock {
    fn now(&self) -> Date {
        Date::parse(&self.iso)
    }
    fn now_iso(&self) -> String {
        self.iso.clone()
    }
}

/// A clock that never moves, so a replay is byte-stable (§9). `None` is `2026-09-21T00:00:00.000Z`.
pub fn fixed_clock(iso: Option<&str>) -> Rc<dyn Clock> {
    Rc::new(FixedClock { iso: iso.unwrap_or("2026-09-21T00:00:00.000Z").to_owned() })
}

#[derive(Default)]
struct CountingIds {
    events: Cell<i64>,
    messages: Cell<i64>,
    uuids: Cell<i64>,
}
fn next(counter: &Cell<i64>) -> i64 {
    counter.set(counter.get() + 1);
    counter.get()
}
impl IdGen for CountingIds {
    fn event_id(&self) -> String {
        format!("ev-{}", next(&self.events))
    }
    fn message_id(&self, prefix: &str) -> String {
        format!("{prefix}-{}", next(&self.messages))
    }
    fn uuid(&self) -> String {
        format!("uuid-{}", next(&self.uuids))
    }
}

/// Counting id generators (`ev-1`, `<prefix>-1`, `uuid-1`), one counter per kind, so a replay is byte-stable (§9).
pub fn counting_ids() -> Rc<dyn IdGen> {
    Rc::new(CountingIds::default())
}

/// What [`replay_claude_fixture`] gives.
pub struct ReplayResult {
    pub events: Vec<RuntimeEvent>,
    pub normalizer: ClaudeNormalizer,
}

/// Replay one capture on the thread `thread-fixture`. `input` lines open a turn (the harness stamps the turn id as the message uuid,
/// exactly as `send_turn` does). SDK callbacks are exercised through the real session in the lifecycle tests.
#[track_caller]
pub fn replay_claude_fixture(name: &str) -> ReplayResult {
    let normalizer = ClaudeNormalizer::new(NormalizerOptions::new("thread-fixture", fixed_clock(None), counting_ids()));
    let mut events: Vec<RuntimeEvent> = Vec::new();
    for line in read_claude_fixture(name) {
        match line.kind {
            FixtureLineKind::Input => {
                let uuid = json::get_str(&line.data, &["uuid"]);
                let turn_id = uuid.map_or_else(|| format!("turn-{}", events.len()), str::to_owned);
                let anchor_uuid = Some(turn_id.clone());
                events.extend(normalizer.begin_turn(ClaudeTurnStart { turn_id, anchor_uuid, ..Default::default() }));
            }
            FixtureLineKind::SdkMessage => events.extend(normalizer.handle_message(&SDKMessage::new(line.data))),
            FixtureLineKind::CanUseTool | FixtureLineKind::CanUseToolResult | FixtureLineKind::Control | FixtureLineKind::Note => {}
        }
    }
    ReplayResult { events, normalizer }
}

/// Each event's `type`.
pub fn event_types(events: &[RuntimeEvent]) -> Vec<&'static str> {
    events.iter().map(|event| event.body.event_type().as_str()).collect()
}
