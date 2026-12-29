//! Port of apps/daemon/src/agent-host/adapters/codex/replay.test.ts
//!
//! Replay tests against the REAL recorded traffic: every fixture in `apps/daemon/test/fixtures/codex/` is fed through the normaliser
//! exactly as the transport would deliver it, and the emitted `RuntimeEvent` sequence is asserted. These are the tests that catch a protocol
//! drift the type system cannot: a field that moved, a notification that stopped firing, a shape that only the live CLI produces.
use super::super::test_support::{find, fixture_names, normaliser, notifications, notify, payload, read_fixture, type_of, types};
use super::*;

fn replay(name: &str) -> Vec<RuntimeEventDraft> {
    let normaliser = normaliser();
    notifications(name).iter().flat_map(|(method, params)| notify(&normaliser, method, params)).collect()
}

/// The payloads of every event of this type.
fn payloads(events: &[RuntimeEventDraft], r#type: &str) -> Vec<Value> {
    events.iter().filter(|event| type_of(event) == r#type).map(payload).collect()
}

fn text_of(value: &Value) -> String {
    value.as_str().unwrap_or_else(|| panic!("not a string: {value}")).to_owned()
}

fn item_id(draft: &RuntimeEventDraft) -> String {
    draft.item_id.clone().expect("an item id")
}

// No item is left dangling inProgress

/// Pair `item.started` / `item.completed` by `itemId`: what stays open.
fn dangling_items(name: &str) -> Vec<String> {
    let mut open: IndexSet<String> = IndexSet::new();
    for draft in replay(name) {
        match type_of(&draft).as_str() {
            "item.started" => {
                open.insert(item_id(&draft));
            }
            "item.completed" => {
                open.shift_remove(&item_id(&draft));
            }
            _ => {}
        }
    }
    open.into_iter().collect()
}

/// "every capture that ends with a settled turn closes all its items"
#[test]
fn every_settled_capture_closes_its_items() {
    // `14-…` is SIGTERM with no closing provider frame; the session's test owns exit cleanup.
    let settled = fixture_names().into_iter().filter(|name| !name.starts_with("14-"));
    let left_open: IndexMap<String, Vec<String>> =
        settled.map(|name| (name.clone(), dangling_items(&name))).filter(|(_, dangling)| !dangling.is_empty()).collect();
    assert!(left_open.is_empty(), "{left_open:?}");
}

// 01 initialize, thread start, one text turn

const TEXT_TURN: &str = "01-initialize-thread-start-text-turn.ndjson";

/// "emits thread.started with the provider thread id from its notification"
#[test]
fn emits_thread_started() {
    let started = &payloads(&replay(TEXT_TURN), "thread.started")[0];
    assert_eq!(started["providerThreadId"], "01a0c19e-a2ec-7bc0-bb96-49a226d1fb15");
}

/// "streams the assistant answer as content.delta {assistant_text}"
#[test]
fn streams_the_answer() {
    let mut deltas = payloads(&replay(TEXT_TURN), "content.delta");
    deltas.retain(|delta| delta["streamKind"] == "assistant_text");
    assert!(!deltas.is_empty(), "the corpus streams agentMessage deltas");
    let text: String = deltas.iter().map(|delta| text_of(&delta["delta"])).collect();
    assert_eq!(text, "391");
}

/// "emits turn.started then turn.completed with a complete token usage"
#[test]
fn emits_the_turn_with_its_usage() {
    let events = replay(TEXT_TURN);
    let order: Vec<String> = types(&events).into_iter().filter(|kind| kind == "turn.started" || kind == "turn.completed").take(2).collect();
    assert_eq!(order, ["turn.started", "turn.completed"]);
    let completed = &payloads(&events, "turn.completed")[0];
    assert_eq!(completed["state"], "completed");
    // `turn/completed` carries NO usage on the wire; the adapter stamps it.
    assert_eq!(completed["tokenUsage"]["usageStatus"], "complete");
    assert!(completed["tokenUsage"]["inputTokens"].as_i64().unwrap_or(0) > 0);
}

/// "classifies the reasoning item even though it carries no text"
#[test]
fn classifies_the_reasoning_item() {
    let events = replay(TEXT_TURN);
    let items = [payloads(&events, "item.started"), payloads(&events, "item.completed")].concat();
    assert!(items.iter().any(|item| item["itemType"] == "reasoning"), "a reasoning row must tolerate having no text ever");
}

// 03 decline / cancel / acceptForSession

const DECLINE: &str = "03-command-approval-decline-cancel-session.ndjson";

fn interrupted_turns() -> Vec<Value> {
    let mut turns = payloads(&replay(DECLINE), "turn.completed");
    turns.retain(|turn| turn["state"] == "interrupted");
    turns
}

/// "a cancelled turn completes as interrupted and NEVER clears accumulated items"
#[test]
fn a_cancelled_turn_is_interrupted() {
    let interrupted = interrupted_turns();
    assert_eq!(interrupted.len(), 1, "exactly one turn was cancelled");
    // The wire carries `items: []` with `itemsView:"notLoaded"` on that turn; nothing in the payload may propagate it.
    assert!(interrupted[0].get("items").is_none());
}

/// "an interrupted turn's usage is partial, not complete"
#[test]
fn an_interrupted_turns_usage_is_partial() {
    assert_eq!(interrupted_turns()[0]["tokenUsage"]["usageStatus"], "partial");
}

/// "classifies the declined command item as declined"
#[test]
fn classifies_the_declined_command() {
    let mut declined = payloads(&replay(DECLINE), "item.completed");
    declined.retain(|item| item["itemType"] == "command_execution" && item["status"] == "declined");
    assert!(declined.len() >= 2, "decline and cancel both land the item as declined");
}

// 05 an abandoned agentMessage (fixtures README obs. 22)

/// Fixture 05's abandoned attempt: a `commentary` agentMessage that streams 27 deltas, stops mid-sentence and never gets an `item/completed`.
/// Codex's own rollout for the session does not contain it.
const ABANDONED_MESSAGE_ID: &str = "msg_0d0d102f2f46ad5c016ab0a4422a1087d287b60bfd06c10b98";

/// Every item the abandoned-message close fired on in one capture: an `item.completed` produced while handling an `item/started`, which is the
/// only way a frame about one item can close ANOTHER.
fn abandoned_message_closes(name: &str) -> Vec<String> {
    let normaliser = normaliser();
    let mut closed = Vec::new();
    for (method, params) in notifications(name) {
        let drafts = notify(&normaliser, &method, &params);
        if method == "item/started" {
            closed.extend(drafts.iter().filter(|draft| type_of(draft) == "item.completed").map(item_id));
        }
    }
    closed
}

/// "closes the abandoned message when the next item of its turn starts — nowhere else in the corpus"
#[test]
fn closes_the_abandoned_message_only() {
    // The close must never split a real message: across every capture it may fire on exactly one item, the attempt 05 abandons.
    let fired: Vec<(String, Vec<String>)> = fixture_names()
        .into_iter()
        .map(|name| (name.clone(), abandoned_message_closes(&name)))
        .filter(|(_, closed)| !closed.is_empty())
        .collect();
    assert_eq!(fired, [("05-tool-request-user-input.ndjson".to_owned(), vec![ABANDONED_MESSAGE_ID.to_owned()])]);
}

// 08 compaction

/// "synthesises thread.state.changed {state:'compacted'} from the item"
#[test]
fn synthesises_the_compacted_state() {
    let states = payloads(&replay("08-compaction.ndjson"), "thread.state.changed");
    let compacted = states.iter().find(|state| state["state"] == "compacted").expect("a compacted state");
    assert!(compacted["afterTokens"].is_number());
}

// 09 plan mode

/// "streams the proposal as turn.proposed.delta and completes it"
#[test]
fn streams_the_proposal() {
    let events = replay("09-plan-mode-and-per-turn-overrides.ndjson");
    assert!(find(&events, "turn.proposed.delta").is_some(), "item/plan/delta becomes turn.proposed.delta");
    let completed = &payloads(&events, "turn.proposed.completed")[0];
    assert!(!text_of(&completed["planMarkdown"]).is_empty(), "the plan item's text is the proposal");
}

// 11 turn diff

/// "de-duplicates the cumulative diff on content, not on arrival"
#[test]
fn deduplicates_the_diff_on_content() {
    let name = "11-turn-diff-workspace-write.ndjson";
    let raw = notifications(name).iter().filter(|(method, _)| method == "turn/diff/updated").count();
    let diffs = payloads(&replay(name), "turn.diff.updated");
    let emitted = diffs.len();
    assert!(raw > emitted, "{raw} notifications collapsed to {emitted} distinct diffs");
    assert!(emitted > 0);
    let distinct: IndexSet<String> = diffs.iter().map(|diff| text_of(&diff["unifiedDiff"])).collect();
    assert_eq!(distinct.len(), emitted, "every emitted diff is distinct");
}

/// "a turn whose diff equals the turn before's still reports its own"
#[test]
fn an_equal_diff_of_the_next_turn_is_reported() {
    let normaliser = normaliser();
    let reported = ["turn-1", "turn-1", "turn-2", "turn-2"].into_iter().flat_map(|turn_id| {
        let params = json!({ "threadId": "thread-1", "turnId": turn_id, "diff": "same edit" });
        notify(&normaliser, "turn/diff/updated", &params)
    });
    let turns: Vec<Option<String>> = reported.map(|event| event.turn_id).collect();
    assert_eq!(turns, [Some("turn-1".to_owned()), Some("turn-2".to_owned())]);
}

// 13 error envelopes

const ERRORS: &str = "13-error-envelopes.ndjson";

/// "the JSON-string terminal error surfaces its captured provider message"
#[test]
fn the_terminal_error_surfaces_its_message() {
    let errors = payloads(&replay(ERRORS), "runtime.error");
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0]["message"], "The 'gpt-not-a-real-model' model is not supported when using Codex with a ChatGPT account.");
}

