//! Port of apps/daemon/src/agent-host/adapters/codex/units.test.ts
//!
//! The Codex adapter's pure logic: the item classifier, the usage accumulator, the probe's shaping and the event queue's drop rule.
use crate::support::{cwd, model};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::ThreadTokenUsageUpdatedNotification;
use orq_adapter_codex_3::agent_host::adapters::codex::usage::{CodexUsageTracker, CompleteTurnOptions, usage_windows_from_rate_limits};
use orq_adapter_codex_4::agent_host::adapters::codex::items::classify_item;
use orq_adapter_codex_5::agent_host::adapters::codex::modes::normalise_skill_mentions;
use orq_adapter_codex_6::agent_host::adapters::codex::create_codex_adapter;
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockCodexServer, MockConfig, RawFrame, create_fake_context, write_mock_codex_server};
use orq_adapters_1::agent_host::adapters::event_queue::{AsyncEventQueue, EventQueueOptions};
use orq_agent_host_boxes_1::agent_host::adapter::{AgentAdapter, RefreshSnapshotInput, StartSessionInput};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AccountHomeKind, CanonicalItemType, ProviderSnapshot, ProviderUsageWindow, ProviderUsageWindowKind, RuntimeEvent, RuntimeItemStatus,
    RuntimeMode, TurnTokenUsage, TurnTokenUsageStatus,
};
use rt::fs::{RmOptions, sync};
use rt::{Env, env, json, os, path};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

// item classification — typed on the generated discriminants

/// {dynamicToolCall, collabAgentToolCall, webSearch, imageView, sleep} → its item type
#[test]
fn an_item_is_classified_by_its_type() {
    let cases = [
        (
            json!({
                "type": "dynamicToolCall", "id": "i", "namespace": null, "tool": "t", "arguments": {}, "status": "completed", "contentItems": null,
                "success": true, "durationMs": 1
            }),
            CanonicalItemType::DynamicToolCall,
        ),
        (
            json!({
                "type": "collabAgentToolCall", "id": "i", "tool": "spawnAgent", "status": "inProgress", "senderThreadId": "a", "receiverThreadIds": [],
                "prompt": null, "model": null, "reasoningEffort": null, "agentsStates": {}
            }),
            CanonicalItemType::CollabAgentToolCall,
        ),
        (json!({ "type": "webSearch", "id": "i", "query": "q", "action": null, "results": null }), CanonicalItemType::WebSearch),
        (json!({ "type": "imageView", "id": "i", "path": "/a.png" }), CanonicalItemType::ImageView),
        (json!({ "type": "sleep", "id": "i", "durationMs": 1000 }), CanonicalItemType::Unknown),
    ];
    for (item, item_type) in cases {
        let classified = classify_item(&item, None);
        assert_eq!(classified.item_type, item_type, "{item}");
        assert_eq!(classified.unknown_type, None, "{item}");
    }
}

/// an MCP App call keeps its result bounded: image bytes, base64 blobs and oversized text never reach the log
#[test]
fn an_mcp_app_call_keeps_its_result_bounded() {
    let png = format!("{:A<20000}", "iVBORw0KGgo");
    let item = json!({
        "type": "mcpToolCall", "id": "call-app-1", "server": "apps", "tool": "show_widget", "status": "completed", "arguments": { "blob": png },
        "appContext": { "connectorId": "apps", "linkId": null, "resourceUri": "ui://apps/widget.html", "appName": null, "actionName": null },
        "pluginId": null, "readOnlyHint": true,
        "result": {
            "content": [
                { "type": "text", "text": "shown" },
                { "type": "image", "data": png, "mimeType": "image/png" },
                { "type": "text", "text": format!("chart: {png} (end)") },
                { "type": "text", "text": "x".repeat(200_000) }
            ],
            "structuredContent": { "n": 1, "preview": format!("data:image/png;base64,{png}") },
            "_meta": null
        },
        "error": null, "durationMs": 5
    });
    let data = classify_item(&item, None).data.unwrap();
    let content = &data["result"]["content"];
    assert_eq!(content[0], json!({ "type": "text", "text": "shown" }), "the app's own text stays whole");
    assert_eq!(content[1], json!({ "type": "image", "mimeType": "image/png", "omittedBytes": 15_000 }));
    assert_eq!(content[2]["text"], "chart: [base64 omitted: 15000 bytes] (end)");
    assert!(content[3]["text"].as_str().unwrap().len() < 70_000);
    assert_eq!(data["result"]["structuredContent"]["n"], 1);
    assert_eq!(data["result"]["structuredContent"]["preview"], "[image/png;base64 omitted: 15000 bytes]");
    assert_eq!(data["arguments"], json!({ "blob": png }), "the call's arguments are kept as the agent wrote them");
    assert!(json::stringify(&data).len() < 100_000);
}

