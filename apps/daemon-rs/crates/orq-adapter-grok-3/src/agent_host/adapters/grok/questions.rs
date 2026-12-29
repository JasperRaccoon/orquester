//! Port of apps/daemon/src/agent-host/adapters/grok/questions.ts
//!
//! Grok adapter: `_x.ai/ask_user_question` answers. Ported from T3 Code (MIT):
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
use rt::{json, str16};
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

/// One question's entry in [`XaiAnswerEnvelope::annotations`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct XaiAnswerAnnotation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// A string, or an array of strings, trimmed, blanks dropped.
fn answer_values(value: Option<&Value>) -> Vec<&str> {
    let raw = match value {
        Some(Value::Array(entries)) => entries.as_slice(),
        Some(value) => std::slice::from_ref(value),
        None => &[],
    };
    raw.iter().filter_map(|entry| json::non_empty(entry.as_str().map(str16::trim))).collect()
}

/// Build the reply. Answers are looked up by the question's `id` (which the adapter sets to the question text when the provider gives none)
/// and then by the question text itself, so a client that echoes either one works.
///
/// Unmatched free text becomes the single label `"Other"` plus a note carrying what the user actually typed: Grok's own TUI advertises an
/// "Other" escape hatch. `"Other"` appears only when **nothing** matched: a mix of one known label and one free-text answer reports the known
/// label plus notes.
pub fn answers_to_xai_response(params: &XaiAskUserQuestionParams, answers: &Map<String, Value>) -> XaiAnswerEnvelope {
    let mut out = IndexMap::new();
    let mut annotations = IndexMap::new();

    for question in &params.questions {
        let answer = |key: &str| answers.get(key).filter(|answer| !answer.is_null());
        let values = answer_values(question.id.as_deref().and_then(answer).or_else(|| answer(&question.question)));
        if values.is_empty() {
            continue;
        }
        // Trimmed like the answers: the card sends a padded label back as it is. The last of two options with one label wins.
        let resolved: Vec<_> =
            values.iter().map(|value| (*value, question.options.iter().rfind(|option| str16::trim(&option.label) == *value))).collect();

        let selected: Vec<String> = resolved.iter().filter_map(|(_, option)| Some(option.as_ref()?.label.clone())).collect();
        let notes: Vec<&str> = resolved.iter().filter(|(_, option)| option.is_none()).map(|(value, _)| *value).collect();
        let preview = if question.multi_select == Some(Some(true)) {
            None
        } else {
            resolved.iter().find_map(|(_, option)| json::non_empty(option.as_ref()?.preview.as_deref().map(str16::trim)))
        };

        out.insert(question.question.clone(), if selected.is_empty() { vec![OTHER_LABEL.to_owned()] } else { selected });
        if preview.is_some() || !notes.is_empty() {
            let annotation =
                XaiAnswerAnnotation { preview: preview.map(str::to_owned), notes: (!notes.is_empty()).then(|| notes.join("\n")) };
            annotations.insert(question.question.clone(), annotation);
        }
    }

    XaiAnswerEnvelope { outcome: XaiAnswerOutcome::Accepted, answers: out, annotations: (!annotations.is_empty()).then_some(annotations) }
}

#[cfg(test)]
#[path = "questions_test.rs"]
mod questions_test;
