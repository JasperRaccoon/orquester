//! Port of apps/daemon/src/agent-host/adapters/grok/replay.test.ts
//!
//! Replay tests: recorded scenarios folded through the normaliser, with the emitted `RuntimeEvent` sequence asserted.
use crate::assert_matches_re;
use crate::support::{absent, index_of, is, of, text};
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokEventStamp, GrokNormalizer, GrokNormalizerDeps};
use orq_agent_host_2::agent_host::orchestration::testing::create_test_clock;
use orq_agent_host_orchestration_2::agent_host::orchestration::liveness::{LivenessRegistryOptions, create_liveness_registry};
use orq_api_agent_chat_13::api_pkg::agent_chat::{BackgroundLiveness, RuntimeEvent};
use orq_html_preview_1::agent_host::adapters::grok::fixtures::{JsonRpcFrame, agent_frames, read_capture};
use orq_html_preview_1::agent_host::adapters::grok::testing::capture_driver::{DriveCaptureOptions, XAI_ROUTED_METHODS, drive_capture};
use rt::json;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// Fold one capture's agent frames through a fresh normaliser.
fn replay_events(file: &str, context_window: Option<i64>) -> Vec<RuntimeEvent> {
    let counter = Rc::new(Cell::new(0));
    let next = move || {
        counter.set(counter.get() + 1);
        counter.get()
    };
    let (stamps, uuids) = (next.clone(), next);
    let deps = GrokNormalizerDeps {
        thread_id: "thread-1".to_owned(),
        stamp: Rc::new(move || {
            let n = stamps();
            GrokEventStamp { event_id: format!("e{n}"), created_at: format!("2026-09-21T00:00:{:02}.000Z", n % 60) }
        }),
        uuid: Rc::new(move || format!("u{}", uuids())),
        active_turn_id: Rc::new(|| Some("turn-1".to_owned())),
        plan_host: PlanPathHost {
            platform: "linux".to_owned(),
            env: [("GROK_HOME".to_owned(), "~/daemon/agent-accounts/grok/<account-id>/home".to_owned())].into_iter().collect(),
        },
        launch_nonce: "replay".to_owned(),
        known_goal: None,
        now: None,
        debug: None,
    };
    let normalizer = GrokNormalizer::new(deps, "session-1");
    // What the session does after the handshake resolves `modelState.availableModels[]._meta.totalContextTokens`.
    normalizer.set_context_window(context_window);
    normalizer.begin_turn();
    agent_frames(&read_capture(file)).iter().flat_map(|frame| route(&normalizer, frame)).collect()
}
fn replay(file: &str, context_window: Option<i64>) -> Vec<Value> {
    replay_events(file, context_window).iter().map(json::to_value).collect()
}
fn route(normalizer: &GrokNormalizer, frame: &JsonRpcFrame) -> Vec<RuntimeEvent> {
    let params = frame.params.as_ref().unwrap_or(&Value::Null);
    match frame.method.as_deref() {
        Some("session/update") => normalizer.handle_session_update(params),
        Some(method) if XAI_ROUTED_METHODS.contains(method) => normalizer.handle_xai_notification(method, params),
        _ => vec![],
    }
}

/// 02 plain prompt: assistant text is one segment with a bounded delta stream
#[rt::test]
async fn plain_prompt_assistant_text_is_one_segment() {
    let events = replay("02-prompt-plain-text.ndjson", None);
    let assistant_items = |kind: &str| -> Vec<Value> {
        of(&events, kind).into_iter().filter(|event| event["payload"]["itemType"] == "assistant_message").collect()
    };
    let started = assistant_items("item.started");
    assert_eq!(started.len(), 1, "one assistant segment opened");
    assert_eq!(assistant_items("item.completed").len(), 0, "the segment is closed by endTurn, not by a frame");

    let deltas = of(&events, "content.delta");
    let of_kind = |kind: &str| -> Vec<&Value> { deltas.iter().filter(|event| event["payload"]["streamKind"] == kind).collect() };
    let (assistant, reasoning) = (of_kind("assistant_text"), of_kind("reasoning_text"));
    assert_eq!(assistant.iter().map(|event| text(&event["payload"]["delta"])).collect::<String>(), "OK");
    assert!(reasoning.len() > 5, "thought chunks stream as reasoning_text");
    // Reasoning is never attached to an assistant item.
    assert!(reasoning.iter().all(|event| absent(event, "itemId")));
    assert!(assistant.iter().all(|event| event["itemId"] == started[0]["itemId"]));
}

