//! Port of packages/api/src/agent-chat/pending.test.ts. Cases from T3 Code (MIT):
//! `packages/client-runtime/src/pendingRequests.test.ts`.
use super::*;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::ThreadActivityTone;
use serde_json::json;
use std::cell::Cell;

thread_local! { static ACTIVITIES: Cell<i64> = const { Cell::new(0) }; }

/// `resetActivityIds` of `test-helpers.ts`.
fn reset_activity_ids() {
    ACTIVITIES.set(0);
}
/// `activity(kind, payload)` of `test-helpers.ts`: `createdAt` is a monotonic stamp.
fn activity(kind: &str, payload: Value) -> ThreadActivityItem {
    let n = ACTIVITIES.get() + 1;
    ACTIVITIES.set(n);
    let at = rt::date::iso(rt::date::utc(2026, 0, 1, 0, 0, 0, 0) + n * 1000);
    ThreadActivityItem::new(format!("a{n}"), ThreadActivityTone::Info, kind, payload, at)
}
/// `activity(kind, payload, { createdAt })`.
fn activity_at(kind: &str, payload: Value, created_at: &str) -> ThreadActivityItem {
    ThreadActivityItem { created_at: created_at.to_owned(), updated_at: created_at.to_owned(), ..activity(kind, payload) }
}
/// `activity(kind, payload, { turnId })`.
fn activity_in(kind: &str, payload: Value, turn_id: &str) -> ThreadActivityItem {
    ThreadActivityItem { turn_id: Some(turn_id.to_owned()), ..activity(kind, payload) }
}
fn derive(activities: &[ThreadActivityItem]) -> PendingRequests {
    derive_pending_requests(activities, DerivePendingRequestsOptions::default())
}
/// The entry as it is written: `"key" in entry`.
fn wire<T: serde::Serialize>(entry: &T) -> Map<String, Value> {
    rt::json::to_value(entry).as_object().unwrap().clone()
}
fn ids_and_kinds(pending: &PendingRequests) -> Vec<(&str, &str)> {
    pending.approvals.iter().map(|entry| (entry.request_id.as_str(), entry.request_kind.as_str())).collect()
}

/// native approval types retain their canonical kinds in pending requests
#[test]
fn native_approval_types_retain_their_canonical_kinds() {
    reset_activity_ids();
    let types = [
        "command_execution_approval",
        "exec_command_approval",
        "dynamic_tool_call",
        "file_read_approval",
        "apply_patch_approval",
        "file_change_approval",
        "mcp_elicitation_approval",
        "permission_approval",
    ];
    let rows: Vec<_> = types.iter().map(|kind| activity("approval.requested", json!({ "requestId": kind, "requestType": kind }))).collect();
    let pending = derive(&rows);
    assert_eq!(
        pending.approvals.iter().map(|entry| entry.request_kind.as_str()).collect::<Vec<_>>(),
        ["command", "command", "command", "file-read", "file-change", "file-change", "mcp-elicitation", "permission"]
    );
}

/// tracks open approvals and removes resolved ones
#[test]
fn tracks_open_approvals_and_removes_resolved_ones() {
    reset_activity_ids();
    let pending = derive(&[
        activity("approval.requested", json!({ "requestId": "r1", "requestType": "command_execution_approval" })),
        activity("approval.requested", json!({ "requestId": "r2", "requestType": "file_change_approval" })),
        activity("approval.resolved", json!({ "requestId": "r1", "decision": "accept" })),
    ]);
    assert_eq!(ids_and_kinds(&pending), [("r2", "file-change")]);
}

/// an approval keeps the provider's reason, and has none when it gave none
#[test]
fn an_approval_keeps_the_providers_reason() {
    reset_activity_ids();
    let pending = derive(&[
        activity(
            "approval.requested",
            json!({
                "requestId": "r1",
                "requestType": "command_execution_approval",
                "detail": "rm -rf build",
                "reason": "Permission rule Bash(rm:*) requires approval"
            }),
        ),
        activity("approval.requested", json!({ "requestId": "r2", "requestType": "command_execution_approval", "reason": "" })),
        activity("approval.requested", json!({ "requestId": "r3", "requestType": "command_execution_approval", "reason": 7 })),
    ]);
    assert_eq!(pending.approvals[0].reason.as_deref(), Some("Permission rule Bash(rm:*) requires approval"));
    assert!(!wire(&pending.approvals[1]).contains_key("reason"));
    assert!(!wire(&pending.approvals[2]).contains_key("reason"));
}

