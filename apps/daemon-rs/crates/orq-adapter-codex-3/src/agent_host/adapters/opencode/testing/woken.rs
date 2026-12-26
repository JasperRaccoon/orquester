//! Port of apps/daemon/src/agent-host/adapters/opencode/testing/woken.ts
//!
//! OpenCode adapter, test support: the frames of a parent session a background `task` call's answer wakes, in the order 1.18.32
//! sends them.
//!
//! Read from the source, not captured (fixtures README observation 27): `TaskTool.injectBackgroundResult` prompts the calling session
//! through `SessionPrompt.prompt` (the path a `prompt_async` takes) with the child's answer as a user message whose one text part is
//! `synthetic`, its id minted by the server; the session then runs its reply: `busy`, the reply's assistant message naming that prompt
//! as its parent, its parts, its completion, and `busy` → `idle` → `session.idle`. Each frame here mirrors fixture 12's own (lines
//! 122-123, 186-187, 197-202, 177-179), which `normalize_replay_test.rs` clones verbatim.
use crate::agent_host::adapters::opencode::protocol::OpenCodeRawEvent;
use serde_json::{Map, Value, json};

/// When these frames say they happened, `created` as 1.18.32 stamps a message: milliseconds since the epoch (fixture 12, line
/// 187). A test that reads times runs its clocks from here.
const CREATED: i64 = 1_789_961_358_831;

fn frame(r#type: &str, properties: Value) -> OpenCodeRawEvent {
    OpenCodeRawEvent { id: None, r#type: r#type.to_owned(), properties: Some(properties) }
}

/// `{ ...base, ...over }`.
fn spread(mut base: Value, over: Value) -> Value {
    if let (Value::Object(base), Value::Object(over)) = (&mut base, over) {
        base.extend(over);
    }
    base
}

/// What [`injected_answer`] says.
#[derive(Clone, Copy, Debug, Default)]
pub struct InjectedAnswerInput<'a> {
    pub session_id: &'a str,
    pub prompt_id: &'a str,
    pub child_id: &'a str,
    pub answer: &'a str,
    /// `"list files"` by default.
    pub description: Option<&'a str>,
}

/// The answer a background run's end prompts its caller with: the user message, then its one `synthetic` text part, the `task` tool's
/// envelope naming the child, as `normalize.rs`'s `takeBackgroundResult` reads it.
pub fn injected_answer(input: InjectedAnswerInput) -> Vec<OpenCodeRawEvent> {
    let InjectedAnswerInput { session_id, prompt_id, child_id, answer, description } = input;
    let envelope = [
        &format!("<task id=\"{child_id}\" state=\"completed\">"),
        &format!("<summary>Background task completed: {}</summary>", description.unwrap_or("list files")),
        "<task_result>",
        answer,
        "</task_result>",
        "</task>",
    ]
    .join("\n");
    vec![
        frame(
            "message.updated",
            json!({
                "sessionID": session_id,
                "info": {
                    "id": prompt_id,
                    "role": "user",
                    "sessionID": session_id,
                    "time": { "created": CREATED },
                    "agent": "build",
                    "model": { "providerID": "openrouter", "modelID": "google/gemini-3.1-flash-lite" }
                }
            }),
        ),
        frame(
            "message.part.updated",
            json!({
                "sessionID": session_id,
                "part": {
                    "type": "text",
                    "synthetic": true,
                    "text": envelope,
                    "messageID": prompt_id,
                    "sessionID": session_id,
                    "id": format!("prt_{prompt_id}")
                },
                "time": CREATED
            }),
        ),
    ]
}

/// One reply of a woken run, in three stretches a test can feed apart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WokenReply {
    /// The run's `busy`, then the reply's assistant message: the frame that names the prompt.
    pub begins: Vec<OpenCodeRawEvent>,
    /// Its step starting and its text part opening and streaming.
    pub streams: Vec<OpenCodeRawEvent>,
    /// The text closing, the step finishing (with its tokens), the message finishing and completing.
    pub ends: Vec<OpenCodeRawEvent>,
}

/// A step's usage, as `step-finish` and the finished message carry it (fixture 12, line 201).
fn tokens() -> Value {
    json!({ "total": 43_950, "input": 1_346, "output": 13, "reasoning": 77, "cache": { "write": 0, "read": 42_514 } })
}

/// What [`woken_reply`] and [`compaction_summary`] say.
#[derive(Clone, Copy, Debug, Default)]
pub struct WokenReplyInput<'a> {
    pub session_id: &'a str,
    pub prompt_id: &'a str,
    pub reply_id: &'a str,
    pub text: &'a str,
}

