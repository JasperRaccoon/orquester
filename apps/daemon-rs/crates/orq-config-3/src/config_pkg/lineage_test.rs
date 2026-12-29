//! Port of packages/config/src/lineage.test.ts: the tab record's and the head's `lineage`, the fork handoff, the merge outbox and
//! the reply outbox, all tolerant.
use super::test_support::{plain, same, with, without};
use super::*;
use rt::json::{self, Value};
use rt::re;
use serde_json::json;

fn lineage() -> Value {
    json!({
        "parentThreadId": "parent-1",
        "relation": "fork",
        "forkedFrom": { "messageId": "m1", "turnId": "t1" },
        "createdAt": "2026-10-14T00:00:00.000Z"
    })
}
/// The tab record read back with `fields` over it.
#[track_caller]
fn tab(fields: Value) -> SessionRecord {
    let record = json!({
        "id": "child-1",
        "title": "Child",
        "order": 0,
        "projectPath": "/w/p",
        "refId": "claude",
        "kind": "agent-chat",
        "cwd": "/w/p",
        "createdAt": "2026-10-14T00:00:00.000Z",
        "chat": { "threadId": "child-1", "accountId": "", "home": "system", "lastSeq": 0 }
    });
    let parsed = parse_sessions_config(&json!({ "version": 1, "sessions": [with(record, fields)] })).unwrap();
    assert_eq!(parsed.sessions.len(), 1);
    parsed.sessions[0].clone()
}
#[track_caller]
fn tab_lineage(value: Value) -> ThreadLineageRecord {
    tab(json!({ "lineage": value })).lineage.unwrap()
}

/// a tab record keeps its lineage, and drops one it cannot read — never the record
#[test]
fn a_tab_record_keeps_its_lineage_and_drops_one_it_cannot_read() {
    same(&tab_lineage(lineage()), lineage());
    assert_eq!(tab(json!({ "lineage": { "parentThreadId": "", "relation": "adopt" } })).lineage, None);
    assert_eq!(tab(json!({})).lineage, None);
}

/// a fork point that does not read is dropped on its own
#[test]
fn a_fork_point_that_does_not_read_is_dropped_on_its_own() {
    same(&tab_lineage(with(lineage(), json!({ "forkedFrom": { "messageId": 1 } }))), without(lineage(), "forkedFrom"));
}

/// the head keeps its lineage, and a malformed one reads as none
#[test]
fn the_head_keeps_its_lineage_and_a_malformed_one_reads_as_none() {
    let head = json!({
        "id": "child-1",
        "projectPath": "/w/p",
        "cwd": "/w/p",
        "title": "Child",
        "adapter": "claude",
        "refId": "claude",
        "accountId": "",
        "home": "system",
        "modelSelection": { "model": "m" },
        "runtimeMode": "approval-required",
        "session": { "status": "idle", "activeTurnId": null },
        "turnCount": 0,
        "seq": 1,
        "createdAt": "x",
        "updatedAt": "x"
    });
    same(&parse_agent_thread_head(&with(head.clone(), json!({ "lineage": lineage() }))).unwrap().lineage, lineage());
    assert_eq!(parse_agent_thread_head(&with(head, json!({ "lineage": "nope" }))).unwrap().lineage, None);
}

/// the fork handoff reads whole or not at all
#[test]
fn the_fork_handoff_reads_whole_or_not_at_all() {
    let record = json!({ "version": 1, "parentThreadId": "p", "transcript": "t", "createdAt": "x" });
    let read = |fields: Value| parse_fork_handoff(&with(record.clone(), fields));
    same(&read(json!({})), record.clone());
    assert_eq!(read(json!({ "version": 2 })), None);
    assert_eq!(read(json!({ "transcript": "" })), None);
    assert_eq!(parse_fork_handoff(&Value::Null), None);
    same(&read(json!({ "deliveredTurnId": "turn-1" })), with(record.clone(), json!({ "deliveredTurnId": "turn-1" })));
    let unreadable = read(json!({ "deliveredTurnId": 7 })).unwrap();
    assert_eq!(unreadable.transcript, "t", "an unreadable delivery does not cost the transcript");
    assert_eq!(unreadable.delivered_turn_id, None, "an unreadable delivery is none");
    // A newer build's fields survive a read, so a rewrite keeps them.
    same(&read(json!({ "fromNewerBuild": { "x": 1 } })), with(record.clone(), json!({ "fromNewerBuild": { "x": 1 } })));
}