/// an approval names the subagent that asked, and none for the main agent
#[test]
fn an_approval_names_the_subagent_that_asked() {
    reset_activity_ids();
    let pending = derive(&[
        activity("approval.requested", json!({ "requestId": "r1", "requestType": "command_execution_approval", "requestingAgentId": "task-1" })),
        activity("approval.requested", json!({ "requestId": "r2", "requestType": "command_execution_approval" })),
        activity("approval.requested", json!({ "requestId": "r3", "requestType": "command_execution_approval", "requestingAgentId": 3 })),
    ]);
    assert_eq!(pending.approvals[0].requesting_agent_id.as_deref(), Some("task-1"));
    assert!(!wire(&pending.approvals[1]).contains_key("requestingAgentId"));
    assert!(!wire(&pending.approvals[2]).contains_key("requestingAgentId"));
}

/// a REPLAY of a resolved request cannot reopen it
#[test]
fn a_replay_of_a_resolved_request_cannot_reopen_it() {
    // A replay is the same row delivered twice, so it carries the SAME stamp as the original, which is how it is told apart
    // from a provider recycling the id for a genuinely new request (E2E R2-1).
    reset_activity_ids();
    let requested = activity_at(
        "approval.requested",
        json!({ "requestId": "r1", "requestType": "command_execution_approval" }),
        "2026-01-01T00:00:01.000Z",
    );
    let resolved = activity_at("approval.resolved", json!({ "requestId": "r1", "decision": "decline" }), "2026-01-01T00:00:02.000Z");
    // Out-of-order delivery: the resolution is seen first, then the request it closed.
    assert_eq!(derive(&[resolved, requested]).approvals, []);
}

/// a dismissal's user-input.resolved row closes the question it answered
#[test]
fn a_dismissals_resolved_row_closes_the_question() {
    reset_activity_ids();
    let question = json!({
        "requestId": "q1",
        "responseMode": "message",
        "questions": [{ "id": "Pick one", "header": "h", "question": "Pick one", "options": [{ "label": "a" }] }]
    });
    let requested = activity_at("user-input.requested", question, "2026-01-01T00:00:01.000Z");
    let pending = derive(&[
        requested.clone(),
        activity_at("user-input.resolved", json!({ "requestId": "q1", "answers": {} }), "2026-01-01T00:00:02.000Z"),
        // The same row redelivered: same stamp, so it is the question that was already dismissed, not a new one.
        requested,
    ]);
    assert_eq!(pending.user_inputs, []);
}

/// tool_user_input and auth_tokens_refresh never become approvals
#[test]
fn tool_user_input_and_auth_tokens_refresh_never_become_approvals() {
    reset_activity_ids();
    let pending = derive(&[
        activity("approval.requested", json!({ "requestId": "r1", "requestType": "tool_user_input" })),
        activity("approval.requested", json!({ "requestId": "r2", "requestType": "auth_tokens_refresh" })),
    ]);
    assert_eq!(pending.approvals, []);
}

/// an unrecognised request type still yields an actionable command approval
#[test]
fn an_unrecognised_request_type_still_yields_a_command_approval() {
    reset_activity_ids();
    let pending = derive(&[activity("approval.requested", json!({ "requestId": "r1", "requestType": "unknown" }))]);
    assert_eq!(pending.approvals[0].request_kind, ProviderRequestKind::Command);
}

/// a canonical requestKind on the row wins over the raw requestType
#[test]
fn a_canonical_request_kind_wins_over_the_raw_request_type() {
    reset_activity_ids();
    let pending = derive(&[activity(
        "approval.requested",
        json!({ "requestId": "r1", "requestKind": "file-read", "requestType": "command_execution_approval" }),
    )]);
    assert_eq!(pending.approvals[0].request_kind, ProviderRequestKind::FileRead);
}

/// keeps detail, appName and well-formed options; drops malformed options
#[test]
fn keeps_detail_app_name_and_well_formed_options() {
    reset_activity_ids();
    let pending = derive(&[activity(
        "approval.requested",
        json!({
            "requestId": "r1",
            "requestType": "permission_approval",
            "detail": "rm -rf /",
            "appName": "Finder",
            "options": [
                { "decision": "accept", "label": "Approve" },
                { "decision": "nope", "label": "Bogus" },
                { "decision": "decline", "label": 42 },
                { "decision": "acceptForSession", "label": "Always", "warning": "careful" }
            ]
        }),
    )]);
    let approval = &pending.approvals[0];
    assert_eq!(approval.detail.as_deref(), Some("rm -rf /"));
    assert_eq!(approval.app_name.as_deref(), Some("Finder"));
    assert_eq!(
        approval.options.as_ref().unwrap().iter().map(|option| option.decision).collect::<Vec<_>>(),
        [ApprovalDecision::Accept, ApprovalDecision::AcceptForSession]
    );
}