/// collabAgentToolCall's `interrupted` has no RuntimeItemStatus, so it settles failed
#[test]
fn an_interrupted_collab_agent_tool_call_settles_failed() {
    let classified = classify_item(
        &json!({
            "type": "collabAgentToolCall", "id": "i", "tool": "spawnAgent", "status": "interrupted", "senderThreadId": "a", "receiverThreadIds": [],
            "prompt": null, "model": null, "reasoningEffort": null, "agentsStates": {}
        }),
        None,
    );
    assert_eq!(classified.status, Some(RuntimeItemStatus::Failed));
}

/// the answer carries its phase the same way, and no phase means no marker
#[test]
fn the_answer_carries_its_phase_the_same_way_and_no_phase_means_no_marker() {
    let agent_message = |phase: Value| {
        let item = json!({
            "type": "agentMessage", "id": "i", "text": "It listens on port 8080.", "phase": phase, "memoryCitation": null, "delivery": null,
            "questions": null
        });
        classify_item(&item, None)
    };
    let answer = agent_message(json!("final_answer"));
    assert_eq!(answer.data.unwrap()["phase"], "final_answer");
    assert_eq!(answer.detail.as_deref(), Some("final_answer"));
    let unphased = agent_message(Value::Null);
    assert_eq!(unphased.data.unwrap().get("phase"), Some(&Value::Null));
    assert_eq!(unphased.detail, None);
}

/// an item type from a newer protocol is reported, never silently mis-bucketed
#[test]
fn an_item_type_from_a_newer_protocol_is_reported_never_silently_mis_bucketed() {
    let classified = classify_item(&json!({ "type": "somethingNew", "id": "i" }), None);
    assert_eq!(classified.item_type, CanonicalItemType::Unknown);
    assert_eq!(classified.unknown_type.as_deref(), Some("somethingNew"));
}

// token usage — the delta is two reported totals, not a sum of `last`

/// `{ totalTokens, inputTokens, …, reasoningOutputTokens }`.
fn breakdown(total: i64, input: i64, cached: i64, cache_write: i64, output: i64, reasoning: i64) -> Value {
    json!({
        "totalTokens": total, "inputTokens": input, "cachedInputTokens": cached, "cacheWriteInputTokens": cache_write, "outputTokens": output,
        "reasoningOutputTokens": reasoning
    })
}

fn notification(turn_id: &str, total: Value, last: Value, window: Option<i64>) -> ThreadTokenUsageUpdatedNotification {
    let usage = json!({ "total": total, "last": last, "modelContextWindow": window });
    json::from_value(json!({ "threadId": "t", "turnId": turn_id, "tokenUsage": usage })).unwrap()
}

fn usage_with_last(turn_id: &str, total: i64, input: i64, output: i64, last: (i64, i64)) -> ThreadTokenUsageUpdatedNotification {
    notification(turn_id, breakdown(total, input, 0, 0, output, 0), breakdown(last.0, 1, 0, 0, 0, last.1), Some(258_400))
}

fn usage_of(turn_id: &str, total: i64, input: i64, output: i64) -> ThreadTokenUsageUpdatedNotification {
    usage_with_last(turn_id, total, input, output, (1, 0))
}

fn complete(usage: &CodexUsageTracker, turn_id: &str) -> TurnTokenUsage {
    usage.complete_turn(turn_id, CompleteTurnOptions::default())
}

/// measures the window against the LAST model call, not the thread total
#[test]
fn measures_the_window_against_the_last_model_call_not_the_thread_total() {
    // `total` is the whole thread's spend and grows without bound; the context is what the most recent call actually carried, minus the reasoning it
    // emitted (which the server drops from the next request): the same arithmetic Codex's own TUI does.
    let usage = CodexUsageTracker::new();
    let snapshot = usage.observe(&usage_with_last("turn-1", 1_000_000, 900_000, 100_000, (120_000, 4_000)));
    assert_eq!(snapshot.used_tokens, 116_000);
    assert_eq!(snapshot.max_tokens, Some(258_400));
    assert_eq!(snapshot.total_processed_tokens, Some(1_000_000), "the thread total is the processed figure");
    assert_eq!(snapshot.compacts_automatically, Some(true));
}

