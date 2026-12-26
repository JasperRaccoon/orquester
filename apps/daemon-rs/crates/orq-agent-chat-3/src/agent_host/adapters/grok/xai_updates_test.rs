//! Port of apps/daemon/src/agent-host/adapters/grok/xai-updates.test.ts
//!
//! The private updates of a Grok goal session (`subagent_spawned`, `subagent_finished`, `retry_state`, `compaction_checkpoint`, `task_completed`),
//! each mapped to what it is, never a `runtime.warning` (fixtures README observation 58).
//!
//! Every frame is shaped on the real rows of a goal session written by `grok 1.0.3` (47 subagents, 25 retries, 2 compaction checkpoints, 2 finished
//! background shells) and of other local sessions; the `strings` of the 1.0.34 binary name every one of these kinds too. Ids and text are invented.
//! `retry_state` and `compaction_checkpoint` are known only from those rows. The subagents and shells are the captured 1.0.34 vocabulary as well
//! (observations 37–51), and they follow its mapping: a model-launched agent is keyed by its `spawn_subagent` CALL, which starts it at its first
//! frame, and `subagent_spawned` joins it; an agent the CLI spawns with no call (a goal's planner, workers, skeptics, summarizer) starts under its
//! own id; a `resumed_from` relaunches its source's row (observation 43).
use crate::grok_rows::{TurnCursor, grok_normalizer, only, stop, table, turn_cursor, with};
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::GrokNormalizer;
use orq_agent_host_ingestion_1::agent_host::ingestion::activities::{RuntimeEventToActivitiesOptions, runtime_event_to_activities};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RosterOptions, RuntimeEvent, fold_subagent_activities};
use rt::json;
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

const SESSION: &str = "01a05780-1220-7ee0-863c-3eed47284f9e";
const PROMPT: &str = "8792d6d3-a044-49bf-8168-af4aa4ba4c4e";

struct Rig {
    normalizer: GrokNormalizer,
    /// The turn a frame arrives in; `None` between turns.
    turn: TurnCursor,
    envelopes: Cell<i64>,
}

fn rig() -> Rig {
    let turn = turn_cursor(Some("turn-1"));
    let normalizer = grok_normalizer("t1", SESSION, turn.clone());
    normalizer.begin_turn();
    Rig { normalizer, turn, envelopes: Cell::new(0) }
}

impl Rig {
    fn envelope(&self, update: &Value, meta: Value) -> Value {
        let count = self.envelopes.get() + 1;
        self.envelopes.set(count);
        let base = json!({ "eventId": format!("{SESSION}-{count}"), "agentTimestampMs": 1_790_240_400_000_i64 + count });
        json!({ "sessionId": SESSION, "update": update, "_meta": with(base, meta) })
    }
    fn live(&self, update: Value) -> Vec<RuntimeEvent> {
        self.normalizer.handle_xai_notification("_x.ai/session_notification", &self.envelope(&update, json!({})))
    }
    fn replay(&self, update: Value) -> Vec<RuntimeEvent> {
        self.normalizer.handle_xai_notification("_x.ai/session/update", &self.envelope(&update, json!({ "isReplay": true })))
    }
    fn acp(&self, update: Value) -> Vec<RuntimeEvent> {
        self.normalizer.handle_session_update(&self.envelope(&update, json!({ "promptId": PROMPT })))
    }

