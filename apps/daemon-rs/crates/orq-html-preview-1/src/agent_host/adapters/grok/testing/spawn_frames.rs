//! Port of apps/daemon/src/agent-host/adapters/grok/testing/spawn-frames.ts
//!
//! `session/update` bodies of Grok's `spawn_subagent` calls, for the normaliser's tests: the shape every captured tool call has, filled with what
//! the captures do not reach.
use serde_json::{Value, json};

/// The `_meta` of a `spawn_subagent` call. `kind` is not captured for this tool; `other` is in the CLI's kind vocabulary and nothing reads it.
fn spawn_meta() -> Value {
    json!({ "x.ai/tool": {
        "version": 1, "name": "spawn_subagent", "kind": "other", "namespace": "grok_build", "label": "Spawn Subagent", "read_only": false,
    } })
}

/// Subagent ids are UUIDv7 ("Subagent id must be a UUIDv7", the CLI's own message).
pub const SUB_A: &str = "01a0c1a9-7b2e-7c3d-8e4f-0123456789ab";
pub const SUB_B: &str = "01a0c1aa-1111-7222-8333-444455556666";

pub fn spawn_start(call_id: &str, input: Value) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": call_id,
        "title": "spawn_subagent",
        "rawInput": input,
        "_meta": spawn_meta(),
    })
}

pub fn spawn_end(call_id: &str, status: &str, text: &str, raw_output: Option<Value>) -> Value {
    let mut update = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": call_id,
        "status": status,
        "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
    });
    if let Some(raw_output) = raw_output {
        update["rawOutput"] = raw_output;
    }
    update
}

/// The foreground completion tag: the child ran to its end (`SubagentCompletedOutput`).
pub fn completion(subagent_id: Option<&str>) -> Option<Value> {
    let mut tag = json!({ "type": "SubagentCompleted" });
    if let Some(id) = subagent_id {
        tag["subagent_id"] = id.into();
    }
    Some(tag)
}

/// A spawn's text answer: a background launch's, or a foreground one the CLI moved to the background ("Subagent took longer than the foreground
/// budget and was moved to the background…", the binary's own string). T3's tests name the `Text` shape; not captured here.
pub fn text_answer(subagent_id: &str, lead: &str) -> Option<Value> {
    Some(json!({ "type": "Text", "text": format!("{lead}\nsubagent_id: {subagent_id}\ntype: general-purpose\ndescription: run tests") }))
}
