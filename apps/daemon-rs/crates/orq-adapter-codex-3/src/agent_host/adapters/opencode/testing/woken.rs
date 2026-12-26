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
    let _ = input;
    todo!()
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
    let _ = input;
    todo!()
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
    let _ = input;
    todo!()
}

/// The summary a compaction writes: an assistant message answering its prompt with `mode` and `agent` `"compaction"` and `summary:
/// true` (fixture 09 line 91; `SessionCompaction.process`), streaming like any reply.
pub fn compaction_summary(input: WokenReplyInput) -> WokenReply {
    let _ = input;
    todo!()
}

/// What an automatic compaction writes once its summary is done (read from 1.18.32's `SessionCompaction.process`): the prompt the run
/// goes on with (a user message whose one text part is `synthetic`, marked `metadata.compaction_continue`), then `session.compacted`.
pub fn compaction_continues(session_id: &str, prompt_id: &str) -> Vec<OpenCodeRawEvent> {
    let _ = (session_id, prompt_id);
    todo!()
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
    let _ = input;
    todo!()
}

/// The run's end: its last `busy`, then `idle` and `session.idle` (fixture 12, lines 177-179).
pub fn run_settles(session_id: &str) -> Vec<OpenCodeRawEvent> {
    let _ = session_id;
    todo!()
}