    /// The model's `spawn_subagent` call: its first frame, then the update naming it.
    fn spawn_call(&self, tool_call_id: &str, description: &str, prompt: &str) -> Vec<RuntimeEvent> {
        let meta = json!({
            "x.ai/tool": { "version": 1, "name": "spawn_subagent", "kind": "task", "namespace": "grok_build", "label": "Subagent", "read_only": false }
        });
        let mut events = self.acp(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": "spawn_subagent",
            "rawInput": { "description": description, "prompt": prompt, "subagent_type": "explore", "capability_mode": "read-only" },
            "_meta": meta,
        }));
        events.extend(self.acp(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "kind": "other",
            "title": description,
            "rawInput": {
                "variant": "Task",
                "prompt": prompt,
                "description": description,
                "subagent_type": "explore",
                "run_in_background": true,
                "capability_mode": "read-only",
                "task_id": null,
            },
            "_meta": meta,
        })));
        events
    }

    /// The `spawn_subagent` call's TERMINAL update: its result text names the subagent it started, in the real session usually BEFORE that subagent's
    /// `subagent_spawned` arrives (the call is closed, and gone, by then).
    fn spawn_call_done(&self, tool_call_id: &str, subagent_id: &str, description: &str) -> Vec<RuntimeEvent> {
        let text = format!(
            "Subagent started in background.\nsubagent_id: {subagent_id}\ntype: explore\ndescription: {description}\n\n\
             When you need its result, use get_command_or_subagent_output with the subagent id."
        );
        self.acp(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "status": "completed",
            "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
            "rawOutput": { "type": "Text", "text": text },
        }))
    }

    fn backgrounded(&self) -> Vec<RuntimeEvent> {
        self.normalizer.handle_xai_notification(
            "_x.ai/task_backgrounded",
            &json!({
                "sessionId": SESSION,
                "update": {
                    "sessionUpdate": "task_backgrounded",
                    "tool_call_id": SHELL_CALL,
                    "task_id": SHELL_TASK,
                    "command": "./deploy.sh production",
                    "cwd": "/workspace",
                    "output_file": format!("/tmp/grok/terminal/{SHELL_TASK}.log"),
                    "description": "Run the production deploy",
                },
                "_meta": { "eventId": format!("{SESSION}-bg"), "agentTimestampMs": 1_790_240_400_000_i64 },
            }),
        )
    }

    /// A frame of a subagent's child session, on the ACP channel.
    fn child_acp(&self, child: &str, update: Value) -> Vec<RuntimeEvent> {
        self.normalizer.handle_session_update(&json!({ "sessionId": child, "update": update, "_meta": {} }))
    }

    /// The child's own `user_prompt_submit` hook: what precedes its prompt (fixtures 15–23, the 1.0.3 children).
    fn child_hook(&self, child: &str) -> Vec<RuntimeEvent> {
        let update = json!({ "sessionUpdate": "hook_execution", "event_name": "user_prompt_submit", "prompt_id": "p", "runs": [] });
        self.normalizer.handle_xai_notification("_x.ai/session_notification", &json!({ "sessionId": child, "update": update, "_meta": {} }))
    }

    /// The child's prompt, as its session echoes it: one `user_message_chunk` (fixtures 15–28).
    fn child_prompt(&self, child: &str, text: &str) -> Vec<RuntimeEvent> {
        self.child_acp(child, json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": text } }))
    }

    /// Who owns the child's words: the agent its session was joined to.
    fn owner_of(&self, child: &str) -> Option<String> {
        let words = self.child_acp(child, json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "working" } }));
        only(&words, "content.delta").first()?["agentId"].as_str().map(str::to_owned)
    }

    /// Each child finished with its output, in order: the `[taskId, summary]` of the ends.
    fn finish_all(&self, children: &[(&str, &str)]) -> Value {
        let ends: Vec<RuntimeEvent> = children.iter().flat_map(|(id, output)| self.live(finished(id, json!({ "output": output })))).collect();
        table(&only(&ends, "task.completed"), &["payload.taskId", "payload.summary"])
    }
}

fn no_warnings(events: &[RuntimeEvent]) {
    let warnings = table(&only(events, "runtime.warning"), &["payload.message"]);
    assert_eq!(warnings, json!([]), "a known private update is never a warning");
}

// --- real-shaped frames ---

fn spawned(id: &str, fields: Value) -> Value {
    let base = json!({
        "sessionUpdate": "subagent_spawned",
        "subagent_id": id,
        "parent_session_id": SESSION,
        "parent_prompt_id": PROMPT,
        "child_session_id": id,
        "subagent_type": "general-purpose",
        "description": "goal plan writer",
        "effective_context_source": "new",
        "model": "grok-4.6",
    });
    with(base, fields)
}

fn finished(id: &str, fields: Value) -> Value {
    let base = json!({
        "sessionUpdate": "subagent_finished",
        "subagent_id": id,
        "child_session_id": id,
        "status": "completed",
        "tool_calls": 44,
        "turns": 1,
        "duration_ms": 222_472,
        "tokens_used": 66_865,
        "output": "Done",
        "will_wake": false,
    });
    with(base, fields)
}

/// A finish that ended with an error: it carries no `output`.
fn finished_with_error(id: &str, fields: Value) -> Value {
    let mut update = finished(id, fields);
    json::delete(update.as_object_mut().unwrap(), "output");
    update
}

fn explore(id: &str, description: &str) -> Value {
    spawned(id, json!({ "subagent_type": "explore", "description": description, "capability_mode": "read-only", "role": "explore" }))
}

fn skeptic(id: &str) -> Value {
    spawned(id, json!({ "description": "goal achievement skeptic" }))
}

const AUDIT: &str = "Audit the handlers.";

fn retry(attempt: i64) -> Value {
    retry_of(attempt, "reqwest error stream: Transport error: error decoding response body")
}
fn retry_of(attempt: i64, reason: &str) -> Value {
    json!({ "sessionUpdate": "retry_state", "type": "retrying", "attempt": attempt, "max_retries": 15, "reason": reason })
}