/// the merge outbox keeps unreadable entries and unknown fields for the next rewrite
#[test]
fn the_merge_outbox_keeps_unreadable_entries_and_unknown_fields() {
    let good = json!({ "mergeId": "m1", "parentSessionId": "p", "childSessionId": "c", "input": "hello", "queuedAt": "x", "fromNewerBuild": 7 });
    let parsed = parse_merge_outbox(&json!({ "version": 1, "entries": [good, { "mergeId": 3 }, "junk"] })).unwrap();
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].extra["fromNewerBuild"], 7);
    // An entry from before the failure state reads as queued, untried; a bad state as queued.
    assert_eq!(parsed.entries[0].state, MergeOutboxEntryState::Queued);
    assert_eq!(parsed.entries[0].attempts, 0);
    let failed = parse_merge_outbox(&json!({ "entries": [
        with(good.clone(), json!({ "state": "failed", "attempts": 2, "error": "no" })),
        with(good, json!({ "mergeId": "m2", "state": "weird" }))
    ] }))
    .unwrap();
    let seen: Vec<_> = failed.entries.iter().map(|entry| (entry.state, entry.attempts, entry.error.as_deref())).collect();
    assert_eq!(seen, [(MergeOutboxEntryState::Failed, 2, Some("no")), (MergeOutboxEntryState::Queued, 0, None)]);
    assert_eq!(parsed.unreadable, [json!({ "mergeId": 3 }), json!("junk")]);
    for value in [json!("garbage"), Value::Null, json!([]), json!({ "entries": "no" }), json!({ "version": 2, "entries": [] })] {
        let error = parse_merge_outbox(&value).unwrap_err();
        assert!(re!("merge outbox").test(error.message()), "{value}");
    }
    // Unknown top-level keys survive a rewrite.
    let with_extra = parse_merge_outbox(&json!({ "version": 1, "entries": [], "note": "newer" })).unwrap();
    same(&with_extra.extra, json!({ "note": "newer" }));
    same(&json::parse(&serialize_merge_outbox(&with_extra)).unwrap(), json!({ "note": "newer", "version": 1, "entries": [] }));
    // The late deliveries round-trip; one that does not read is dropped.
    let late = parse_merge_outbox(&json!({ "version": 1, "entries": [], "delivered": [{ "mergeId": "m0", "seq": 4 }, { "mergeId": "m1" }, 3] })).unwrap();
    same(&json::parse(&serialize_merge_outbox(&late)).unwrap(), json!({ "version": 1, "entries": [], "delivered": [{ "mergeId": "m0", "seq": 4 }] }));
    assert_eq!(parse_merge_outbox(&json!({ "entries": [], "delivered": "no" })).unwrap().delivered, []);
}

/// a lineage's delegation depth persists, and a bad one is dropped on its own
#[test]
fn a_lineages_delegation_depth_persists() {
    assert_eq!(tab_lineage(with(lineage(), json!({ "relation": "delegate", "delegationDepth": 2 }))).delegation_depth, Some(2));
    let bad = tab_lineage(with(lineage(), json!({ "delegationDepth": "deep" })));
    assert_eq!(bad.parent_thread_id, "parent-1");
    assert_eq!(bad.delegation_depth, None);
}

/// a queued merge keeps its plan mode; an unknown mode is dropped, never the merge
#[test]
fn a_queued_merge_keeps_its_plan_mode() {
    let read = |mode: &str| {
        let entry = json!({ "mergeId": "m1", "parentSessionId": "p", "childSessionId": "c", "input": "x", "queuedAt": "t", "interactionMode": mode });
        parse_merge_outbox(&json!({ "entries": [entry] })).unwrap().entries[0].clone()
    };
    assert_eq!(read("plan").interaction_mode, Some(InteractionModeRecord::Plan));
    assert_eq!(read("edit").merge_id, "m1");
    assert_eq!(read("edit").interaction_mode, None);
}

