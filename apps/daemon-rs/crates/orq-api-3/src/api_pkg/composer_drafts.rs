//! Port of packages/api/src/composer-drafts.ts
//!
//! Composer drafts: what a user has written in a chat's composer and not sent, kept by the daemon so every device shows the
//! same one.
//!
//! Each draft has a revision, which only grows. A device writes with the revision it last saw (`base`); when another device
//! wrote in between the daemon refuses with 409 and the draft as it is, and the device merges and writes again, so no device
//! overwrites words it never showed. A cleared draft (sent, or emptied) stays as an empty record: its revision is how the
//! other devices learn it.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const COMPOSER_DRAFTS_CHANNEL: &str = "composer-drafts";
/// Payload: the [`ComposerDraftRecord`] as it is now, the writer's own changes included.
pub const COMPOSER_DRAFT_CHANGED: &str = "composerDraft.changed";
/// The 409's code; the body carries the draft as `current`.
pub const COMPOSER_DRAFT_CONFLICT: &str = "COMPOSER_DRAFT_CONFLICT";

/// A longer draft (UTF-16 units) stays on the device that wrote it.
pub const COMPOSER_DRAFT_TEXT_MAX: usize = 400_000;
pub const COMPOSER_DRAFT_ITEMS_MAX: usize = 200;

/// TS `composerDraftRoutes`.
pub mod composer_draft_routes {
    pub const LIST: &str = "/api/composer-drafts";
    pub fn draft(session_id: &str) -> String {
        format!("/api/composer-drafts/{}", rt::uri::encode_uri_component(session_id))
    }
}

/// A passage quoted from the agent's replies (TS writes the type inline).
pub use orq_config_3::config_pkg::ComposerDraftQuote;

/// A chat's draft: the stored record, which the daemon answers as it is. Revision 0: the daemon holds no draft of this chat.
/// `client_id` is the page that wrote it, so a client knows its own echo.
pub use orq_config_3::config_pkg::StoredComposerDraft as ComposerDraftRecord;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComposerDraftContent {
    pub text: String,
    /// Files whose bytes are already on the daemon: each an `AttachmentRef`, as written.
    pub attachments: Vec<Value>,
    pub quotes: Vec<ComposerDraftQuote>,
}

/// `PUT /api/composer-drafts/:sessionId`. Answers the [`ComposerDraftRecord`], or 409 [`ComposerDraftConflict`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PutComposerDraftRequest {
    #[serde(flatten)]
    pub content: ComposerDraftContent,
    /// The revision this draft was written over; 0 when the client knows none.
    #[serde(with = "rt::serde_ext::int")]
    pub base: i64,
    pub client_id: String,
}
rt::extends!(PutComposerDraftRequest.content: ComposerDraftContent);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ComposerDraftConflict {
    /// [`COMPOSER_DRAFT_CONFLICT`].
    pub code: String,
    pub message: String,
    pub current: ComposerDraftRecord,
}

/// `GET /api/composer-drafts`: every draft the daemon holds, the cleared ones included.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ComposerDraftsResponse {
    pub drafts: Vec<ComposerDraftRecord>,
}