fn checkpoint() -> Value {
    json!({
        "sessionUpdate": "compaction_checkpoint",
        "checkpoint_id": "da9439f2-d6e4-4479-9507-e7909c769b6a",
        "prompt_index_at_compaction": 3,
        "checkpoint_file": "compaction_checkpoints/da9439f2-d6e4-4479-9507-e7909c769b6a.json",
        "schema_version": 1,
        "created_at": "2026-09-24T13:08:42.539454633+00:00",
    })
}

const SHELL_CALL: &str = "call-e65cbd8d-df03-40ce-93fa-8a3356c00850-431";
const SHELL_TASK: &str = "call-e65cbd8d-df03-40ce-93fa-8a3356c00850-432";

fn task_completed(snapshot: Value, task_id: &str) -> Value {
    let base = json!({
        "task_id": task_id,
        "command": "./deploy.sh production",
        "cwd": "/workspace",
        "start_time": { "secs_since_epoch": 1_790_181_284, "nanos_since_epoch": 216_373_937 },
        "end_time": { "secs_since_epoch": 1_790_181_376, "nanos_since_epoch": 114_288_780 },
        "output": "Deploying…\ndone\n",
        "output_file": format!("/tmp/grok/terminal/{task_id}.log"),
        "truncated": false,
        "output_total_bytes": 17,
        "exit_code": 0,
        "signal": null,
        "completed": true,
        "kind": "bash",
        "block_waited": true,
        "explicitly_killed": false,
        "owner_session_id": SESSION,
        "description": "Run the production deploy",
        "is_backgrounded": true,
    });
    json!({ "sessionUpdate": "task_completed", "task_snapshot": with(base, snapshot), "will_wake": false })
}

// --- Subagents ---

/// a cancelled subagent stops with the CLI's reason; a failed one fails
#[test]
fn a_cancelled_subagent_stops_and_a_failed_one_fails() {
    let r = rig();
    r.live(skeptic("s1"));
    r.live(skeptic("s2"));
    let ends = |update: Value| table(&only(&r.live(update), "task.completed"), &["payload.status", "payload.summary"]);
    let cancelled = finished_with_error("s1", json!({ "status": "cancelled", "error": "Subagent was cancelled", "tool_calls": 119 }));
    assert_eq!(ends(cancelled), json!([["stopped", "Subagent was cancelled"]]));
    let failed = finished_with_error("s2", json!({ "status": "failed", "error": "model error" }));
    assert_eq!(ends(failed), json!([["failed", "model error"]]));
}

/// an explore subagent is the spawn_subagent call that launched it: the call starts it, the spawn joins it, and it runs detached
#[test]
fn an_explore_subagent_is_the_call_that_launched_it() {
    // The captured order (fixtures README observations 37 and 45): the call's first frame starts the agent under the call's id (its launch), so the
    // timeline shows the agent row instead of both; `subagent_spawned` then joins the child to it, by the id the call's answer reported, else the
    // open launch of the same description, held while two could be its, until the child's prompt or a call's answer decides. The goal engine's own
    // agents have no call: each starts under its own id.
    let r = rig();
    let mut launched = r.spawn_call("call-26", "Audit patients PHI IDOR", AUDIT);
    launched.extend(r.spawn_call("call-27", "Audit agenda IDOR", AUDIT));
    launched.extend(r.spawn_call("call-28", "Audit agenda IDOR", AUDIT));
    assert_eq!(
        table(&only(&launched, "task.started"), &["payload.taskId", "payload.toolUseId"]),
        json!([["call-26", "call-26"], ["call-27", "call-27"], ["call-28", "call-28"]])
    );
    let engines_own = "01a0d910-6f3a-7c33-b417-671c083d4219";
    let mut joined = r.live(explore("01a0d910-6f3a-7c33-b417-671c083d4211", "Audit agenda IDOR"));
    joined.extend(r.live(explore("01a0d910-6f3a-7c33-b417-671c083d4212", "Audit patients PHI IDOR")));
    joined.extend(r.live(explore("01a0d910-6f3a-7c33-b417-671c083d4213", "Audit agenda IDOR")));
    joined.extend(r.live(skeptic(engines_own)));
    no_warnings(&joined);
    assert_eq!(
        table(&only(&joined, "task.started"), &["payload.taskId", "payload.toolUseId", "payload.isBackgrounded"]),
        json!([[engines_own, engines_own, true]]),
        "the launched children join their calls' agents — only the engine's own agent starts"
    );
    // A child's end completes its call's agent: the patients audit is call-26's.
    let done = only(&r.live(finished("01a0d910-6f3a-7c33-b417-671c083d4212", json!({}))), "task.completed");
    assert_eq!(table(&done[..1], &["payload.taskId", "payload.toolUseId"]), json!([["call-26", "call-26"]]));
    // The call's answer ("Subagent started in background."): the run goes on without its call, said once.
    let detached = only(&r.spawn_call_done("call-27", "01a0d910-6f3a-7c33-b417-671c083d4211", "Audit agenda IDOR"), "task.updated");
    assert_eq!(table(&detached, &["payload.taskId", "payload.isBackgrounded"]), json!([["call-27", true]]));
}