/// 02 plain prompt: EVERY chunk-driven meter row carries the window, not just the session's
#[rt::test]
async fn every_chunk_driven_meter_row_carries_the_window() {
    let usage = of(&replay("02-prompt-plain-text.ndjson", Some(500_000)), "thread.token-usage.updated");
    assert!(usage.len() > 1, "the capture streams many chunks, each with a running total");
    // The client keeps only the LATEST `context-window.updated` row, so one window-less row in the middle of a turn blanks the ring until the next
    // session-level emission: the flicker this pins shut.
    for row in &usage {
        assert_eq!(row["payload"]["usage"]["maxTokens"], 500_000, "a chunk row is a full reading, never a partial one");
        assert_eq!(row["payload"]["usage"]["compactsAutomatically"], true);
    }
}

/// a window nobody resolved is omitted rather than invented
#[rt::test]
async fn a_window_nobody_resolved_is_omitted() {
    let usage = of(&replay("02-prompt-plain-text.ndjson", None), "thread.token-usage.updated");
    assert!(!usage.is_empty(), "the capture still produces context readings");
    assert!(usage.iter().all(|row| absent(&row["payload"]["usage"], "maxTokens")));
}

/// 03 allow-once: the write tool is one item lifecycle, ending completed
#[rt::test]
async fn allow_once_the_write_tool_is_one_item_lifecycle() {
    let events = replay("03-permission-allow-once.ndjson", None);
    let is_item = |event: &&Value| {
        ["item.started", "item.updated", "item.completed"].contains(&text(&event["type"])) && text(&event["itemId"]).starts_with("call-")
    };
    assert!(events.iter().filter(is_item).count() >= 2, "the tool call produced at least a start and an end");
    let mut terminal = of(&events, "item.completed");
    terminal.retain(|event| event["itemId"] == "call-486f0cb1-3534-4c3c-a237-e7d938aaa418-0");
    assert_eq!(terminal.len(), 1);
    assert_eq!(terminal[0]["payload"]["status"], "completed");
    assert_eq!(terminal[0]["payload"]["itemType"], "file_change");
}

/// 03 allow-once: the session title arrives as thread.metadata.updated
#[rt::test]
async fn allow_once_the_session_title_arrives_as_metadata() {
    let named = of(&replay("03-permission-allow-once.ndjson", None), "thread.metadata.updated");
    let names: Vec<_> = named.iter().map(|event| text(&event["payload"]["name"])).collect();
    assert_eq!(names, ["Create notes.txt containing exactly hello"]);
}

/// 04 reject: the tool fails with the provider rejection detail
#[rt::test]
async fn reject_the_tool_fails_with_the_rejection_detail() {
    let mut failed = of(&replay("04-permission-reject.ndjson", None), "item.completed");
    failed.retain(|event| event["payload"]["status"] == "failed");
    assert_eq!(failed.len(), 1);
    assert!(rt::re!("rejected", "i").test(text(&failed[0]["payload"]["detail"])));
}

/// 05 Stop: the write its permission held is closed with the turn it cut — the CLI never answers it
#[rt::test]
async fn stop_closes_the_write_its_permission_held() {
    const WRITE: &str = "call-02831799-9eea-411d-8f2d-a4d739e7504f-0";
    let run = drive_capture("05-cancel-with-pending-permission.ndjson", DriveCaptureOptions {
        at_note: Some(Rc::new(|note, control| {
            if rt::re!("sending session/cancel notification").test(note) { control.interrupt() } else { vec![] }
        })),
        ..Default::default()
    });
    let events: Vec<Value> = run.events.iter().map(json::to_value).collect();
    let mut closed = of(&events, "item.completed");
    closed.retain(|row| row["itemId"] == WRITE);
    assert_eq!(closed.len(), 1, "closed once");
    let payload = &closed[0]["payload"];
    assert_eq!(json!([closed[0]["turnId"], payload["status"], payload["detail"]]), json!(["turn-1", "failed", "Stopped."]));
    let turn_end = events.iter().position(|event| is("turn.completed")(event) && event["turnId"] == "turn-1").expect("the turn settles");
    assert!(index_of(&events, &closed[0]) < turn_end, "before the turn it rides settles");
}

