//! Port of apps/daemon/src/agent-host/adapters/grok/questions.ts
//!
//! Grok adapter: `_x.ai/ask_user_question` answers (spec §4.5 Grok, §4.3). Ported from T3 Code (MIT):
//! `apps/server/src/provider/acp/XAiAcpExtension.ts:119-200`.
//!
//! The answer envelope is keyed **by question TEXT**, not by id, and on this CLI that is the only rule that *can* work, because the question
//! carries no `id` at all. The reply that was accepted verbatim:
//!
//! ```json
//! {"outcome":"accepted","answers":{"Should the new file be named alpha.txt or beta.txt?":["alpha.txt"]}}
//! ```
//!
//! Note the shape: a FLAT `{outcome, answers}`, like `exit_plan_mode` and unlike `session/request_permission`'s nested
//! `{outcome:{outcome}}`.
use indexmap::IndexMap;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::XaiAskUserQuestionParams;
pub use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::XaiAskUserQuestionResponseAcceptedAnnotations as XaiAnswerAnnotation;
use serde::Serialize;
use serde_json::{Map, Value};

/// A free-text answer that matches no advertised option becomes this label.
const OTHER_LABEL: &str = "Other";

rt::string_enum! {
    /// [`XaiAnswerEnvelope::outcome`].
    pub enum XaiAnswerOutcome { Accepted = "accepted" }
}

/// The reply to `_x.ai/ask_user_question`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct XaiAnswerEnvelope {
    pub outcome: XaiAnswerOutcome,
    /// By question text.
    pub answers: IndexMap<String, Vec<String>>,
    /// By question text; absent when no question has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<IndexMap<String, XaiAnswerAnnotation>>,
}

/// Build the reply. Answers are looked up by the question's `id` (which the adapter sets to the question text when the provider gives none)
/// and then by the question text itself, so a client that echoes either one works.
///
/// Unmatched free text becomes the single label `"Other"` plus a note carrying what the user actually typed: Grok's own TUI advertises an
/// "Other" escape hatch. `"Other"` appears only when **nothing** matched: a mix of one known label and one free-text answer reports the known
/// label plus notes.
pub fn answers_to_xai_response(params: &XaiAskUserQuestionParams, answers: &Map<String, Value>) -> XaiAnswerEnvelope {
    todo!()
}