// Unified MCP: `opened`, `agentCreated`, the delivery queue's kinds, the reply outbox

/// a tab record keeps an `opened` lineage and `agentCreated: true`; any other agentCreated is dropped on its own
#[test]
fn a_tab_record_keeps_an_opened_lineage_and_agent_created() {
    let opened = with(without(lineage(), "forkedFrom"), json!({ "relation": "opened", "delegationDepth": 1, "agentCreated": true }));
    let kept = tab_lineage(opened.clone());
    assert_eq!((kept.relation, kept.agent_created), (ThreadLineageRelation::Opened, Some(true)));
    let odd = tab_lineage(with(opened, json!({ "agentCreated": "yes" })));
    assert_eq!((odd.relation, odd.agent_created), (ThreadLineageRelation::Opened, None));
}

/// the delivery queue: merge, reply and message entries; an unknown kind is kept verbatim, never delivered as a merge
#[test]
fn the_delivery_queue_keeps_an_unknown_kind_verbatim() {
    let entry = json!({ "mergeId": "m1", "parentSessionId": "p", "childSessionId": "c", "input": "x", "queuedAt": "t" });
    let reply = with(
        entry.clone(),
        json!({
            "mergeId": "r1",
            "kind": "reply",
            "subscriptionId": "s1",
            "causedBy": { "threadId": "c", "exchangeId": "x1", "hop": 3 },
            "context": [{ "kind": "thread-reply", "label": "Reply from another chat", "ref": "c" }]
        }),
    );
    let parsed = parse_merge_outbox(&json!({ "entries": [
        entry,
        reply,
        with(entry.clone(), json!({ "mergeId": "q1", "kind": "message" })),
        with(entry.clone(), json!({ "mergeId": "z", "kind": "hologram" }))
    ] }))
    .unwrap();
    let kinds: Vec<_> = parsed.entries.iter().map(|e| (e.merge_id.as_str(), e.kind)).collect();
    assert_eq!(kinds, [("m1", None), ("r1", Some(MergeOutboxEntryKind::Reply)), ("q1", Some(MergeOutboxEntryKind::Message))]);
    same(&parsed.entries[1].caused_by, json!({ "threadId": "c", "exchangeId": "x1", "hop": 3 }));
    assert_eq!(parsed.entries[1].subscription_id.as_deref(), Some("s1"));
    assert_eq!(parsed.unreadable.len(), 1);
    let bad_cause = parse_merge_outbox(&json!({ "entries": [with(reply, json!({ "causedBy": { "hop": 0 } }))] })).unwrap();
    assert_eq!(bad_cause.entries[0].merge_id, "r1");
    assert_eq!(bad_cause.entries[0].caused_by, None, "a bad causedBy is dropped, never the entry");
}

fn subscription(fields: Value) -> Value {
    let subscription = json!({
        "id": "s1",
        "fromThreadId": "claude",
        "toThreadId": "codex",
        "commandId": "cmd-1",
        "state": "waiting",
        "interactionMode": "default",
        "exchange": { "id": "x1", "hop": 2 },
        "createdAt": "2026-10-15T10:00:00.000Z"
    });
    with(subscription, fields)
}
fn delivery(fields: Value) -> Value {
    let delivery = json!({
        "id": "d1",
        "subscriptionId": "s1",
        "toThreadId": "claude",
        "fromThreadId": "codex",
        "commandId": "cmd-d1",
        "outcome": "reply",
        "input": "[Reply from thread \"Codex review\" · session codex]\n…\n\nLGTM",
        "interactionMode": "plan",
        "causedBy": { "threadId": "codex", "exchangeId": "x1", "hop": 3 },
        "state": "pending",
        "createdAt": "2026-10-15T10:01:00.000Z"
    });
    with(delivery, fields)
}
#[track_caller]
fn refuses(value: &Value) {
    let error = parse_reply_outbox(value).unwrap_err();
    assert!(re!("reply outbox").test(error.message()), "{value}: {error}");
}

