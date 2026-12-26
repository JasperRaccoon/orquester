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
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{UserInputPreviewFormat, UserInputQuestion};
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

/// The tool's input as the questions to ask, each with its exact text as its id.
pub fn parse_ask_user_question_input(input: &Map<String, Value>) -> AskUserQuestionParse {
    todo!()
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
    todo!()
}