/// a stale-failure row closes the request; any other failure leaves it open
#[test]
fn a_stale_failure_row_closes_the_request() {
    reset_activity_ids();
    let open = derive(&[
        activity("approval.requested", json!({ "requestId": "r1", "requestType": "permission_approval" })),
        activity("provider.approval.respond.failed", json!({ "requestId": "r1", "detail": "transport closed while replying" })),
    ]);
    assert_eq!(open.approvals.len(), 1, "a retryable failure keeps the card");

    reset_activity_ids();
    let closed = derive(&[
        activity("approval.requested", json!({ "requestId": "r1", "requestType": "permission_approval" })),
        activity("provider.approval.respond.failed", json!({ "requestId": "r1", "detail": "Unknown pending approval request r1" })),
    ]);
    assert_eq!(closed.approvals, [], "a stale/unknown failure closes it");
}

/// a stale user-input failure closes the question
#[test]
fn a_stale_user_input_failure_closes_the_question() {
    reset_activity_ids();
    let pending = derive(&[
        activity(
            "user-input.requested",
            json!({ "requestId": "q1", "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }] }),
        ),
        activity("provider.user-input.respond.failed", json!({ "requestId": "q1", "detail": "stale pending user-input request" })),
    ]);
    assert_eq!(pending.user_inputs, []);
}

/// only async questions are dismissible
#[test]
fn only_async_questions_are_dismissible() {
    reset_activity_ids();
    let pending = derive(&[
        activity(
            "user-input.requested",
            json!({
                "requestId": "q1",
                "responseMode": "message",
                "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }]
            }),
        ),
        activity(
            "user-input.requested",
            json!({ "requestId": "q2", "questions": [{ "id": "b", "header": "h", "question": "q", "options": [{ "label": "yes" }] }] }),
        ),
    ]);
    assert_eq!(
        pending.user_inputs.iter().map(|entry| (entry.request_id.as_str(), entry.dismissible)).collect::<Vec<_>>(),
        [("q1", true), ("q2", false)]
    );
}

/// `responseMode` is promoted onto the pending entry, with the turn that asked
#[test]
fn response_mode_is_promoted_onto_the_pending_entry() {
    // §6.2: four behaviours branch on it, so it is a contract field rather than something each consumer re-derives.
    reset_activity_ids();
    let pending = derive(&[
        activity_in(
            "user-input.requested",
            json!({
                "requestId": "async",
                "responseMode": "message",
                "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }]
            }),
            "turn-7",
        ),
        activity_in(
            "user-input.requested",
            json!({ "requestId": "native", "questions": [{ "id": "b", "header": "h", "question": "q", "options": [{ "label": "yes" }] }] }),
            "turn-7",
        ),
    ]);
    let turn = Some(Some("turn-7".to_owned()));
    assert_eq!(
        pending.user_inputs.iter().map(|entry| (entry.request_id.as_str(), entry.response_mode, entry.turn_id.clone())).collect::<Vec<_>>(),
        [("async", Some(UserInputResponseMode::Message), turn.clone()), ("native", None, turn)]
    );
}

/// an unrecognised `responseMode` is not a message-mode question
#[test]
fn an_unrecognised_response_mode_is_not_message_mode() {
    reset_activity_ids();
    let pending = derive(&[activity(
        "user-input.requested",
        json!({
            "requestId": "q1",
            "responseMode": "inline",
            "questions": [{ "id": "a", "header": "h", "question": "q", "options": [{ "label": "yes" }] }]
        }),
    )]);
    assert_eq!(pending.user_inputs[0].response_mode, None);
    assert!(!pending.user_inputs[0].dismissible);
}

/// pending questions preserve native answer keys and drop unanswerable cards
#[test]
fn pending_questions_preserve_native_answer_keys() {
    let pending = derive(&[activity(
        "user-input.requested",
        json!({ "requestId": "q1", "questions": [
            {
                // Claude looks answers up by the full question text: NOT trimmed.
                "id": "  Which file? ",
                "header": "Header",
                "question": "Which file?",
                "options": [{ "label": "a.ts", "description": "first" }, { "label": 7 }, "nope"],
                "multiSelect": true
            },
            // No option and no custom-answer flag: unanswerable, dropped.
            { "id": "x", "header": "h", "question": "q", "options": [], "allowCustomAnswer": false },
            // No option but free text allowed: kept.
            { "id": "y", "header": "h", "question": "q", "options": [], "allowCustomAnswer": true }
        ] }),
    )]);
    let questions = &pending.user_inputs[0].questions;
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0].id, "  Which file? ");
    assert_eq!(questions[0].options.iter().map(|option| option.label.as_str()).collect::<Vec<_>>(), ["a.ts"]);
    assert_eq!(questions[0].options[0].description, "first");
    assert_eq!(questions[0].multi_select, Some(true));
    assert_eq!(questions[1].id, "y");
}