/// in the real order — the call's result first, the spawn after — a subagent joins by the id the result names
#[test]
fn a_subagent_joins_by_the_id_the_result_names() {
    // The real session, rows 2090–2118: nine of ten calls complete, their answers naming their subagents, BEFORE those subagents'
    // `subagent_spawned`, in an order of their own. Two calls here even share a description, so pairing by description could not tell them apart; the
    // id in the answer can.
    let [sub_a, sub_b, sub_c, sub_d] = [
        "01a0d910-6f3a-7c33-b417-671c083d42a1",
        "01a0d910-6f3a-7c33-b417-671c083d42b2",
        "01a0d910-6f3a-7c33-b417-671c083d42c3",
        "01a0d910-6f3a-7c33-b417-671c083d42d4",
    ];
    let (doctors, billing) = ("Audit agenda doctors IDORs", "Audit billing accounting IDORs");
    let r = rig();
    r.spawn_call("call-9", doctors, AUDIT);
    r.spawn_call("call-10", doctors, AUDIT);
    r.spawn_call("call-11", billing, AUDIT);
    r.spawn_call_done("call-10", sub_b, doctors);
    r.spawn_call_done("call-9", sub_a, doctors);
    // SUB_B first: its call is the one whose answer named it, not the oldest launch of its description.
    let mut joined = r.live(explore(sub_b, doctors));
    joined.extend(r.live(explore(sub_a, doctors)));
    // Still open when its subagent arrives: the description pairing.
    joined.extend(r.live(explore(sub_c, billing)));
    assert!(only(&joined, "task.started").is_empty(), "each child joins its call's agent");
    assert_eq!(r.finish_all(&[(sub_a, "A"), (sub_b, "B"), (sub_c, "C")]), json!([["call-9", "A"], ["call-10", "B"], ["call-11", "C"]]));
    // The call that answered AFTER its spawn, joined by description already, leaves nothing behind for another subagent to take: a later spawn no
    // launch explains is an agent of its own.
    r.spawn_call_done("call-11", sub_c, billing);
    let unpaired = only(&r.live(explore(sub_d, billing)), "task.started");
    assert_eq!(table(&unpaired[..1], &["payload.taskId", "payload.toolUseId"]), json!([[sub_d, sub_d]]));
}

const AGENDA: &str = "Audit agenda IDOR";

/// a call the description pairing already gave away is never given to a second subagent
#[test]
fn a_call_already_paired_is_never_given_twice() {
    // Two open calls of one description; the subagent that really belongs to the NEWER call spawns first. Nothing the spawn says tells the two calls
    // apart, so its join waits; call-1's answer then names the OTHER subagent, which leaves call-2 as the only launch it can be. Joined to the
    // oldest call at once (the rule before), the two children were swapped between their calls' rows for good, and taking the id call-1's answer
    // names would have made ONE agent of both children.
    let (sub_x, sub_y) = ("01a0d910-6f3a-7c33-b417-671c083d4201", "01a0d910-6f3a-7c33-b417-671c083d4202");
    let r = rig();
    r.spawn_call("call-1", AGENDA, AUDIT);
    r.spawn_call("call-2", AGENDA, AUDIT);
    r.live(explore(sub_x, AGENDA));
    r.spawn_call_done("call-1", sub_y, AGENDA);
    r.spawn_call_done("call-2", sub_x, AGENDA);
    r.live(explore(sub_y, AGENDA));
    assert_eq!(r.owner_of(sub_x).as_deref(), Some("call-2"), "the call whose answer named it");
    assert_eq!(r.owner_of(sub_y).as_deref(), Some("call-1"), "the call whose answer named it");
    assert_eq!(r.finish_all(&[(sub_x, "x"), (sub_y, "y")]), json!([["call-2", "x"], ["call-1", "y"]]));
}