/// The reply `reply_id` answering `prompt_id` with `text`.
pub fn woken_reply(input: WokenReplyInput) -> WokenReply {
    let WokenReplyInput { session_id, prompt_id, reply_id, text } = input;
    let info = |over: Value| {
        let base = json!({
            "id": reply_id,
            "parentID": prompt_id,
            "role": "assistant",
            "mode": "build",
            "agent": "build",
            "cost": 0,
            "tokens": { "input": 0, "output": 0, "reasoning": 0, "cache": { "read": 0, "write": 0 } },
            "modelID": "google/gemini-3.1-flash-lite",
            "providerID": "openrouter",
            "time": { "created": CREATED },
            "sessionID": session_id
        });
        frame("message.updated", json!({ "sessionID": session_id, "info": spread(base, over) }))
    };
    let part = |fields: Value| {
        let part = spread(json!({ "messageID": reply_id, "sessionID": session_id }), fields);
        frame("message.part.updated", json!({ "sessionID": session_id, "part": part, "time": CREATED }))
    };
    let text_id = format!("prt_text_{reply_id}");
    WokenReply {
        begins: vec![frame("session.status", json!({ "sessionID": session_id, "status": { "type": "busy" } })), info(json!({}))],
        streams: vec![
            part(json!({ "id": format!("prt_start_{reply_id}"), "type": "step-start" })),
            part(json!({ "id": text_id, "type": "text", "text": "", "time": { "start": CREATED } })),
            frame(
                "message.part.delta",
                json!({ "sessionID": session_id, "messageID": reply_id, "partID": text_id, "field": "text", "delta": text }),
            ),
        ],
        ends: vec![
            part(json!({ "id": text_id, "type": "text", "text": text, "time": { "start": CREATED, "end": CREATED + 72 } })),
            part(json!({
                "id": format!("prt_step_{reply_id}"),
                "reason": "stop",
                "type": "step-finish",
                "tokens": tokens(),
                "cost": 0.00153435
            })),
            info(json!({ "cost": 0.00153435, "tokens": tokens(), "finish": "stop" })),
            info(json!({
                "cost": 0.00153435,
                "tokens": tokens(),
                "finish": "stop",
                "time": { "created": CREATED, "completed": CREATED + 1_200 }
            })),
        ],
    }
}

/// What [`compaction_prompt`] says.
#[derive(Clone, Copy, Debug, Default)]
pub struct CompactionPromptInput<'a> {
    pub session_id: &'a str,
    pub prompt_id: &'a str,
    pub auto: bool,
}

/// A compaction's prompt, as 1.18.32's `SessionCompaction.create` writes it: a user message whose one part is `{type: "compaction",
/// auto}`: `auto: false` for a `/compact` (`summarize`, fixture 09 line 89), `auto: true` for the one a run starts itself when its
/// context overflowed (read from the source).
pub fn compaction_prompt(input: CompactionPromptInput) -> Vec<OpenCodeRawEvent> {
    let CompactionPromptInput { session_id, prompt_id, auto } = input;
    vec![
        frame(
            "message.updated",
            json!({
                "sessionID": session_id,
                "info": {
                    "id": prompt_id,
                    "role": "user",
                    "sessionID": session_id,
                    "agent": "build",
                    "model": { "providerID": "openrouter", "modelID": "google/gemini-3.1-flash-lite" },
                    "time": { "created": CREATED }
                }
            }),
        ),
        frame(
            "message.part.updated",
            json!({
                "sessionID": session_id,
                "part": {
                    "id": format!("prt_{prompt_id}"),
                    "messageID": prompt_id,
                    "sessionID": session_id,
                    "type": "compaction",
                    "auto": auto
                },
                "time": CREATED
            }),
        ),
    ]
}

/// The summary a compaction writes: an assistant message answering its prompt with `mode` and `agent` `"compaction"` and `summary:
/// true` (fixture 09 line 91; `SessionCompaction.process`), streaming like any reply.
pub fn compaction_summary(input: WokenReplyInput) -> WokenReply {
    let as_summary = |mut frames: Vec<OpenCodeRawEvent>| {
        for frame in frames.iter_mut().filter(|frame| frame.r#type == "message.updated") {
            if let Some(info) = frame.properties.as_mut().and_then(|properties| properties.get_mut("info")).and_then(Value::as_object_mut) {
                let summary: Map<String, Value> =
                    [("mode", json!("compaction")), ("agent", json!("compaction")), ("summary", json!(true))].map(|(key, value)| (key.to_owned(), value)).into_iter().collect();
                info.extend(summary);
            }
        }
        frames
    };
    let WokenReply { begins, streams, ends } = woken_reply(input);
    WokenReply { begins: as_summary(begins), streams: as_summary(streams), ends: as_summary(ends) }
}