/// "an enormous provider error retains its failure while bounding the catalogue"
#[test]
fn an_enormous_error_is_bounded() {
    let captured = read_fixture(ERRORS).into_iter().find(|line| line["dir"] == "recv" && line["frame"]["id"] == 2).expect("the error reply");
    let captured = text_of(&captured["frame"]["error"]["message"]);
    let frame = json!({
        "error": { "message": captured, "codexErrorInfo": "other", "additionalDetails": null },
        "willRetry": false, "threadId": "thread-1", "turnId": "turn-1",
    });
    let events = notify(&normaliser(), "error", &frame);
    assert_eq!(type_of(&events[0]), "runtime.error");
    let message = text_of(&payload(&events[0])["message"]);
    assert!(message.starts_with("Invalid request: unknown variant `thread/definitelyNotAMethod`"));
    assert!(message.len() < captured.len(), "do not surface the entire captured method catalogue");
}

/// "a model-metadata warning is a warning, and the turn still fails separately"
#[test]
fn a_model_metadata_warning_is_a_warning() {
    let events = replay(ERRORS);
    let warnings = payloads(&events, "runtime.warning");
    assert!(warnings.iter().any(|warning| text_of(&warning["message"]).contains("Model metadata")), "the `warning` notification is surfaced");
    let failed = payloads(&events, "turn.completed").iter().any(|turn| turn["state"] == "failed");
    assert!(failed, "a bad model fails at the TURN, not at the request");
}