/// the reply outbox round-trips and keeps unknown fields, unknown states and unreadable entries verbatim
#[test]
fn the_reply_outbox_round_trips() {
    let raw = json!({
        "version": 1,
        "note": "newer",
        "subscriptions": [
            subscription(json!({ "fromNewerBuild": 1 })),
            subscription(json!({ "id": "s2", "state": "teleported" })),
            subscription(json!({ "id": "s1", "state": "done" })),
            7
        ],
        "deliveries": [delivery(json!({})), delivery(json!({ "id": "d2", "outcome": "poem" }))]
    });
    let outbox = parse_reply_outbox(&raw).unwrap();
    // The first of a duplicate id wins.
    let states: Vec<_> = outbox.subscriptions.iter().map(|s| (s.id.as_str(), s.state)).collect();
    assert_eq!(states, [("s1", ReplySubscriptionState::Waiting)]);
    assert_eq!(outbox.subscriptions[0].extra["fromNewerBuild"], 1);
    assert_eq!(outbox.unreadable_subscriptions.len(), 3);
    let deliveries: Vec<_> = outbox.deliveries.iter().map(|d| (d.id.as_str(), d.outcome, d.interaction_mode)).collect();
    assert_eq!(deliveries, [("d1", ReplyDeliveryOutcome::Reply, InteractionModeRecord::Plan)]);
    assert_eq!(outbox.unreadable_deliveries.len(), 1);
    same(&outbox.extra, json!({ "note": "newer" }));
    // A rewrite puts every entry back.
    same(&json::parse(&serialize_reply_outbox(&outbox)).unwrap(), raw);
    assert_eq!(parse_reply_outbox(&json!({})).unwrap(), create_default_reply_outbox());
}

/// a subscription keeps its idempotency key and its retry-stable queue entry
#[test]
fn a_subscription_keeps_its_idempotency_key_and_its_queue_entry() {
    let read = parse_reply_outbox(&json!({
        "subscriptions": [subscription(json!({ "idempotencyKey": "k1", "queueEntryId": "q-1" }))],
        "deliveries": [delivery(json!({ "queueEntryId": "r-1" }))]
    }))
    .unwrap();
    assert_eq!(read.subscriptions[0].idempotency_key.as_deref(), Some("k1"));
    assert_eq!(read.subscriptions[0].queue_entry_id.as_deref(), Some("q-1"));
    assert_eq!(read.deliveries[0].queue_entry_id.as_deref(), Some("r-1"));
    let bad = parse_reply_outbox(&json!({ "subscriptions": [subscription(json!({ "idempotencyKey": 7 }))] })).unwrap();
    assert_eq!(bad.unreadable_subscriptions.len(), 1);
}

/// the reply outbox refuses anything but a version-1 outbox
#[test]
fn the_reply_outbox_refuses_anything_but_a_version_1_outbox() {
    for value in [Value::Null, json!([]), json!("x"), json!({ "version": 2 }), json!({ "subscriptions": {} }), json!({ "deliveries": "no" })] {
        refuses(&value);
    }
    // A subscription's missing interaction mode reads as default; an unknown origin is dropped on its own.
    let odd = without(subscription(json!({ "origin": "carrier-pigeon" })), "interactionMode");
    let read = parse_reply_outbox(&json!({ "subscriptions": [odd] })).unwrap();
    assert_eq!(read.subscriptions[0].interaction_mode, InteractionModeRecord::Default);
    assert_eq!(read.subscriptions[0].origin, None);
}

/// the new stores live beside the merge outbox
#[test]
fn the_new_stores_live_beside_the_merge_outbox() {
    assert_eq!(agent_chat_reply_outbox_file("/srv/orq"), "/srv/orq/daemon/agent-reply-outbox.json");
    assert_eq!(agent_tools_file("/srv/orq"), "/srv/orq/daemon/agent-tools.json");
    assert_eq!(agent_tool_approvals_journal_file("/srv/orq"), "/srv/orq/daemon/agent-tool-approvals.json");
}