/// 07 plan mode: the plan file write becomes turn.proposed.completed once
#[rt::test]
async fn plan_mode_the_plan_file_write_becomes_one_proposal() {
    let proposals = of(&replay("07-plan-mode-exit-plan.ndjson", None), "turn.proposed.completed");
    assert_eq!(proposals.len(), 1, "deduped per turn");
    assert_matches_re!(text(&proposals[0]["payload"]["planMarkdown"]), r"^# Add `subtract` to `add\.js`");
}

/// 10 compact: auto_compact_completed becomes thread.state.changed
#[rt::test]
async fn compact_becomes_a_state_change() {
    let events = replay("10-compact-and-context.ndjson", None);
    let mut compacted = of(&events, "thread.state.changed");
    compacted.retain(|event| event["payload"]["state"] == "compacted");
    assert_eq!(compacted.len(), 1);
    assert_eq!(compacted[0]["payload"]["beforeTokens"], 22_462);
    assert_eq!(compacted[0]["payload"]["afterTokens"], 22_462);
    // The meter reads only its own rows, and no chunk follows `/compact`.
    let boundary = events.iter().position(|event| *event == compacted[0]).unwrap();
    let readings: Value = of(&events[boundary..], "thread.token-usage.updated").iter().map(|row| row["payload"]["usage"]["usedTokens"].clone()).collect();
    assert_eq!(readings, json!([22_462]));
}

/// 11 background task: the roster and the tool-call join produce one task.started
#[rt::test]
async fn background_task_roster_and_tool_call_produce_one_start() {
    let events = replay("11-background-task.ndjson", None);
    let started = of(&events, "task.started");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0]["payload"]["taskId"], "01a0c1a7-3335-7fc3-894b-56f0bb60a6db");
    assert_eq!(started[0]["payload"]["agentKind"], "background");
    assert_eq!(started[0]["payload"]["toolUseId"], "call-3bd55661-e57d-41e1-a207-08f14c96b78c-0");
    // Nothing ended it in the 22 s the capture watched (the `sleep 25` outlived it, observation 29), and nobody polled it, which is exactly why the
    // adapter must close it on session exit.
    assert_eq!(of(&events, "task.completed").len(), 0);
}

/// 11 background task: the shell is live work — monitoring — in the real registry, never ended by silence
#[rt::test]
async fn background_task_the_shell_is_live_work() {
    // Every task row of a Grok shell names the shell itself as its `agentId`; the registry once read that as "a subagent's own shell" and dropped it,
    // so a dev server left running neither read "monitoring" nor held a deploy.
    let clock = create_test_clock(0);
    let registry = create_liveness_registry(LivenessRegistryOptions { clock: Some(clock.clone()), probe: None });
    for event in &replay_events("11-background-task.ndjson", None) {
        registry.observe(event);
    }
    assert_eq!(registry.liveness("thread-1"), Some(BackgroundLiveness::Monitoring));
    assert_eq!(registry.live_agent_count("thread-1"), 0);
    // A quiet shell is not a finished one (2026-10-23): ten silent minutes end nothing. Only a shell no adapter can answer for is bounded, by hours.
    clock.set(600_000);
    assert_eq!(registry.liveness("thread-1"), Some(BackgroundLiveness::Monitoring), "silence is not an end");
    // The adapter checks the shell's own process: once it is gone, so is the row.
    registry.set_probe(Some(Rc::new(|_, _| Some(false))));
    assert_eq!(registry.liveness("thread-1"), None, "its process is gone");
}

/// hooks on the private channel become hook.started / hook.completed pairs
#[rt::test]
async fn hooks_on_the_private_channel_become_pairs() {
    let events = replay("02-prompt-plain-text.ndjson", None);
    let (started, completed) = (of(&events, "hook.started"), of(&events, "hook.completed"));
    assert!(started.len() >= 2, "user_prompt_submit and stop both ran");
    assert_eq!(completed.len(), started.len());
    assert!(completed.iter().all(|event| event["payload"]["outcome"] == "success"));
}