/// an option's preview reaches the pending question; a malformed one is dropped, not the option
#[test]
fn an_options_preview_reaches_the_pending_question() {
    reset_activity_ids();
    let pending = derive(&[activity(
        "user-input.requested",
        json!({ "requestId": "q1", "questions": [
            {
                "id": "Which layout?",
                "header": "Layout",
                "question": "Which layout?",
                "options": [
                    { "label": "Sidebar", "description": "nav on the left", "preview": "┌──┬─────┐\n│  │     │", "previewFormat": "markdown" },
                    { "label": "Tabs", "description": "nav on top", "preview": "<div>tabs</div>", "previewFormat": "html" },
                    { "label": "Plain", "description": "no preview" },
                    { "label": "Odd", "description": "a newer shape", "preview": { "format": "svg" }, "previewFormat": "html" },
                    { "label": "Empty", "description": "an empty preview", "preview": "" },
                    { "label": "Unknown format", "description": "", "preview": "x", "previewFormat": "svg" }
                ]
            }
        ] }),
    )]);
    let options: Vec<_> = pending.user_inputs[0].questions[0].options.iter().map(wire).collect();
    assert_eq!(
        options.iter().map(|option| option["label"].as_str().unwrap()).collect::<Vec<_>>(),
        ["Sidebar", "Tabs", "Plain", "Odd", "Empty", "Unknown format"]
    );
    assert_eq!(
        Value::Object(options[0].clone()),
        json!({ "label": "Sidebar", "description": "nav on the left", "preview": "┌──┬─────┐\n│  │     │", "previewFormat": "markdown" })
    );
    assert_eq!(options[1]["previewFormat"], "html");
    assert!(!options[2].contains_key("preview"));
    assert!(!options[3].contains_key("preview"), "a preview that is not a string is dropped");
    assert!(!options[3].contains_key("previewFormat"), "and so is its format");
    assert!(!options[4].contains_key("preview"), "an empty preview shows nothing, so it is not kept");
    assert_eq!(options[5]["preview"], "x");
    assert!(!options[5].contains_key("previewFormat"), "an unknown format falls back to the default");
}

/// a question row with no decodable question at all is dropped, not shown empty
#[test]
fn a_question_row_with_no_decodable_question_is_dropped() {
    reset_activity_ids();
    let pending = derive(&[activity(
        "user-input.requested",
        json!({ "requestId": "q1", "questions": [{ "id": "a", "header": "h", "question": "q", "options": [], "allowCustomAnswer": false }] }),
    )]);
    assert_eq!(pending.user_inputs, []);
}

/// rows are ordered by createdAt
#[test]
fn rows_are_ordered_by_created_at() {
    reset_activity_ids();
    let pending = derive(&[
        activity_at("approval.requested", json!({ "requestId": "late", "requestType": "permission_approval" }), "2026-02-01T00:00:00.000Z"),
        activity_at("approval.requested", json!({ "requestId": "early", "requestType": "permission_approval" }), "2026-01-01T00:00:00.000Z"),
    ]);
    assert_eq!(pending.approvals.iter().map(|entry| entry.request_id.as_str()).collect::<Vec<_>>(), ["early", "late"]);
}

/// rows with no requestId, and non-request kinds, are ignored
#[test]
fn rows_with_no_request_id_and_other_kinds_are_ignored() {
    reset_activity_ids();
    let pending = derive(&[
        activity("approval.requested", json!({ "requestType": "permission_approval" })),
        activity("tool.started", json!({ "requestId": "r9" })),
        activity("approval.requested", json!("not an object")),
    ]);
    assert_eq!(rt::json::to_value(&pending), json!({ "approvals": [], "userInputs": [] }));
}

