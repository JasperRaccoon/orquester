//! Port of packages/api/src/agent-chat/scheduled-prompts.ts
//!
//! Scheduled prompts: a composer message the daemon sends into its chat at a set time, so the user need not be there.
//!
//! The daemon owns them (`agent_chat/scheduled_prompts.rs`): each is persisted on the chat's tab record (`sessions.json`)
//! BEFORE anything is armed, so a restart, a deploy or a crash re-arms it, and one that came due while the daemon was down
//! goes out as soon as it is back. At its time it is posted through the chat's own `/turn` route under a command id derived
//! from the prompt, so a re-post after a crash is answered by the host's receipt and never sends twice. A chat that is busy
//! then gets it once it is idle; a send the chat refuses is kept, `failed`, with the reason, until the user retries or
//! cancels it.
//!
//! Every surface reads them off `SessionSummary.scheduledPrompts` (a light view without the full text or attachments); the
//! full prompt comes back only from a cancel, so "Edit" can put it into the composer.

use super::adapter_types::{InteractionMode, lenient_int, lenient_list};
use rt::serde_ext::{lenient, lenient_vec};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ops::{Deref, DerefMut};

/// At most this many scheduled prompts wait on one chat.
pub const MAX_SCHEDULED_PROMPTS_PER_CHAT: usize = 20;
/// A prompt is scheduled at most this far ahead.
pub const MAX_SCHEDULE_AHEAD_MS: i64 = 30 * 24 * 60 * 60_000;
/// How many characters (UTF-16 units) of the text the summary's [`ScheduledPromptView::preview`] carries.
pub const SCHEDULED_PROMPT_PREVIEW_CHARS: usize = 280;

rt::string_enum! {
    /// Where a scheduled prompt stands. A prompt that was sent is gone from the list: it is the chat's message now. A state
    /// that does not read is `scheduled`, as in the tab record's schema.
    #[derive(Default)]
    pub enum ScheduledPromptState {
        /// Armed, waiting for its time.
        #[default]
        Scheduled = "scheduled",
        /// Due, or sent by the user ahead of its time, while the chat was busy (a turn, an approval, a question) or its host unavailable; it
        /// goes out once the chat can take it.
        Waiting = "waiting",
        /// Being posted now.
        Sending = "sending",
        /// The chat refused it ([`ScheduledPromptView::error`]); kept until retried or cancelled.
        Failed = "failed",
    }
}

/// The turn a scheduled prompt posts: `TurnCommandBody` without its command id.
///
/// The nested parts are JSON values: the daemon checks only a few of their fields when the prompt is scheduled, then
/// stores, posts and answers them exactly as written, and it is the agent host that judges them.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptTurn {
    #[serde(default, deserialize_with = "lenient")]
    pub input: String,
    /// Each an [`AttachmentRef`](super::adapter_types::AttachmentRef), as written.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Value>>,
    /// Each a [`ComposerContextRecord`](super::adapter_types::ComposerContextRecord), as written.
    #[serde(default, deserialize_with = "lenient_list", skip_serializing_if = "Option::is_none")]
    pub context: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<InteractionMode>,
    /// A [`ModelSelection`](super::adapter_types::ModelSelection), as written.
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<Value>,
}

/// A whole scheduled prompt, as the daemon keeps it. `extends ScheduledPromptTurn`: derefs to it, and is one flat JSON
/// object with the turn's keys after `sendAt`, where the daemon writes them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct ScheduledPrompt {
    /// Minted by the client; a repeated create with the same id answers the one already there.
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    /// When it goes out (ISO).
    #[serde(default, deserialize_with = "lenient")]
    pub send_at: String,
    #[serde(flatten)]
    pub turn: ScheduledPromptTurn,
    #[serde(default, deserialize_with = "lenient")]
    pub state: ScheduledPromptState,
    /// Why the last attempt failed (`failed` only).
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Attempts that reached the chat and were refused; each retry posts under a new command id.
    #[serde(default, deserialize_with = "lenient_int")]
    pub attempts: i64,
    /// What the object it was read from has beside these fields.
    #[serde(skip)]
    pub origin: rt::Origin,
}
rt::as_read!(ScheduledPrompt);

impl Deref for ScheduledPrompt {
    type Target = ScheduledPromptTurn;
    fn deref(&self) -> &ScheduledPromptTurn {
        &self.turn
    }
}

impl DerefMut for ScheduledPrompt {
    fn deref_mut(&mut self) -> &mut ScheduledPromptTurn {
        &mut self.turn
    }
}

/// One scheduled prompt on `SessionSummary.scheduledPrompts`: everything but the full text and attachments.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptView {
    #[serde(default, deserialize_with = "lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub send_at: String,
    #[serde(default, deserialize_with = "lenient")]
    pub state: ScheduledPromptState,
    /// The start of the text, at most [`SCHEDULED_PROMPT_PREVIEW_CHARS`] characters.
    #[serde(default, deserialize_with = "lenient")]
    pub preview: String,
    #[serde(default, deserialize_with = "lenient_int")]
    pub attachment_count: i64,
    #[serde(default, deserialize_with = "lenient", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `POST …/scheduled-prompts`: schedule a prompt. `extends ScheduledPromptTurn`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptCreateRequest {
    pub id: String,
    pub send_at: String,
    #[serde(flatten)]
    pub turn: ScheduledPromptTurn,
}

impl Deref for ScheduledPromptCreateRequest {
    type Target = ScheduledPromptTurn;
    fn deref(&self) -> &ScheduledPromptTurn {
        &self.turn
    }
}

impl DerefMut for ScheduledPromptCreateRequest {
    fn deref_mut(&mut self) -> &mut ScheduledPromptTurn {
        &mut self.turn
    }
}

/// What every scheduled-prompt route answers: the chat's list after the action.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptsResponse {
    #[serde(default, deserialize_with = "lenient_vec")]
    pub scheduled_prompts: Vec<ScheduledPromptView>,
}

/// `DELETE …/scheduled-prompts/:promptId`: the list, and the prompt taken off it, whole.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledPromptCancelResponse {
    /// `extends ScheduledPromptsResponse`.
    pub scheduled_prompts: Vec<ScheduledPromptView>,
    pub cancelled: ScheduledPrompt,
}

/// The summary's light view of a prompt.
pub fn scheduled_prompt_view(prompt: &ScheduledPrompt) -> ScheduledPromptView {
    ScheduledPromptView {
        id: prompt.id.clone(),
        created_at: prompt.created_at.clone(),
        send_at: prompt.send_at.clone(),
        state: prompt.state,
        preview: rt::str16::slice(&prompt.input, 0, SCHEDULED_PROMPT_PREVIEW_CHARS as i64).into_owned(),
        attachment_count: prompt.attachments.as_ref().map_or(0, |attachments| attachments.len() as i64),
        error: prompt.error.clone(),
    }
}