// Account failures carry a structured reason
//
// No capture holds a limit or a refused login; the frames below follow the recorded envelope of 13-error-envelopes exactly, only the
// `codexErrorInfo` differs (and the rate-limit body follows 01's).

const LIMIT_MESSAGE: &str = "{\"type\":\"error\",\"status\":429,\"error\":{\"message\":\"limit\"}}";
const RESETS_AT: i64 = 1_790_220_221;
/// `new Date(RESETS_AT * 1000).toISOString()`.
const RESETS_AT_ISO: &str = "2026-09-24T03:23:41.000Z";

fn error_frame(info: Value, will_retry: bool) -> (&'static str, Value) {
    let error = json!({ "message": LIMIT_MESSAGE, "codexErrorInfo": info, "additionalDetails": null, "misalignment": null });
    ("error", json!({ "error": error, "willRetry": will_retry, "threadId": "thread-1", "turnId": "turn-1" }))
}

fn rate_limits(used_percent: i64) -> (&'static str, Value) {
    let limits = json!({
        "limitId": "codex", "limitName": null, "normalModelSlug": null,
        "primary": { "usedPercent": used_percent, "windowDurationMins": 10080, "resetsAt": RESETS_AT },
        "secondary": null, "credits": { "hasCredits": false, "unlimited": false, "balance": "0" }, "individualLimit": null,
        "spendControlReached": null, "planType": "pro", "rateLimitReachedType": null,
    });
    ("account/rateLimits/updated", json!({ "rateLimits": limits }))
}