/// two launches of one description: each child joins the call whose prompt it received, whichever spawns first
#[test]
fn each_child_joins_the_call_whose_prompt_it_received() {
    // The real session spawned its children out of call order (rows 2101–2119: the fourth call's child first, the ninth and tenth swapped), and a
    // child's first frames are its hooks, then its prompt: the call's `prompt` argument verbatim, in one `user_message_chunk` (fixtures 15–28; all
    // 27 model launches of the 1.0.3 goal session). The prompt tells two launches of one description apart before any row of the child is routed.
    let (sub_a, sub_b) = ("01a0d910-6f3a-7c33-b417-671c083d42a5", "01a0d910-6f3a-7c33-b417-671c083d42b5");
    let r = rig();
    r.spawn_call("call-1", AGENDA, "Audit the agenda handlers.");
    r.spawn_call("call-2", AGENDA, "Audit the doctors handlers.");
    let mut held = r.live(explore(sub_b, AGENDA));
    held.extend(r.live(explore(sub_a, AGENDA)));
    held.extend(r.child_hook(sub_b));
    held.extend(r.child_hook(sub_a));
    held.extend(r.child_prompt(sub_b, "Audit the doctors handlers."));
    held.extend(r.child_prompt(sub_a, "Audit the agenda handlers."));
    assert_eq!(held, [], "a join waiting for its evidence writes nothing");
    assert_eq!(r.owner_of(sub_b).as_deref(), Some("call-2"));
    assert_eq!(r.owner_of(sub_a).as_deref(), Some("call-1"));
    let progress = r.live(json!({ "sessionUpdate": "subagent_progress", "subagent_id": sub_b, "tokens_used": 10 }));
    assert_eq!(table(&only(&progress, "task.progress"), &["payload.taskId"]), json!([["call-2"]]));
    assert_eq!(r.finish_all(&[(sub_a, "a"), (sub_b, "b")]), json!([["call-1", "a"], ["call-2", "b"]]));
}

/// a prompt streamed in pieces still tells the launches apart
#[test]
fn a_prompt_in_pieces_still_tells_the_launches_apart() {
    let (sub_a, sub_b) = ("01a0d910-6f3a-7c33-b417-671c083d42a6", "01a0d910-6f3a-7c33-b417-671c083d42b6");
    let r = rig();
    r.spawn_call("call-1", AGENDA, "Audit the handlers of the agenda.");
    r.spawn_call("call-2", AGENDA, "Audit the handlers of the doctors.");
    r.live(explore(sub_b, AGENDA));
    r.live(explore(sub_a, AGENDA));
    r.child_prompt(sub_b, "Audit the handlers");
    r.child_prompt(sub_b, " of the doctors.");
    assert_eq!(r.owner_of(sub_b).as_deref(), Some("call-2"));
    // The other child is decided by elimination: call-1 is the only launch left.
    assert_eq!(r.owner_of(sub_a).as_deref(), Some("call-1"));
}

/// launches identical in every argument are told apart by nothing before an answer: the oldest, at the child's first row
#[test]
fn identical_launches_go_to_the_oldest_at_the_first_row() {
    // Two launches of one description, one prompt, one type: every row either agent shows reads the same, so the child takes the oldest open call
    // when its first row must be routed (the rule before the wait), and an answer naming it before that decides it instead.
    let (sub_x, sub_y) = ("01a0d910-6f3a-7c33-b417-671c083d4207", "01a0d910-6f3a-7c33-b417-671c083d4208");
    let r = rig();
    r.spawn_call("call-1", AGENDA, AUDIT);
    r.spawn_call("call-2", AGENDA, AUDIT);
    r.live(explore(sub_y, AGENDA));
    r.live(explore(sub_x, AGENDA));
    r.child_prompt(sub_y, AUDIT);
    assert_eq!(r.owner_of(sub_y).as_deref(), Some("call-1"), "nothing told them apart: the oldest open call");
    assert_eq!(r.owner_of(sub_x).as_deref(), Some("call-2"));
}

/// an echo that is one call's whole prompt and only the start of another's is that call's child
#[test]
fn an_echo_of_a_whole_prompt_is_that_calls_child() {
    // Every capture delivers the echo as ONE chunk, so an echo equal to a candidate's whole prompt is that candidate's, even when it is also how an
    // older call's longer prompt begins. The prefix rule alone kept both, and the oldest took the child at its first row.
    let (sub_a, sub_b) = ("01a0d910-6f3a-7c33-b417-671c083d42ab", "01a0d910-6f3a-7c33-b417-671c083d42bb");
    let r = rig();
    r.spawn_call("call-1", AGENDA, "Audit the handlers and the tests.");
    r.spawn_call("call-2", AGENDA, "Audit the handlers");
    r.live(explore(sub_b, AGENDA));
    r.live(explore(sub_a, AGENDA));
    r.child_prompt(sub_b, "Audit the handlers");
    assert_eq!(r.owner_of(sub_b).as_deref(), Some("call-2"));
    assert_eq!(r.owner_of(sub_a).as_deref(), Some("call-1"));
}