// --- R2-1: a recycled requestId must not be swallowed by an old tombstone ---

/// a request that arrives AFTER a resolution with the same id opens fresh
#[test]
fn a_request_after_a_resolution_with_the_same_id_opens_fresh() {
    // E2E round 2, R2-1 (blocker): Codex mints `codex-<threadId>-<n>` with a per-provider-session counter, but a THREAD
    // outlives its provider sessions, so after a restart a brand-new approval reused the id of a resolved one.
    reset_activity_ids();
    let pending = derive(&[
        activity(
            "approval.requested",
            json!({ "requestId": "codex-T-1", "requestKind": "command", "requestType": "command_execution_approval" }),
        ),
        activity("approval.resolved", json!({ "requestId": "codex-T-1", "decision": "accept" })),
        activity(
            "approval.requested",
            json!({ "requestId": "codex-T-1", "requestKind": "file-change", "requestType": "file_change_approval", "detail": "/w/p/r2-card.txt" }),
        ),
    ]);
    assert_eq!(ids_and_kinds(&pending), [("codex-T-1", "file-change")], "the later request is a different request and must render");
}

/// a recycled question id opens fresh too
#[test]
fn a_recycled_question_id_opens_fresh_too() {
    reset_activity_ids();
    let question = |header: &str| {
        json!({
            "requestId": "q-1",
            "responseMode": "message",
            "questions": [{ "id": "a", "header": header, "question": "q", "options": [{ "label": "yes" }] }]
        })
    };
    let pending = derive(&[
        activity("user-input.requested", question("first")),
        activity("user-input.resolved", json!({ "requestId": "q-1", "answers": {} })),
        activity("user-input.requested", question("second")),
    ]);
    assert_eq!(pending.user_inputs.len(), 1);
    assert_eq!(pending.user_inputs[0].questions[0].header, "second");
}

/// a seeded tombstone closes only requests at or before its stamp
#[test]
fn a_seeded_tombstone_closes_only_requests_at_or_before_its_stamp() {
    // The R5 #4 guarantee (an aged-out resolution keeps its request closed) has to survive R2-1's fix, so the seed carries
    // WHEN the resolution happened.
    let closed = IndexSet::from(["r1".to_owned()]);
    let closed_at = IndexMap::from([("r1".to_owned(), "2026-01-01T00:00:05.000Z".to_owned())]);
    let options = DerivePendingRequestsOptions { closed: Some(&closed), closed_at: Some(&closed_at) };
    let request = |at: &str| {
        reset_activity_ids();
        activity_at("approval.requested", json!({ "requestId": "r1", "requestType": "permission_approval" }), at)
    };
    let older = derive_pending_requests(&[request("2026-01-01T00:00:01.000Z")], options);
    assert_eq!(older.approvals, [], "a request older than the tombstone stays closed");

    let newer = derive_pending_requests(&[request("2026-01-01T00:00:09.000Z")], options);
    assert_eq!(newer.approvals.len(), 1, "a request newer than the tombstone opens");
}

/// a seed with no stamps stays conservative
#[test]
fn a_seed_with_no_stamps_stays_conservative() {
    // A state built by a constructor that predates the stamp map: without ordering information the tombstone still closes
    // (the R5 #4 behaviour) and never resurrects a dead card.
    reset_activity_ids();
    let closed = IndexSet::from(["r1".to_owned()]);
    let pending = derive_pending_requests(
        &[activity("approval.requested", json!({ "requestId": "r1", "requestType": "permission_approval" }))],
        DerivePendingRequestsOptions { closed: Some(&closed), closed_at: None },
    );
    assert_eq!(pending.approvals, []);
}

/// An option whose warning is not text is malformed (null too, which is not absent), and an approval left with no option has
/// no `options` at all, so the client shows its default buttons.
#[test]
fn an_option_with_a_malformed_warning_is_dropped() {
    reset_activity_ids();
    let approval = |options: Value| {
        let row = activity("approval.requested", json!({ "requestId": "r1", "requestType": "permission_approval", "options": options }));
        wire(&derive(&[row]).approvals[0]).get("options").cloned()
    };
    let kept = json!({ "decision": "accept", "label": "", "warning": "" });
    assert_eq!(approval(json!([{ "decision": "accept", "label": "Yes", "warning": null }, kept])), Some(json!([kept])));
    assert_eq!(approval(json!([{ "decision": "decline", "label": "No", "warning": 1 }, "accept"])), None);
}
