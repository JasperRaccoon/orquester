//! Port of packages/api/src/agent-chat/delegation.ts
//!
//! Delegated tasks as their parent sees them (`create_session` with `delegate: true`, lineage relation `delegate`): what a
//! child is doing, in one line; why a child stopped when its parent did; and the notice a parent gets when a child is blocked
//! on its user.
//!
//! One spelling shared by the agent host (the summary's preview, the stop marker it writes), the daemon (the stop cascade, the
//! attention notices) and the UI, so no surface can drift.

use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::ComposerContextRecord;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadItem, Turn};
use orq_api_agent_chat_5::api_pkg::agent_chat::thread_tools::THREAD_MESSAGE_CONTEXT_KIND;
use serde::{Deserialize, Serialize};
use serde_json::Value;

// --- The live preview (SessionSummary.delegatePreview) ---

/// How many characters (UTF-16 units) of a child's progress or result its parent's surfaces show.
pub const DELEGATE_PREVIEW_CHARS: usize = 280;

rt::string_enum! {
    /// [`DelegatePreview::kind`].
    pub enum DelegatePreviewKind {
        /// Its latest settled turn's answer.
        Result = "result",
        /// What its running turn last said or did.
        Progress = "progress",
    }
}

/// A delegated child's latest word, for its parent's strip and roster: `Result`, its latest settled turn's answer;
/// `Progress`, its running turn's latest assistant text, else its latest tool row's summary. Cut to
/// [`DELEGATE_PREVIEW_CHARS`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegatePreview {
    pub kind: DelegatePreviewKind,
    pub text: String,
    /// When that word was written (the turn's completion for a result).
    pub at: String,
}

/// `text` on one line, cut to `max` UTF-16 units (whole code points) with an ellipsis; "" for blank text. TS's default `max` is
/// [`DELEGATE_PREVIEW_CHARS`].
pub fn compact_preview_text(_text: &str, _max: usize) -> String {
    todo!()
}

/// The preview of a thread from its fold: the latest turn's answer once it settled (its error for a failed turn with none),
/// else the running turn's latest assistant text or tool row. `None` when there is nothing to show yet. Main conversation
/// only: a subagent's words never stand for the child's own.
pub fn delegate_preview_of(_items: &[ThreadItem], _turns: &[Turn]) -> Option<DelegatePreview> {
    todo!()
}

/// What a delegated child's summary carries for its parent's surfaces (`AgentChatSessionSummaryFields::delegate_view`): the
/// model it runs and its latest word. The host fills it for a thread whose lineage is a `delegate` only.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegateView {
    /// The model slug the child's head runs, `None` when it has none yet.
    pub model: Option<String>,
    pub preview: Option<DelegatePreview>,
}

/// A view read off the wire field-wise; `None` for anything that is not one.
pub fn parse_delegate_view(_value: &Value) -> Option<DelegateView> {
    todo!()
}

/// A preview read off the wire field-wise; `None` for anything that is not one.
pub fn parse_delegate_preview(_value: &Value) -> Option<DelegatePreview> {
    todo!()
}

// --- The stop cascade (InterruptCommandBody.cause) ---

rt::string_enum! {
    /// How the parent stopped: its turn interrupted, its agent stopped, its tab closed.
    pub enum DelegateStopAction {
        Interrupted = "interrupted",
        Stopped = "stopped",
        Closed = "closed",
    }
}

/// Why Orquester interrupted a delegated child: the chat that delegated it stopped (`InterruptCommandBody::cause`,
/// socket-trusted; the remote transport strips it). The host writes it into the child's timeline as a
/// [`STOP_CASCADED_ACTIVITY_KIND`] row.
///
/// Its JSON starts with `kind: "parent-stopped"`, which reading ignores: read one with [`parse_interrupt_cause`], never serde.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "parent-stopped", rename_all = "camelCase")]
pub struct InterruptCause {
    /// The chat that delegated this one (its lineage parent).
    pub parent_session_id: String,
    /// Its title when it stopped, for the row once it is gone; a client shows the live one.
    pub parent_title: String,
    pub action: DelegateStopAction,
}

/// A cause read field-wise; `None` for anything that is not one (dropped, never refused).
pub fn parse_interrupt_cause(_value: &Value) -> Option<InterruptCause> {
    todo!()
}

/// The activity kind the host appends beside an interrupt that carries an [`InterruptCause`]: the child's timeline says it was
/// stopped because its parent was. `payload` is the cause.
pub const STOP_CASCADED_ACTIVITY_KIND: &str = "session.stop-cascaded";

/// The marker row's sentence, naming the parent by `title` (the live one, else the cause's).
pub fn stop_cascaded_summary(_action: DelegateStopAction, _title: &str) -> String {
    todo!()
}

// --- A child blocked on its user (the parent's attention notice) ---

rt::string_enum! {
    /// What a blocked child waits for: an answer to a question, an approval, a secret.
    pub enum DelegateAttentionKind {
        Question = "question",
        Approval = "approval",
        Secret = "secret",
    }
}

/// The chip an attention notice's `/turn` carries: Orquester's, about the blocked child `from_thread_id`. A thread-authored
/// message, so the GUI shows its header as a caption.
pub fn delegate_attention_context(from_thread_id: &str) -> ComposerContextRecord {
    ComposerContextRecord {
        kind: THREAD_MESSAGE_CONTEXT_KIND.to_owned(),
        label: "Delegated task needs input".to_owned(),
        r#ref: Some(from_thread_id.to_owned()),
    }
}

/// How much of the question a notice quotes (UTF-16 units).
pub const DELEGATE_ATTENTION_QUOTE_CHARS: usize = 300;

/// What [`delegate_attention_notice_text`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegateAttentionNoticeInput<'a> {
    pub title: &'a str,
    pub session_id: &'a str,
    pub request_id: &'a str,
    pub kind: DelegateAttentionKind,
    /// The question, the approval's subject, or the secret's name.
    pub quote: &'a str,
}

/// The text of the notice turn a parent gets when a child it delegated to is blocked on its user: names the child, quotes the
/// request briefly, and says what the parent can do: answer a question with `respond_to_request`, or ask its user (only a
/// person decides an approval or gives a secret).
pub fn delegate_attention_notice_text(_input: DelegateAttentionNoticeInput<'_>) -> String {
    todo!()
}
