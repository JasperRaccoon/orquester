//! Port of apps/daemon/src/agent-host/adapters/claude/questions.ts
//!
//! Claude adapter: `AskUserQuestion` (spec §4.2 Questions, §4.5 Claude).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` `handleAskUserQuestion`.
//!
//! `AskUserQuestion` is intercepted **before** any approval logic and becomes `user-input.requested`, in every runtime mode; plan mode
//! leans on it heavily. The question `id` **must equal the full question text**: the SDK ≥ 2.1.121 looks answers up by text, so the key
//! the UI keeps its draft under has to match the SDK's lookup key. The capture proves it (fixtures/claude README observation 12): the CLI
//! echoes `Your questions have been answered: "<question>"="<label>"`.
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::{UserInputPreviewFormat, UserInputQuestion, UserInputQuestionOption};
use rt::json::{Map, Value};
use serde::{Deserialize, Serialize};

/// The format the session asks Claude to write option previews in (`toolConfig.askUserQuestion.previewFormat`, SDK 0.3.278 `ToolConfig`),
/// and so the format every parsed preview is tagged with. Markdown, the CLI's own default: the card renders it with the chat's markdown
/// (code, tables, mermaid), where an HTML fragment could only be shown inert, in a frame with no scripts.
pub const CLAUDE_QUESTION_PREVIEW_FORMAT: UserInputPreviewFormat = UserInputPreviewFormat::Markdown;

/// What [`parse_ask_user_question_input`] reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AskUserQuestionParse {
    pub questions: Vec<UserInputQuestion>,
    /// Two questions with identical text are indistinguishable by the answer key, so one of them would silently receive the other's
    /// answer. The adapter refuses rather than guessing.
    pub duplicate_question_text: Option<String>,
}

fn text_of(entry: &Value, key: &str) -> Option<String> {
    entry.get(key)?.as_str().map(str::to_owned)
}

/// `typeof value === "object" && value !== null`: an array is one too, with none of the fields read here.
fn is_object(value: &Value) -> bool {
    value.is_object() || value.is_array()
}

fn options_of(value: Option<&Value>) -> Vec<UserInputQuestionOption> {
    let entries = value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let option = |entry: &Value| {
        // The optional `preview` (fixtures README observation 12): display-only, so a value of any other shape is dropped rather than the
        // option.
        let preview = text_of(entry, "preview").filter(|preview| !preview.is_empty());
        UserInputQuestionOption {
            label: text_of(entry, "label").unwrap_or_default(),
            description: text_of(entry, "description").unwrap_or_default(),
            // Claude's options carry `label` + `description` and no `value` (fixtures README observation 12); a newer CLI that adds one is
            // kept.
            value: text_of(entry, "value"),
            preview_format: preview.is_some().then_some(CLAUDE_QUESTION_PREVIEW_FORMAT),
            preview,
            origin: rt::Origin::new(),
        }
    };
    entries.iter().filter(|entry| is_object(entry)).map(option).collect()
}
/// The tool's input as the questions to ask, each with its exact text as its id.
pub fn parse_ask_user_question_input(input: &Map<String, Value>) -> AskUserQuestionParse {
    let raw = input.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let mut parsed = AskUserQuestionParse::default();
    let mut seen = IndexSet::new();
    for (index, entry) in raw.iter().enumerate() {
        let question = text_of(entry, "question").unwrap_or_default();
        // The id IS the question text. Never trimmed, never normalised: the SDK looks the answer up by the exact string it sent.
        let id = if question.is_empty() { format!("q-{index}") } else { question.clone() };
        if !seen.insert(id.clone()) {
            parsed.duplicate_question_text.get_or_insert_with(|| id.clone());
        }
        parsed.questions.push(UserInputQuestion {
            id,
            header: text_of(entry, "header").unwrap_or_else(|| format!("Question {}", index + 1)),
            question,
            options: options_of(entry.get("options")),
            // `multiSelect` is present on the wire, so §4.2's "defaults to false" is a fallback rather than the norm.
            multi_select: entry.get("multiSelect").and_then(Value::as_bool),
            allow_custom_answer: entry.get("allowCustomAnswer").and_then(Value::as_bool),
            origin: rt::Origin::ordered(&["id", "header", "question", "options", "multiSelect"]),
            ..Default::default()
        });
    }
    parsed
}

/// One entry of [`AskUserQuestionAnnotations`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AskUserQuestionAnnotation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// `AskUserQuestionInput.annotations`: per question text, what the user saw.
pub type AskUserQuestionAnnotations = IndexMap<String, AskUserQuestionAnnotation>;

fn preview_of(option: &Value, label: &str) -> Option<String> {
    if option.get("label")?.as_str()? != label {
        return None;
    }
    text_of(option, "preview").filter(|preview| !preview.is_empty())
}

/// The previews the user chose, as the SDK takes them back: `annotations`, keyed by question text, each `{ preview }`, the preview content
/// of the selected option (SDK 0.3.278 `AskUserQuestionInput.annotations`), so the model knows which mockup was picked, not only its label.
///
/// Only a single-select answer that IS one option's label carries one: the tool supports previews on single-select questions alone, and a
/// typed answer chose no option, so there is no preview to send back.
fn chosen_previews(tool_input: &Map<String, Value>, answers: &Map<String, Value>) -> AskUserQuestionAnnotations {
    let questions = tool_input.get("questions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let mut annotations = AskUserQuestionAnnotations::new();
    for entry in questions {
        let Some(question) = entry.get("question").and_then(Value::as_str) else {
            continue;
        };
        let Some(options) = entry.get("options").and_then(Value::as_array) else {
            continue;
        };
        if entry.get("multiSelect") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(answer) = answers.get(question).and_then(Value::as_str) else {
            continue;
        };
        if let Some(preview) = options.iter().find_map(|option| preview_of(option, answer)) {
            annotations.insert(question.to_owned(), AskUserQuestionAnnotation { preview: Some(preview), notes: None });
        }
    }
    annotations
}
/// What the SDK takes back as the tool's `updatedInput` (`PermissionResult::allow(rt::json::to_value(&reply))`).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskUserQuestionReply {
    /// The tool input's own `questions`, untouched; `None` when it had none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub questions: Option<Value>,
    pub answers: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<AskUserQuestionAnnotations>,
}

/// The reply the SDK expects: the original `questions` array plus an `answers` map keyed by question **text**, whose value is the option
/// **label**, and, when a chosen option had a preview, `annotations`.
pub fn build_ask_user_question_reply(tool_input: &Map<String, Value>, answers: &Map<String, Value>) -> AskUserQuestionReply {
    let annotations = chosen_previews(tool_input, answers);
    AskUserQuestionReply {
        questions: tool_input.get("questions").cloned(),
        answers: answers.clone(),
        annotations: (!annotations.is_empty()).then_some(annotations),
    }
}

/// Named after `skills.test.ts`, which holds these suites.
#[cfg(test)]
#[path = "skills_questions_test.rs"]
mod skills_questions_test;