/// a spawn of the CLI's own whose echo is no open call's prompt is an agent of its own, and takes no call
#[test]
fn a_spawn_of_the_clis_own_takes_no_call() {
    // A goal's skeptic spawned while two model calls of other descriptions are open: nothing it says rules them out, so it is held, and neither the
    // answer naming the first call's child (which leaves one call) nor the oldest-first rule may give it a call its prompt never was. Its echo
    // begins no candidate's prompt and no candidate's prompt begins it: it is none of them, and starts under its own id as an unexplained spawn does.
    let [sub_s, sub_a, sub_b] =
        ["01a0d910-6f3a-7c33-b417-671c083d42cc", "01a0d910-6f3a-7c33-b417-671c083d42ac", "01a0d910-6f3a-7c33-b417-671c083d42bc"];
    let billing = "Audit billing IDOR";
    let r = rig();
    r.spawn_call("call-1", AGENDA, "Audit the agenda handlers.");
    r.spawn_call("call-2", billing, "Audit the billing handlers.");
    assert_eq!(r.live(skeptic(sub_s)), []);
    r.spawn_call_done("call-1", sub_a, AGENDA);
    let own = r.child_prompt(sub_s, "You are a goal achievement skeptic. Check the goal.");
    assert_eq!(table(&only(&own, "task.started"), &["payload.taskId", "payload.toolUseId"]), json!([[sub_s, sub_s]]));
    r.live(explore(sub_a, AGENDA));
    r.live(explore(sub_b, billing));
    assert_eq!([sub_s, sub_a, sub_b].map(|child| r.owner_of(child).unwrap()), [sub_s, "call-1", "call-2"]);
}

/// a launch the user declined is no candidate for a child of its description
#[test]
fn a_declined_launch_is_no_candidate() {
    // Supervised, the CLI asks before it spawns (observation 49): of two calls of one description, one approved and one declined, only the approved
    // one has a child, even when its spawn arrives before the other's refusal.
    let sub_x = "01a0d910-6f3a-7c33-b417-671c083d4209";
    let r = rig();
    r.spawn_call("call-1", AGENDA, AUDIT);
    r.spawn_call("call-2", AGENDA, AUDIT);
    r.live(explore(sub_x, AGENDA));
    let declined = r.acp(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call-1",
        "status": "failed",
        "content": [{ "type": "content", "content": { "type": "text", "text": "User rejected the execution for tool `spawn_subagent`" } }],
    }));
    let ends = |events: &[RuntimeEvent]| table(&only(events, "task.completed"), &["payload.taskId", "payload.status"]);
    assert_eq!(ends(&declined), json!([["call-1", "stopped"]]), "a spawn that never ran is stopped, never failed");
    assert_eq!(r.owner_of(sub_x).as_deref(), Some("call-2"));
    assert_eq!(ends(&r.live(finished(sub_x, json!({ "output": "x" })))), json!([["call-2", "completed"]]));
}

/// a Stop while a join waits decides it as before: no child is left without its agent
#[test]
fn a_stop_while_a_join_waits_decides_it() {
    let sub_x = "01a0d910-6f3a-7c33-b417-671c083d420a";
    let r = rig();
    r.spawn_call("call-1", AGENDA, "Audit the agenda handlers.");
    r.spawn_call("call-2", AGENDA, "Audit the doctors handlers.");
    r.live(explore(sub_x, AGENDA));
    let cut = r.normalizer.cut_turn_calls("Stopped.");
    assert_eq!(
        table(&only(&cut, "task.completed"), &["payload.taskId", "payload.summary"]),
        json!([["call-2", "Stopped before it started."]]),
        "the child took the oldest call; only the other one never started"
    );
    assert!(only(&cut, "task.started").is_empty());
    assert_eq!(r.owner_of(sub_x).as_deref(), Some("call-1"));
}

/// a call that answered with its child's id is never taken by another child of its description
#[test]
fn an_answered_call_is_never_taken_by_another_child() {
    // The same pair, answered in between: call-1's answer names SUB_Y before SUB_X spawns, so SUB_X is not call-1's child, whatever its description.
    let (sub_x, sub_y) = ("01a0d910-6f3a-7c33-b417-671c083d4203", "01a0d910-6f3a-7c33-b417-671c083d4204");
    let r = rig();
    r.spawn_call("call-1", AGENDA, AUDIT);
    r.spawn_call("call-2", AGENDA, AUDIT);
    r.spawn_call_done("call-1", sub_y, AGENDA);
    r.live(explore(sub_x, AGENDA));
    r.spawn_call_done("call-2", sub_x, AGENDA);
    r.live(explore(sub_y, AGENDA));
    assert_eq!(r.finish_all(&[(sub_x, "x"), (sub_y, "y")]), json!([["call-2", "x"], ["call-1", "y"]]));
}