/// a lineage keeps the inherited `workflowOwned: true`; any other value is dropped on its own
#[test]
fn a_lineage_keeps_the_inherited_workflow_owned() {
    let owned = with(without(lineage(), "forkedFrom"), json!({ "relation": "delegate", "agentCreated": true, "workflowOwned": true }));
    assert_eq!(tab_lineage(owned.clone()).workflow_owned, Some(true));
    let odd = tab_lineage(with(owned, json!({ "workflowOwned": 1 })));
    assert_eq!((odd.relation, odd.workflow_owned), (ThreadLineageRelation::Delegate, None));
}

/// a subscription's posted / ended / toTitle round-trip; a newer ending is kept, a malformed post makes the entry unreadable
#[test]
fn a_subscriptions_posted_ended_and_to_title_round_trip() {
    let posted = json!({ "commandId": "cmd-1", "seq": 12, "messageId": "m-9" });
    let read = parse_reply_outbox(&json!({ "subscriptions": [
        subscription(json!({ "state": "done", "posted": posted, "ended": "delivered", "toTitle": "Codex review" })),
        subscription(json!({ "id": "s2", "ended": "teleported" }))
    ] }))
    .unwrap();
    same(&read.subscriptions[0].posted, posted);
    assert_eq!(read.subscriptions[0].ended.as_deref(), Some("delivered"));
    assert_eq!(read.subscriptions[0].to_title.as_deref(), Some("Codex review"));
    assert_eq!(read.subscriptions[1].ended.as_deref(), Some("teleported"), "a newer build's ending is kept as is");
    let bad = parse_reply_outbox(&json!({ "subscriptions": [subscription(json!({ "posted": { "commandId": "cmd-1" } }))] })).unwrap();
    assert_eq!((bad.subscriptions.len(), bad.unreadable_subscriptions.len()), (0, 1));
}

/// the reply outbox's attention notices round-trip, an unreadable one kept verbatim; an outbox without them writes none
#[test]
fn the_reply_outboxs_attention_notices_round_trip() {
    let notice = json!({
        "id": "n1",
        "subscriptionId": "s1",
        "toThreadId": "req",
        "fromThreadId": "codex",
        "requestId": "secret:r1",
        "kind": "secret",
        "commandId": "n1",
        "input": "[Needs input in thread \"Codex review\" · session codex]\n…\n\nBlocked.",
        "causedBy": { "threadId": "codex", "exchangeId": "x1", "hop": 2 },
        "state": "queued",
        "createdAt": "2026-10-20T10:00:00.000Z",
        "fromNewerBuild": true
    });
    let odd = with(notice.clone(), json!({ "id": "n2", "kind": "telepathy" }));
    let outbox = parse_reply_outbox(&json!({ "version": 1, "subscriptions": [], "deliveries": [], "attentionNotices": [notice, odd] })).unwrap();
    let notices = outbox.attention_notices.as_ref().unwrap();
    let seen: Vec<_> = notices.iter().map(|n| (n.id.as_str(), n.kind, n.state, n.interaction_mode)).collect();
    assert_eq!(seen, [("n1", ReplyAttentionKind::Secret, ReplyDeliveryState::Queued, InteractionModeRecord::Default)]);
    assert_eq!(notices[0].extra["fromNewerBuild"], true);
    assert_eq!(outbox.unreadable_attention_notices.as_ref().unwrap().len(), 1);
    let rewritten = json::parse(&serialize_reply_outbox(&outbox)).unwrap();
    let ids: Vec<_> = rewritten["attentionNotices"].as_array().unwrap().iter().map(|n| plain(&n["id"])).collect();
    assert_eq!(ids, ["n1", "n2"], "a rewrite puts every notice back");
    let none = json::parse(&serialize_reply_outbox(&parse_reply_outbox(&json!({})).unwrap())).unwrap();
    assert!(none.get("attentionNotices").is_none());
    refuses(&json!({ "attentionNotices": {} }));
}
