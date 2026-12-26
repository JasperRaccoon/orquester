//! Port of packages/api/src/agent-chat/delegation.ts
//!
//! Delegated tasks as their parent sees them (`create_session` with `delegate: true`, lineage relation `delegate`): what a
//! child is doing, in one line; why a child stopped when its parent did; and the notice a parent gets when a child is blocked
//! on its user.
//!
//! One spelling shared by the agent host (the summary's preview, the stop marker it writes), the daemon (the stop cascade, the
//! attention notices) and the UI, so no surface can drift.

use orq_api_agent_chat_3::api_pkg::agent_chat::adapter_types::ComposerContextRecord;
use orq_api_agent_chat_4::api_pkg::agent_chat::thread::{ThreadActivityTone, ThreadItem, ThreadMessageRole, Turn};
use orq_api_agent_chat_5::api_pkg::agent_chat::thread_tools::THREAD_MESSAGE_CONTEXT_KIND;
use orq_api_agent_chat_10::api_pkg::agent_chat::thread_head::assistant_text_for_turn;
use rt::{json, str16};
use rt::serde_ext::lenient;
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

/// `text.replace(/\s+/g, " ").trim()`.
fn one_line(text: &str) -> String {
    str16::trim(&rt::re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// `text` on one line, cut to `max` UTF-16 units (whole code points) with an ellipsis; "" for blank text. TS's default `max` is
/// [`DELEGATE_PREVIEW_CHARS`].
pub fn compact_preview_text(text: &str, max: usize) -> String {
    let compact = one_line(text);
    if str16::len(&compact) <= max {
        return compact;
    }
    let (mut end, mut length) = (0, 0);
    for char in compact.chars() {
        if length + char.len_utf16() > max.saturating_sub(1) {
            break;
        }
        length += char.len_utf16();
        end += char.len_utf8();
    }
    format!("{}…", str16::trim_end(&compact[..end]))
}

/// How far back a running turn's progress is looked for: the summary is read every poll, so the walk is bounded.
const PROGRESS_SCAN_ITEMS: usize = 400;

/// The preview of a thread from its fold: the latest turn's answer once it settled (its error for a failed turn with none),
/// else the running turn's latest assistant text or tool row. `None` when there is nothing to show yet. Main conversation
/// only: a subagent's words never stand for the child's own.
pub fn delegate_preview_of(items: &[ThreadItem], turns: &[Turn]) -> Option<DelegatePreview> {
    let latest = turns.last()?;
    let preview = |kind, text: &str, at: &str| {
        let text = compact_preview_text(text, DELEGATE_PREVIEW_CHARS);
        (!text.is_empty()).then(|| DelegatePreview { kind, text, at: at.to_owned() })
    };
    if latest.state.is_settled() {
        let at = latest.completed_at.as_ref().or(latest.started_at.as_ref()).unwrap_or(&latest.requested_at);
        let result = |text: &str| preview(DelegatePreviewKind::Result, text, at);
        return json::non_empty(latest.turn_id.as_deref())
            .and_then(|turn_id| result(&assistant_text_for_turn(items, turn_id, None)))
            .or_else(|| result(latest.error_message.as_deref()?));
    }
    for item in items.iter().rev().take(PROGRESS_SCAN_ITEMS) {
        if item.agent_id().is_some() {
            continue;
        }
        // The user message that opened the running turn: nothing of this turn came after it yet.
        if item.as_message().is_some_and(|message| message.role == ThreadMessageRole::User) {
            return None;
        }
        if let (Some(running), Some(own)) = (latest.turn_id.as_deref(), item.turn_id())
            && running != own
        {
            return None;
        }
        let text = match item {
            ThreadItem::Message(message) if message.role == ThreadMessageRole::Assistant => &message.text,
            ThreadItem::Activity(activity) if activity.activity_kind.starts_with("tool.") && activity.tone != ThreadActivityTone::Error => {
                &activity.summary
            }
            _ => continue,
        };
        if let Some(progress) = preview(DelegatePreviewKind::Progress, text, item.updated_at()) {
            return Some(progress);
        }
    }
    None
}

/// What a delegated child's summary carries for its parent's surfaces (`AgentChatSessionSummaryFields::delegate_view`): the
/// model it runs and its latest word. The host fills it for a thread whose lineage is a `delegate` only.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegateView {
    /// The model slug the child's head runs, `None` when it has none yet.
    #[serde(default, deserialize_with = "lenient")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    pub preview: Option<DelegatePreview>,
}

/// A view read off the wire field-wise; `None` for anything that is not one.
pub fn parse_delegate_view(value: &Value) -> Option<DelegateView> {
    let record = value.as_object()?;
    let model = record.get("model").and_then(Value::as_str).map(str16::trim).filter(|model| !model.is_empty());
    Some(DelegateView {
        model: model.map(|model| str16::slice(model, 0, 200).into_owned()),
        preview: record.get("preview").and_then(parse_delegate_preview),
    })
}

/// A preview read off the wire field-wise; `None` for anything that is not one.
pub fn parse_delegate_preview(value: &Value) -> Option<DelegatePreview> {
    let record = value.as_object()?;
    let text_of = |key: &str| record.get(key).and_then(Value::as_str);
    let kind = DelegatePreviewKind::from_name(text_of("kind")?)?;
    let (text, at) = (compact_preview_text(text_of("text")?, DELEGATE_PREVIEW_CHARS), text_of("at")?.to_owned());
    (!text.is_empty()).then_some(DelegatePreview { kind, text, at })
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

const MAX_CAUSE_ID_CHARS: usize = 200;
const MAX_CAUSE_TITLE_CHARS: i64 = 300;

/// A cause read field-wise; `None` for anything that is not one (dropped, never refused).
pub fn parse_interrupt_cause(value: &Value) -> Option<InterruptCause> {
    let record = value.as_object()?;
    let text_of = |key: &str| record.get(key).and_then(Value::as_str);
    if text_of("kind") != Some("parent-stopped") {
        return None;
    }
    let parent_session_id = json::non_empty(text_of("parentSessionId")).filter(|id| str16::len(id) <= MAX_CAUSE_ID_CHARS)?;
    let action = DelegateStopAction::from_name(text_of("action")?)?;
    let title = one_line(text_of("parentTitle").unwrap_or_default());
    Some(InterruptCause {
        parent_session_id: parent_session_id.to_owned(),
        parent_title: str16::slice(&title, 0, MAX_CAUSE_TITLE_CHARS).into_owned(),
        action,
    })
}

/// The activity kind the host appends beside an interrupt that carries an [`InterruptCause`]: the child's timeline says it was
/// stopped because its parent was. `payload` is the cause.
pub const STOP_CASCADED_ACTIVITY_KIND: &str = "session.stop-cascaded";

/// The marker row's sentence, naming the parent by `title` (the live one, else the cause's).
pub fn stop_cascaded_summary(action: DelegateStopAction, title: &str) -> String {
    let name = one_line(title);
    let quoted = if name.is_empty() { "the chat that delegated this task".to_owned() } else { format!("“{name}”") };
    match action {
        DelegateStopAction::Interrupted => format!("Stopped because {quoted} was interrupted"),
        DelegateStopAction::Stopped => format!("Stopped because {quoted} was stopped"),
        DelegateStopAction::Closed => format!("Stopped because {quoted} was closed"),
    }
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
        origin: rt::Origin::new(),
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
pub fn delegate_attention_notice_text(input: DelegateAttentionNoticeInput<'_>) -> String {
    let DelegateAttentionNoticeInput { session_id, request_id, .. } = input;
    let line = one_line(input.title);
    let title = str16::slice(&line, 0, 200);
    let title = if title.is_empty() { "Untitled" } else { &*title };
    let quote = compact_preview_text(input.quote, DELEGATE_ATTENTION_QUOTE_CHARS);
    let quoted = |some: String, none: &str| if quote.is_empty() { none.to_owned() } else { some };
    let after = "It stays blocked until then; its final reply still comes back to you automatically.";
    match input.kind {
        DelegateAttentionKind::Question => format!(
            "Your delegated task \"{title}\" is blocked: it asked its user{}.\n\
             If you can answer from what you know, call respond_to_request {{sessionId: \"{session_id}\", requestId: \"{request_id}\", answers: {{…}}}}; otherwise ask your user.\n\
             {after}",
            quoted(format!(" \"{quote}\""), " a question"),
        ),
        DelegateAttentionKind::Approval => format!(
            "Your delegated task \"{title}\" is blocked waiting for its user to approve{}.\n\
             Only a person can decide an approval: ask your user to open \"{title}\" and decide it.\n\
             {after}",
            quoted(format!(": {quote}"), " a tool call"),
        ),
        DelegateAttentionKind::Secret => format!(
            "Your delegated task \"{title}\" is blocked waiting for its user to provide a secret{}.\n\
             Only your user can provide it: ask them to open \"{title}\" and enter it there.\n\
             {after}",
            quoted(format!(" ({quote})"), ""),
        ),
    }
}

#[cfg(test)]
#[path = "delegation_test.rs"]
mod delegation_test;