/// a goal's planner, workers, skeptics and summarizer show on the roster as agents
#[test]
fn a_goals_agents_show_on_the_roster() {
    // Through the real ingestion and the real roster fold: the path the client renders from.
    let r = rig();
    let mut events = r.live(spawned("plan", json!({})));
    events.extend(r.live(finished("plan", json!({}))));
    events.extend(r.spawn_call("call-26", "Audit patients PHI IDOR", AUDIT));
    events.extend(r.live(explore("w1", "Audit patients PHI IDOR")));
    let worked = json!({ "tokens_used": 126_413, "tool_calls": 64, "duration_ms": 591_179, "output": "Two IDORs fixed." });
    events.extend(r.live(finished("w1", worked)));
    events.extend(r.live(skeptic("k1")));
    events.extend(r.live(skeptic("k2")));
    events.extend(r.live(finished("k1", json!({ "output": "NOT ACHIEVED" }))));
    events.extend(r.live(finished_with_error("k2", json!({ "status": "cancelled", "error": "Subagent was cancelled" }))));
    // A resumed skeptic is a NEW id naming the old one (`resumed_from`), with no call behind it: a new run of the SAME agent (the relaunch contract,
    // observation 43), whose answer is that agent's result.
    events.extend(r.live(with(skeptic("k3"), json!({ "effective_context_source": "resumed", "resumed_from": "k1" }))));
    events.extend(r.live(finished("k3", json!({ "turns": 3, "output": "ACHIEVED" }))));
    events.extend(r.live(spawned("sum", json!({ "description": "goal summarizer", "capability_mode": "read-only" }))));
    no_warnings(&events);
    let activities: Vec<_> =
        events.iter().flat_map(|event| runtime_event_to_activities(event, RuntimeEventToActivitiesOptions::default())).map(Rc::new).collect();
    let roster = fold_subagent_activities(&activities, RosterOptions { session_live: Some(true) });
    let roster: Vec<Value> = roster.iter().map(json::to_value).collect();
    let expected = json!([
        ["plan", "agent", "goal plan writer", "completed"],
        // The model's worker is its spawn call: the launch the timeline shows.
        ["call-26", "agent", "Audit patients PHI IDOR", "completed"],
        ["k1", "agent", "goal achievement skeptic", "completed"],
        ["k2", "agent", "goal achievement skeptic", "interrupted"],
        ["sum", "agent", "goal summarizer", "running"],
    ]);
    assert_eq!(table(&roster, &["id", "agentKind", "title", "status"]), expected);
    assert_eq!(roster[2]["result"], "ACHIEVED", "the resumed run's answer");
    let worker = &roster[1];
    assert_eq!(worker["role"], "explore");
    assert_eq!(worker["model"], "grok-4.6");
    assert_eq!(worker["result"], "Two IDORs fixed.");
    assert_eq!(worker["usage"], json!({ "totalTokens": 126_413, "toolUses": 64, "durationMs": 591_179 }));
}

/// a repeated spawn frame starts nothing twice; a finish naming no agent this session knows writes nothing
#[test]
fn a_repeated_spawn_starts_nothing_twice() {
    let r = rig();
    assert_eq!(only(&r.live(spawned("s1", json!({}))), "task.started").len(), 1);
    assert_eq!(r.live(spawned("s1", json!({ "model": "grok-4.6" }))), []);
    // A subagent of another process (a host restart since) is no agent of this session's: its end names nothing here, and the host's first load
    // closes what a dead process left running (`leftoverWorkClosings`).
    assert_eq!(r.live(finished("s0", json!({ "output": "late result" }))), []);
}

/// a subagent_spawned without an id is one visible warning; a finish without one writes nothing
#[test]
fn a_spawn_without_an_id_is_one_warning() {
    // A known kind of frame missing the id every row keys on is a protocol change worth seeing (§10: never a silent drop); a finish without an id
    // names no agent to end.
    let r = rig();
    let warned: Vec<Value> = r.live(json!({ "sessionUpdate": "subagent_spawned", "description": "x" })).iter().map(json::to_value).collect();
    assert_eq!(table(&warned, &["type"]), json!([["runtime.warning"]]));
    assert_eq!(r.live(json!({ "sessionUpdate": "subagent_finished", "status": "completed" })), []);
}

// --- retry_state ---

/// a retry episode keeps the running turn visibly alive, once per episode
#[test]
fn a_retry_episode_keeps_the_turn_alive_once() {
    // Claude's `api_retry` precedent: a transport retry heartbeat is not a timeline row. It is `session.state.changed {running}`, which ingestion
    // folds into the state the turn already has (nothing is written), while the host's turn watchdog sees activity.
    let r = rig();
    let mut events = r.live(retry(1));
    events.extend(r.live(retry(2)));
    events.extend(r.live(retry(3)));
    // The same request retried after partial output: still one episode.
    events.extend(r.acp(json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "Thinking" } })));
    events.extend(r.live(retry(4)));
    // A new failure starts over at 1: a second episode.
    let reason = "API error (status 500 Internal Server Error)";
    events.extend(r.live(retry_of(1, reason)));
    no_warnings(&events);
    let heartbeats = only(&events, "session.state.changed");
    let episode = json!(["running", "retry_state:1/15", "turn-1"]);
    assert_eq!(table(&heartbeats, &["payload.state", "payload.reason", "turnId"]), json!([episode, episode]));
    assert_eq!(heartbeats[1]["payload"]["detail"], json!({ "reason": reason }));
}