/// never reports a negative window and drops a processed total below the used one
#[test]
fn never_reports_a_negative_window_and_drops_a_processed_total_below_the_used_one() {
    let usage = CodexUsageTracker::new();
    let snapshot = usage.observe(&usage_with_last("turn-1", 500, 400, 100, (500, 900)));
    assert_eq!(snapshot.used_tokens, 0);
    assert_eq!(snapshot.total_processed_tokens, Some(500));

    let equal = usage.observe(&usage_with_last("turn-2", 500, 400, 100, (500, 0)));
    assert_eq!(equal.used_tokens, 500);
    assert_eq!(equal.total_processed_tokens, None, "a processed total that is not more than the used one says nothing");
}

/// the turn delta is the last observed total minus the one at turn start
#[test]
fn the_turn_delta_is_the_last_observed_total_minus_the_one_at_turn_start() {
    let usage = CodexUsageTracker::new();
    usage.begin_turn("turn-1");
    // Several notifications per turn: three to five in the real captures.
    usage.observe(&usage_of("turn-1", 500, 450, 50));
    usage.observe(&usage_of("turn-1", 900, 800, 100));
    let first = complete(&usage, "turn-1");
    assert_eq!(first.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!((first.input_tokens, first.output_tokens), (Some(800), Some(100)));

    usage.begin_turn("turn-2");
    usage.observe(&usage_of("turn-2", 1500, 1300, 200));
    let second = complete(&usage, "turn-2");
    assert_eq!(second.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!((second.input_tokens, second.output_tokens), (Some(500), Some(100)), "the second turn does not re-count the first");
}

/// a turn with no observation settles unavailable
#[test]
fn a_turn_with_no_observation_settles_unavailable() {
    let usage = CodexUsageTracker::new();
    usage.begin_turn("turn-1");
    let settled = complete(&usage, "turn-1");
    assert_eq!(settled.usage_status, TurnTokenUsageStatus::Unavailable);
    assert!(!settled.has_subagents);
}

/// clamps the cache subsets into inputTokens and reasoning into outputTokens
#[test]
fn clamps_the_cache_subsets_into_input_tokens_and_reasoning_into_output_tokens() {
    let usage = CodexUsageTracker::new();
    usage.begin_turn("turn-1");
    usage.observe(&notification("turn-1", breakdown(120, 10, 500, 500, 5, 900), breakdown(0, 0, 0, 0, 0, 0), None));
    let settled = complete(&usage, "turn-1");
    assert_eq!(settled.cached_input_tokens, Some(10));
    assert_eq!(settled.cache_creation_tokens, Some(10));
    assert_eq!(settled.reasoning_tokens, Some(5));
}

/// a usage row for a turn that was never begun does not attribute the whole thread to it
#[test]
fn a_usage_row_for_a_turn_that_was_never_begun_does_not_attribute_the_whole_thread_to_it() {
    let usage = CodexUsageTracker::new();
    usage.observe(&usage_of("earlier", 5000, 4500, 500));
    // A compaction turn the server started on its own, so `begin_turn` never ran for it. The baseline is the thread total as it stood a moment before,
    // NOT zero, which would charge this turn the whole thread.
    usage.observe(&usage_of("compaction", 5500, 4500, 1000));
    let settled = complete(&usage, "compaction");
    assert_eq!(settled.usage_status, TurnTokenUsageStatus::Complete);
    assert_eq!(settled.input_tokens, Some(0), "the 4500 input tokens were the EARLIER turn's");
    assert_eq!(settled.output_tokens, Some(500), "only the 500 this turn added");
}

/// falls back to `total - last` when a turn is the very first observation
#[test]
fn falls_back_to_total_minus_last_when_a_turn_is_the_very_first_observation() {
    // A resume that missed `turn/started`: no previous observation exists, so the server's own per-call delta is the only honest baseline.
    let usage = CodexUsageTracker::new();
    usage.observe(&notification("resumed", breakdown(5000, 4000, 0, 0, 1000, 0), breakdown(300, 200, 0, 0, 100, 0), Some(258_400)));
    let settled = complete(&usage, "resumed");
    assert_eq!(settled.input_tokens, Some(200), "this model call's input, not the thread's 4000");
    assert_eq!(settled.output_tokens, Some(100));
}

/// never reports a negative count when the provider resets after a compaction
#[test]
fn never_reports_a_negative_count_when_the_provider_resets_after_a_compaction() {
    let usage = CodexUsageTracker::new();
    usage.begin_turn("turn-1");
    usage.observe(&usage_of("turn-1", 5000, 4500, 500));
    usage.begin_turn("turn-2");
    usage.observe(&usage_of("turn-2", 100, 90, 10));
    let settled = complete(&usage, "turn-2");
    assert_eq!((settled.input_tokens, settled.output_tokens), (Some(0), Some(0)));
}

// rate limits

/// The windows of a weekly primary at 30%, with the fields given replaced.
fn windows(changes: Value) -> Vec<ProviderUsageWindow> {
    let mut snapshot = json!({
        "limitId": "codex", "limitName": null, "normalModelSlug": null,
        "primary": { "usedPercent": 30, "windowDurationMins": 10_080, "resetsAt": 1_790_220_221 },
        "secondary": null, "credits": null, "individualLimit": null, "spendControlReached": false, "planType": "pro", "rateLimitReachedType": null
    });
    let Value::Object(changes) = changes else { panic!("not fields: {changes}") };
    snapshot.as_object_mut().unwrap().extend(changes);
    usage_windows_from_rate_limits(&json::from_value(snapshot).unwrap())
}

fn secondary() -> Value {
    json!({ "usedPercent": 12, "windowDurationMins": 300, "resetsAt": null })
}

/// gives every window a stable id derived from limitId so a sparse update merges
#[test]
fn gives_every_window_a_stable_id_derived_from_limit_id_so_a_sparse_update_merges() {
    let windows = windows(json!({ "secondary": secondary(), "limitId": "codex-fast" }));
    assert_eq!(windows.iter().map(|window| window.id.as_str()).collect::<Vec<_>>(), ["codex-fast:primary", "codex-fast:secondary"]);
}

/// classifies 10080 minutes as weekly and 300 as a session window
#[test]
fn classifies_10080_minutes_as_weekly_and_300_as_a_session_window() {
    let windows = windows(json!({ "secondary": secondary() }));
    assert_eq!(windows[0].kind, ProviderUsageWindowKind::Weekly);
    assert_eq!(windows[1].kind, ProviderUsageWindowKind::Session);
}

/// converts the epoch-second reset into an ISO stamp, and omits an absent one
#[test]
fn converts_the_epoch_second_reset_into_an_iso_stamp_and_omits_an_absent_one() {
    let windows = json::to_value(&windows(json!({ "secondary": secondary() })));
    assert_eq!(windows[0]["resetsAt"], "2026-09-24T03:23:41.000Z");
    assert!(windows[1].get("resetsAt").is_none());
}

/// keeps a window whose reset no date can hold, without the reset
#[test]
fn keeps_a_window_whose_reset_no_date_can_hold_without_the_reset() {
    let windows = json::to_value(&windows(json!({ "primary": { "usedPercent": 30, "windowDurationMins": 10_080, "resetsAt": 1_790_220_221_000_000_i64 } })));
    assert_eq!(windows[0]["usedPercent"], 30);
    assert!(windows[0].get("resetsAt").is_none());
}

/// falls back to `codex` when limitId is null
#[test]
fn falls_back_to_codex_when_limit_id_is_null() {
    assert_eq!(windows(json!({ "limitId": null }))[0].id, "codex:primary");
}

/// clamps a percentage outside 0–100
#[test]
fn clamps_a_percentage_outside_0_to_100() {
    let windows = windows(json!({ "primary": { "usedPercent": 140, "windowDurationMins": 10_080, "resetsAt": null } }));
    assert_eq!(json::to_value(&windows)[0]["usedPercent"], 100);
}

// skill mentions are normalised to `$name`

/// rewrites any currency symbol, because that is where $ sits on other layouts
#[test]
fn rewrites_any_currency_symbol_because_that_is_where_the_dollar_sits_on_other_layouts() {
    assert_eq!(normalise_skill_mentions("run €review please"), "run $review please");
    assert_eq!(normalise_skill_mentions("£deep-dive"), "$deep-dive");
    assert_eq!(normalise_skill_mentions("¥a:b_c"), "$a:b_c");
}

/// leaves a currency AMOUNT as prose
#[test]
fn leaves_a_currency_amount_as_prose() {
    for text in ["it costs €50", "about $1.5k", "£20", "¥300", "$4e5"] {
        assert_eq!(normalise_skill_mentions(text), text);
    }
}

/// leaves an already-correct mention and a mid-token symbol alone
#[test]
fn leaves_an_already_correct_mention_and_a_mid_token_symbol_alone() {
    assert_eq!(normalise_skill_mentions("$review"), "$review");
    assert_eq!(normalise_skill_mentions("a€b"), "a€b");
}

/// The adapter over a mock of its own.
struct AdapterRig {
    adapter: Rc<dyn AgentAdapter>,
    raw_frames: Rc<RefCell<Vec<RawFrame>>>,
    server: MockCodexServer,
    extra_dirs: RefCell<Vec<String>>,
}
impl AdapterRig {
    async fn new() -> Self {
        let server = write_mock_codex_server(MockConfig::default()).unwrap();
        let bin = server.bin.clone();
        let fake = create_fake_context(move |context| {
            context.resolve_bin = Rc::new(move |_| {
                let bin = bin.clone();
                Box::pin(async move { Ok(Some(bin)) })
            });
            context.build_env = Rc::new(|input| {
                Ok(Env::from([
                    ("PATH".to_owned(), env::get("PATH").unwrap_or_default()),
                    ("HOME".to_owned(), os::homedir()),
                    ("CODEX_HOME".to_owned(), input.home.path),
                ]))
            });
        });
        let adapter = create_codex_adapter(fake.context).await.unwrap();
        Self { adapter, raw_frames: fake.raw_frames, server, extra_dirs: RefCell::default() }
    }
    /// What the next probe finds: the bin is another mock's from now on.
    fn next_probe(&self, config: MockConfig) {
        let replacement = write_mock_codex_server(config).unwrap();
        self.extra_dirs.borrow_mut().push(replacement.dir.clone());
        sync::write_file(&self.server.bin, sync::read_file(&replacement.bin).unwrap()).unwrap();
    }
    async fn refresh(&self, cwd: &str) -> ProviderSnapshot {
        self.adapter.refresh_snapshot(RefreshSnapshotInput { cwd: Some(cwd.to_owned()), ..Default::default() }).await.unwrap()
    }
}
impl Drop for AdapterRig {
    fn drop(&mut self) {
        for dir in self.extra_dirs.take().iter().chain([&self.server.dir]) {
            let _ = sync::rm(dir, RmOptions { recursive: true, force: true, ..Default::default() });
        }
    }
}

// CODEX_HOME reaches the provider as an absolute path

/// expands tilde homes and preserves an absolute account home on session start
#[rt::test]
async fn expands_tilde_homes_and_preserves_an_absolute_account_home_on_session_start() {
    let r = AdapterRig::new().await;
    r.refresh(&cwd()).await;
    let homes = [
        ("~", os::homedir()),
        ("~/.codex_work", path::join(&[&os::homedir(), ".codex_work"])),
        ("/var/lib/x/.codex", "/var/lib/x/.codex".to_owned()),
    ];
    for (home, expected) in homes {
        let home = AccountHome { kind: AccountHomeKind::System, account_id: None, path: home.to_owned() };
        r.adapter.start_session(StartSessionInput::new("home-test", cwd(), home, model("gpt-5.5"), RuntimeMode::ApprovalRequired)).await.unwrap();
        let initialized = r.raw_frames.borrow().iter().filter_map(|raw| raw.frame["frame"]["result"].get("codexHome").cloned()).next_back();
        assert_eq!(initialized, Some(json!(expected)));
    }
    r.adapter.stop_all().await.unwrap();
}

// public provider snapshots

fn skill_names(skills: &Value) -> Vec<Value> {
    skills.as_array().unwrap().iter().map(|skill| skill["name"].clone()).collect()
}

/// an empty probe preserves the cached model and skills, including its cwd overlay
#[rt::test]
async fn an_empty_probe_preserves_the_cached_model_and_skills_including_its_cwd_overlay() {
    let r = AdapterRig::new().await;
    r.refresh(&cwd()).await;
    r.next_probe(MockConfig { empty_catalog: Some(true), ..Default::default() });
    let snapshot = json::to_value(&r.refresh(&cwd()).await);
    let models: Vec<_> = snapshot["models"].as_array().unwrap().iter().map(|model| model["slug"].clone()).collect();
    assert_eq!(models, ["gpt-5.5"]);
    assert_eq!(skill_names(&snapshot["skills"]), ["demo"]);
    let overlay = snapshot["workspaceSnapshots"].as_array().unwrap().iter().find(|entry| entry["cwd"] == cwd().as_str()).unwrap();
    assert_eq!(skill_names(&overlay["skills"]), ["demo"]);
    r.adapter.stop_all().await.unwrap();
}

/// re-probing a cwd replaces its skills without duplicating its overlay
#[rt::test]
async fn re_probing_a_cwd_replaces_its_skills_without_duplicating_its_overlay() {
    let r = AdapterRig::new().await;
    r.refresh(&cwd()).await;
    r.next_probe(MockConfig { skill_name: Some("updated".to_owned()), ..Default::default() });
    let snapshot = json::to_value(&r.refresh(&cwd()).await);
    let overlays: Vec<_> =
        snapshot["workspaceSnapshots"].as_array().unwrap().iter().map(|entry| json!([entry["cwd"], skill_names(&entry["skills"])])).collect();
    assert_eq!(overlays, [json!([cwd(), ["updated"]])]);
    r.adapter.stop_all().await.unwrap();
}

/// retains the most recent 16 cwd overlays and evicts the oldest
#[rt::test]
async fn retains_the_most_recent_16_cwd_overlays_and_evicts_the_oldest() {
    let r = AdapterRig::new().await;
    let cwds: Vec<String> = (0..17).map(|index: i32| path::join(&[&r.server.dir, &index.to_string()])).collect();
    let mut snapshot = Value::Null;
    for cwd in &cwds {
        crate::support::mkdirs(cwd);
        snapshot = json::to_value(&r.refresh(cwd).await);
    }
    let kept: Vec<_> = snapshot["workspaceSnapshots"].as_array().unwrap().iter().map(|entry| entry["cwd"].as_str().unwrap()).collect();
    assert_eq!(kept, cwds[1..]);
    r.adapter.stop_all().await.unwrap();
}

// the adapter event queue

fn warning(id: &str) -> RuntimeEvent {
    json::from_value(json!({ "type": "runtime.warning", "eventId": id, "threadId": "t", "createdAt": "x", "payload": { "message": id } })).unwrap()
}

/// `(await iterator.next()).value?.eventId`; `None` is `done`.
async fn next_id(queue: &AsyncEventQueue<RuntimeEvent>) -> Option<String> {
    queue.next().await.map(|event| event.base.event_id)
}

/// delivers buffered values in order, then live ones
#[rt::test]
async fn delivers_buffered_values_in_order_then_live_ones() {
    let queue: Rc<AsyncEventQueue<RuntimeEvent>> = Rc::default();
    queue.push(warning("a"));
    queue.push(warning("b"));
    assert_eq!(next_id(&queue).await.as_deref(), Some("a"));
    assert_eq!(next_id(&queue).await.as_deref(), Some("b"));
    let consumer = queue.clone();
    let pending = rt::spawn(async move { next_id(&consumer).await });
    queue.push(warning("c"));
    assert_eq!(pending.await.as_deref(), Some("c"));
    queue.close();
}

/// past its cap the queue drops the oldest values and reports each drop
#[rt::test]
async fn past_its_cap_the_queue_drops_the_oldest_values_and_reports_each_drop() {
    let drops: Rc<RefCell<Vec<usize>>> = Rc::default();
    let seen = drops.clone();
    let queue = AsyncEventQueue::new(EventQueueOptions::on_drop(move |dropped| seen.borrow_mut().push(dropped)));
    for value in 0..10_002 {
        queue.push(value);
    }
    queue.close();
    let mut kept = Vec::new();
    while let Some(value) = queue.next().await {
        kept.push(value);
    }
    assert_eq!(*drops.borrow(), [1, 1]);
    assert_eq!((kept.len(), kept.first(), kept.last()), (10_000, Some(&2), Some(&10_001)));
}

/// close releases a parked consumer and is idempotent
#[rt::test]
async fn close_releases_a_parked_consumer_and_is_idempotent() {
    let queue: Rc<AsyncEventQueue<RuntimeEvent>> = Rc::default();
    let consumer = queue.clone();
    let pending = rt::spawn(async move { next_id(&consumer).await });
    queue.close();
    queue.close();
    assert_eq!(pending.await, None);
    assert_eq!(next_id(&queue).await, None);
    queue.push(warning("late"));
    assert_eq!(next_id(&queue).await, None);
}