// No capture holds a retry exhaustion either. The `codexErrorInfo` shape is the generated protocol's `responseTooManyFailedAttempts
// {httpStatusCode}`; the cases are T3 Code's (MIT) `CodexAdapterV2.test.ts` "exhausted-429" / "exhausted-500" and its completion-status table
// (regression #17501). The completion follows 13's recorded `turn/completed` envelope.
fn completed_frame(info: Option<Value>) -> (&'static str, Value) {
    let error = info.map(|info| json!({ "message": LIMIT_MESSAGE, "codexErrorInfo": info, "additionalDetails": null, "misalignment": null }));
    let turn = json!({
        "id": "turn-1", "items": [], "itemsView": "notLoaded", "status": "failed", "error": error, "startedAt": 1_789_955_366,
        "completedAt": 1_789_955_369, "durationMs": 3516,
    });
    ("turn/completed", json!({ "threadId": "thread-1", "turn": turn }))
}

fn exhausted(http_status_code: Option<i64>) -> Value {
    json!({ "responseTooManyFailedAttempts": { "httpStatusCode": http_status_code } })
}

/// The payloads of the `runtime.error`s and `runtime.warning`s the frames end in.
fn run(frames: &[(&str, Value)]) -> Vec<Value> {
    let normaliser = normaliser();
    let drafts = frames.iter().flat_map(|(method, params)| notify(&normaliser, method, params));
    drafts.filter(|draft| matches!(type_of(draft).as_str(), "runtime.error" | "runtime.warning")).map(|draft| payload(&draft)).collect()
}

fn terminal_errors(mut payloads: Vec<Value>) -> Vec<Value> {
    payloads.retain(|payload| payload.get("class").is_some());
    payloads
}

/// Each payload's `reason`, `null` for none.
fn reasons(payloads: &[Value]) -> Value {
    payloads.iter().map(|payload| payload["reason"].clone()).collect()
}

/// "a terminal ${info} is a usage limit"
#[test]
fn a_terminal_limit_is_a_usage_limit() {
    for info in ["usageLimitExceeded", "rateLimitExceeded", "sessionBudgetExceeded"] {
        let payload = &run(&[error_frame(json!(info), false)])[0];
        assert_eq!(payload["reason"], "usage_limit", "{info}");
        assert!(payload.get("resetsAt").is_none(), "{info}: no window said so");
    }
}

/// "the reset is the exhausted window's, from the last rate-limit report"
#[test]
fn the_reset_is_the_exhausted_windows() {
    let payload = &run(&[rate_limits(100), error_frame(json!("usageLimitExceeded"), false)])[0];
    assert_eq!(payload["reason"], "usage_limit");
    assert_eq!(payload["resetsAt"], RESETS_AT_ISO);
}

/// "a window with headroom names no reset"
#[test]
fn a_window_with_headroom_names_no_reset() {
    let payload = &run(&[rate_limits(30), error_frame(json!("usageLimitExceeded"), false)])[0];
    assert!(payload.get("resetsAt").is_none());
}

/// "a retry that may still succeed carries no reason"
#[test]
fn a_retry_carries_no_reason() {
    assert!(run(&[error_frame(json!("usageLimitExceeded"), true)])[0].get("reason").is_none());
}

/// "unauthorized, and a 401 connection failure, are auth"
#[test]
fn unauthorized_is_auth() {
    let payloads = run(&[
        error_frame(json!("unauthorized"), false),
        error_frame(json!({ "httpConnectionFailed": { "httpStatusCode": 401 } }), false),
        error_frame(json!({ "httpConnectionFailed": { "httpStatusCode": 502 } }), false),
        error_frame(json!("other"), false),
    ]);
    assert_eq!(reasons(&payloads), json!(["auth", "auth", null, null]));
}

/// "a terminal serverOverloaded (\"Selected model is at capacity\") is overloaded, never while retrying"
#[test]
fn a_terminal_overload_is_overloaded() {
    let payloads = run(&[error_frame(json!("serverOverloaded"), true), error_frame(json!("serverOverloaded"), false)]);
    assert_eq!(reasons(&payloads), json!([null, "overloaded"]));
}

/// "retries exhausted on 429 are a usage limit, with the exhausted window's reset"
#[test]
fn retries_exhausted_on_429_are_a_limit() {
    let payload = &run(&[rate_limits(100), error_frame(exhausted(Some(429)), false)])[0];
    assert_eq!(payload["reason"], "usage_limit");
    assert_eq!(payload["class"], "provider_error");
    assert_eq!(payload["resetsAt"], RESETS_AT_ISO);
}