/// a retry between turns flips nothing: an idle session must not read as running
#[test]
fn a_retry_between_turns_flips_nothing() {
    let r = rig();
    r.turn.take();
    assert_eq!(r.live(retry(1)), []);
}

/// a new turn opens a new episode
#[test]
fn a_new_turn_opens_a_new_episode() {
    let r = rig();
    assert_eq!(r.live(retry(1)).len(), 1);
    r.normalizer.end_turn();
    r.normalizer.begin_turn();
    r.turn.replace(Some("turn-2".to_owned()));
    let events: Vec<Value> = r.live(retry(2)).iter().map(json::to_value).collect();
    assert_eq!(table(&events, &["type", "turnId", "payload.state"]), json!([["session.state.changed", "turn-2", "running"]]));
}

// --- compaction_checkpoint, task_completed ---

/// compaction_checkpoint is known and silent: auto_compact_completed carries the boundary
#[test]
fn compaction_checkpoint_is_known_and_silent() {
    let r = rig();
    assert_eq!(r.live(checkpoint()), []);
    let boundary = json!({ "sessionUpdate": "auto_compact_completed", "tokens_before": 350_067, "tokens_after": 20_312, "summary_preview": null });
    assert_eq!(
        table(&only(&r.live(boundary), "thread.state.changed"), &["payload.state"]),
        json!([["compacted"]]),
        "one marker, from the update that is the boundary"
    );
}

/// task_completed closes the background shell it names, with its exit code
#[test]
fn task_completed_closes_the_shell_it_names() {
    let cases = [
        (json!({}), "completed", Some(0)),
        (json!({ "exit_code": 2 }), "failed", Some(2)),
        (json!({ "exit_code": null, "signal": "killed", "explicitly_killed": true }), "stopped", None),
        (json!({ "exit_code": null, "signal": "segfault" }), "failed", None),
    ];
    for (snapshot, status, exit_code) in cases {
        let r = rig();
        assert_eq!(only(&r.backgrounded(), "task.started").len(), 1);
        r.turn.replace(Some("turn-2".to_owned()));
        let events = r.live(task_completed(snapshot.clone(), SHELL_TASK));
        no_warnings(&events);
        let completed = only(&events, "task.completed");
        assert_eq!(completed.len(), 1);
        let payload = &completed[0]["payload"];
        assert_eq!(payload["status"], status, "{snapshot}");
        assert_eq!(payload.get("exitCode").cloned(), exit_code.map(Value::from), "{snapshot}");
        assert_eq!(payload["taskId"], SHELL_TASK);
        assert_eq!(payload["agentKind"], "background");
        assert_eq!(payload["toolUseId"], SHELL_CALL);
        assert_eq!(completed[0]["turnId"], "turn-1", "with the turn that started it");
        assert_eq!(stop(&r.normalizer), [], "closed: nothing left to stop");
    }
}

/// task_completed for a shell the thread never showed is silent, and a finished shell is not reopened
#[test]
fn task_completed_of_an_unknown_shell_is_silent() {
    let r = rig();
    assert_eq!(r.live(task_completed(json!({}), "call-unknown-1")), []);
    r.backgrounded();
    r.live(task_completed(json!({}), SHELL_TASK));
    // A later roster snapshot that still lists it must not start it again.
    let listed = json!([{ "task_id": SHELL_TASK, "command": "./deploy.sh production", "kind": "bash", "status": "completed" }]);
    let snapshot = r.live(json!({ "sessionUpdate": "background_tasks", "tasks": listed }));
    assert!(only(&snapshot, "task.started").is_empty());
}

// --- Replay, and the fallback ---

/// replayed frames of all five kinds emit nothing and leave nothing live
#[test]
fn replayed_frames_emit_nothing() {
    let r = rig();
    for update in [spawned("s1", json!({})), retry(1), checkpoint(), task_completed(json!({}), SHELL_TASK), finished("s0", json!({}))] {
        assert_eq!(r.replay(update.clone()), [], "{}", update["sessionUpdate"]);
    }
    assert_eq!(stop(&r.normalizer), [], "a replayed spawn is the past, not a live agent");
}

/// an unknown private update still warns
#[test]
fn an_unknown_private_update_still_warns() {
    let events = rig().live(json!({ "sessionUpdate": "definitely_new_update", "payload": 1 }));
    let warnings = table(&only(&events, "runtime.warning"), &["payload.detail"]);
    assert_eq!(warnings, json!([[{ "sessionUpdate": "definitely_new_update" }]]));
}