/// What an automatic compaction writes once its summary is done (read from 1.18.32's `SessionCompaction.process`): the prompt the run
/// goes on with (a user message whose one text part is `synthetic`, marked `metadata.compaction_continue`), then `session.compacted`.
pub fn compaction_continues(session_id: &str, prompt_id: &str) -> Vec<OpenCodeRawEvent> {
    vec![
        frame(
            "message.updated",
            json!({
                "sessionID": session_id,
                "info": { "id": prompt_id, "role": "user", "sessionID": session_id, "agent": "build", "time": { "created": CREATED } }
            }),
        ),
        frame(
            "message.part.updated",
            json!({
                "sessionID": session_id,
                "part": {
                    "id": format!("prt_{prompt_id}"),
                    "messageID": prompt_id,
                    "sessionID": session_id,
                    "type": "text",
                    "metadata": { "compaction_continue": true },
                    "synthetic": true,
                    "text": "Continue if you have next steps, or stop and ask for clarification if you are unsure how to proceed.",
                    "time": { "start": CREATED, "end": CREATED }
                },
                "time": CREATED
            }),
        ),
        frame("session.compacted", json!({ "sessionID": session_id })),
    ]
}

/// What [`child_launch`] launches.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChildLaunchInput<'a> {
    pub session_id: &'a str,
    pub child_id: &'a str,
    pub call_id: &'a str,
    pub description: &'a str,
    /// The part's `input.prompt` (what the child is asked, which its start carries); the `description` when not named. A test of the
    /// prompt names one of its own, or it could not tell the two fields apart.
    pub prompt: Option<&'a str>,
    pub background: bool,
}

/// A `task` call launching child `child_id`, as 1.18.32 sends it: the child's own `session.created`, then the parent's `task` part
/// `running`, naming the child (fixture 12, lines 141-142). In the `background`, the part then completes at once with the tool's
/// "still working" envelope, `metadata.background` and a `jobId` (`TaskTool.execute`, read from the source); in the foreground it
/// stays running while the child works.
pub fn child_launch(input: ChildLaunchInput) -> Vec<OpenCodeRawEvent> {
    let ChildLaunchInput { session_id, child_id, call_id, description, prompt, background } = input;
    let metadata = json!({
        "parentSessionId": session_id,
        "sessionId": child_id,
        "model": { "providerID": "openrouter", "modelID": "google/gemini-3.1-flash-lite" }
    });
    let task_input = json!({ "subagent_type": "explore", "description": description, "prompt": prompt.unwrap_or(description) });
    let part = |state: Value| {
        frame(
            "message.part.updated",
            json!({
                "sessionID": session_id,
                "part": {
                    "id": format!("prt_{call_id}"),
                    "messageID": format!("msg_launch_{call_id}"),
                    "sessionID": session_id,
                    "type": "tool",
                    "tool": "task",
                    "callID": call_id,
                    "state": state
                },
                "time": CREATED
            }),
        )
    };
    let mut frames = vec![
        frame(
            "session.created",
            json!({
                "sessionID": child_id,
                "info": { "id": child_id, "parentID": session_id, "title": format!("{description} (@explore subagent)"), "agent": "explore" }
            }),
        ),
        part(json!({ "status": "running", "title": description, "input": task_input, "metadata": metadata, "time": { "start": CREATED } })),
    ];
    if background {
        let envelope = [
            &format!("<task id=\"{child_id}\" state=\"running\">"),
            "<summary>Background task started</summary>",
            "<task_result>",
            "The task is working in the background. You will be notified automatically when it finishes.",
            "</task_result>",
            "</task>",
        ]
        .join("\n");
        frames.push(part(json!({
            "status": "completed",
            "title": description,
            "input": task_input,
            "metadata": spread(metadata, json!({ "background": true, "jobId": child_id })),
            "output": envelope,
            "time": { "start": CREATED, "end": CREATED + 40 }
        })));
    }
    frames
}

/// The run's end: its last `busy`, then `idle` and `session.idle` (fixture 12, lines 177-179).
pub fn run_settles(session_id: &str) -> Vec<OpenCodeRawEvent> {
    vec![
        frame("session.status", json!({ "sessionID": session_id, "status": { "type": "busy" } })),
        frame("session.status", json!({ "sessionID": session_id, "status": { "type": "idle" } })),
        frame("session.idle", json!({ "sessionID": session_id })),
    ]
}