/// "retries exhausted on another status stay a transport failure"
#[test]
fn retries_exhausted_otherwise_are_transport() {
    let payloads = run(&[
        error_frame(exhausted(Some(500)), false),
        error_frame(exhausted(None), false),
        error_frame(json!({ "httpConnectionFailed": { "httpStatusCode": 429 } }), false),
        error_frame(json!({ "responseStreamDisconnected": { "httpStatusCode": 429 } }), false),
    ]);
    let rows: Value = payloads.iter().map(|payload| json!([payload["reason"], payload["class"]])).collect();
    assert_eq!(rows, json!(vec![json!([null, "transport_error"]); 4]));
}

/// "a completion's own 429 exhaustion decides when the notification's status did not"
#[test]
fn a_completions_own_429_decides() {
    let errors = terminal_errors(run(&[error_frame(exhausted(Some(500)), false), completed_frame(Some(exhausted(Some(429))))]));
    assert_eq!(reasons(&errors), json!([null, "usage_limit"]));
}

/// "a 429 retry run that ends in a completion without its own status is a usage limit"
#[test]
fn a_429_retry_run_is_a_limit() {
    for completion in [Some(exhausted(None)), None] {
        let payloads = run(&[error_frame(exhausted(Some(429)), true), completed_frame(completion)]);
        assert_eq!(payloads.len(), 2, "the retry warning, then the limit");
        assert_eq!(reasons(&payloads), json!([null, "usage_limit"]), "a retry names no reason");
    }
}

/// "a completion that repeats the terminal limit raises it once"
#[test]
fn a_repeated_limit_is_raised_once() {
    let errors = terminal_errors(run(&[error_frame(exhausted(Some(429)), false), completed_frame(Some(exhausted(Some(429))))]));
    assert_eq!(reasons(&errors), json!(["usage_limit"]));
}

/// "a completion with an explicit non-429 status, or another code, raises no limit"
#[test]
fn another_completion_raises_no_limit() {
    for completion in [exhausted(Some(500)), json!("other")] {
        let errors = terminal_errors(run(&[error_frame(exhausted(Some(429)), true), completed_frame(Some(completion))]));
        assert!(errors.is_empty(), "{errors:?}");
    }
}

/// "the recorded error envelopes name no account failure"
#[test]
fn the_recorded_errors_name_no_account_failure() {
    let events = replay(ERRORS);
    for payload in [payloads(&events, "runtime.error"), payloads(&events, "runtime.warning")].concat() {
        assert!(payload.get("reason").is_none());
    }
}

// 15 MCP elicitation

/// "mcpToolCall items carry their full arguments"
#[test]
fn mcp_calls_carry_their_arguments() {
    let events = replay("15-mcp-elicitation-approval.ndjson");
    let call = events
        .iter()
        .find(|event| payload(event)["itemType"] == "mcp_tool_call" && event.item_id.as_deref() == Some("call_6Zw9kxWGAAkNTq2lnlC7RrXV"))
        .expect("the captured call");
    let data = &payload(call)["data"];
    assert_eq!(data["server"], "serena");
    assert_eq!(data["tool"], "replace_in_files");
    let arguments = json!({
        "relative_path": "a.ts", "mode": "literal", "needle": "export const a = 2;", "repl": "export const a = 4;", "expected_count": 1,
        "max_answer_chars": 4000,
    });
    assert_eq!(data["arguments"], arguments);
}

// Hooks are a Codex notification too

/// "emits hook.started/hook.completed, first seen as Claude-only"
#[test]
fn emits_hook_events() {
    let events = replay(TEXT_TURN);
    let (started, completed) = (payloads(&events, "hook.started"), payloads(&events, "hook.completed"));
    assert!(!started.is_empty(), "an Orquester host always has hooks configured");
    assert_eq!(started.len(), completed.len());
    for hook in completed {
        assert!(["success", "error", "cancelled"].contains(&text_of(&hook["outcome"]).as_str()));
    }
}

// thread/status/changed carries waitingOnApproval

/// "does not choke on activeFlags and reports the thread as active"
#[test]
fn reports_a_waiting_thread_as_active() {
    let waiting = notifications("02-command-approval-accept.ndjson")
        .into_iter()
        .find(|(method, params)| {
            let flags = params["status"]["activeFlags"].as_array();
            method == "thread/status/changed" && flags.is_some_and(|flags| flags.contains(&json!("waitingOnApproval")))
        })
        .expect("the captured provider frame carries the flag");
    let events = notify(&normaliser(), "thread/status/changed", &waiting.1);
    let rows: Value = events.iter().map(|event| json!([type_of(event), payload(event)])).collect();
    assert_eq!(rows, json!([["thread.state.changed", { "state": "active" }]]));
}

// Codex frames: a member the protocol always sends is missing, or of another type

/// "a finished command without its output, and with a status this build does not know, is still its row"
#[test]
fn a_command_without_its_output_is_still_its_row() {
    let item = json!({ "type": "commandExecution", "id": "c1", "status": "interrupted", "command": 5, "cwd": "/w" });
    let rows = notify(&normaliser(), "item/completed", &json!({ "threadId": "t", "turnId": 3, "item": item }));
    let row = &rows[0];
    assert_eq!((type_of(row).as_str(), row.item_id.as_deref(), row.turn_id.as_deref()), ("item.completed", Some("c1"), None));
    assert_eq!(payload(row), json!({ "itemType": "command_execution", "data": { "command": 5, "cwd": "/w" } }));
    assert_eq!(row.raw.as_ref().unwrap().payload["item"], item, "the raw frame is the one that came");
}

/// "a sub-agent record whose kind is no text is the unrecognised one"
#[test]
fn a_sub_agent_record_whose_kind_is_no_text_is_unrecognised() {
    let item = json!({ "type": "subAgentActivity", "id": "s1", "kind": ["completed"], "agentThreadId": "c", "agentPath": "/root/c" });
    let rows = notify(&normaliser(), "item/completed", &json!({ "threadId": "t", "turnId": "turn-1", "item": item }));
    assert_eq!(payload(rows.last().unwrap()), json!({ "message": "Unrecognised subAgentActivity kind: completed" }));
}

/// "a delta or an error whose text is none is an empty one"
#[test]
fn a_text_that_is_none_is_an_empty_one() {
    let normaliser = normaliser();
    let delta = json!({ "threadId": "t", "turnId": "turn-1", "itemId": "m1", "delta": null });
    let delta = notify(&normaliser, "item/agentMessage/delta", &delta);
    assert_eq!(payload(&delta[0]), json!({ "streamKind": "assistant_text", "delta": "" }));
    let failed = json!({ "threadId": "t", "turnId": "turn-1", "willRetry": false, "error": { "message": null, "codexErrorInfo": 5 } });
    let failed = notify(&normaliser, "error", &failed);
    assert_eq!(payload(&failed[0]), json!({ "message": "", "class": "unknown", "detail": { "codexErrorInfo": 5 } }));
}

/// "a usage frame without its last call still counts the turn"
#[test]
fn a_usage_frame_without_last_still_counts() {
    let normaliser = normaliser();
    let turn = |status: &str| json!({ "threadId": "t", "turn": { "id": "turn-1", "status": status } });
    let usage = json!({ "total": { "totalTokens": 7, "inputTokens": 5, "outputTokens": 2 } });
    notify(&normaliser, "turn/started", &turn("inProgress"));
    let used = notify(&normaliser, "thread/tokenUsage/updated", &json!({ "threadId": "t", "turnId": "turn-1", "tokenUsage": usage }));
    assert_eq!(payload(&used[0])["usage"], json!({ "usedTokens": 0, "totalProcessedTokens": 7, "compactsAutomatically": true }));
    let settled = notify(&normaliser, "turn/completed", &turn("completed"));
    assert_eq!(payload(&settled[0])["tokenUsage"]["inputTokens"], 5);
}

/// What a frame does not carry is absent from the row's `detail`, never a `null` the provider did not send.
#[test]
fn an_absent_member_is_no_null_in_a_detail() {
    let normaliser = normaliser();
    let unknown = notify(&normaliser, "some/futureNotification", &Value::Null);
    assert_eq!(payload(&unknown[0]), json!({ "message": "Unrecognised codex notification: some/futureNotification" }));
    let retry = json!({ "error": { "message": "cut" }, "willRetry": true, "threadId": "t", "turnId": "turn-1" });
    assert_eq!(payload(&notify(&normaliser, "error", &retry)[0]), json!({ "message": "cut", "detail": {} }));
}

/// A malformed frame fails as TS's property read does: the text goes into the host's log.
#[test]
fn a_malformed_frame_fails_as_ts_does() {
    let failure = |params: Value| normaliser().notification("turn/started", &params).expect_err("a refused frame").message().to_owned();
    assert_eq!(failure(json!(null)), "Cannot read properties of undefined (reading 'id')");
    assert_eq!(failure(json!({})), "Cannot read properties of undefined (reading 'id')");
    assert_eq!(failure(json!({ "turn": null })), "Cannot read properties of undefined (reading 'id')");
}
