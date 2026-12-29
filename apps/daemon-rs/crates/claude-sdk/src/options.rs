//! `Options` of `query()`.
use crate::hooks::{HookCallbackMatcher, HookEvent, OnUserDialog};
use crate::mcp_servers::McpServerConfig;
use crate::permissions::{CanUseTool, PermissionMode};
use crate::process::SpawnClaudeCodeProcess;
use crate::string_union::string_union;
use indexmap::IndexMap;
use rt::abort::AbortController;
use rt::env::Env;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use std::rc::Rc;

string_union! {
    /// `EffortLevel`.
    EffortLevel { Low = "low", Medium = "medium", High = "high", XHigh = "xhigh", Max = "max" }
}
string_union! {
    /// `SettingSource`: a settings file the CLI is to read.
    SettingSource { User = "user", Project = "project", Local = "local" }
}
string_union! {
    /// `ThinkingConfig.display`.
    ThinkingDisplay { Summarized = "summarized", Omitted = "omitted" }
}
/// `ThinkingConfig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ThinkingConfig {
    Adaptive {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<ThinkingDisplay>,
    },
    #[serde(rename_all = "camelCase")]
    Enabled {
        /// As `Adaptive` without one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        budget_tokens: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display: Option<ThinkingDisplay>,
    },
    Disabled,
}

/// A prompt in one piece or several.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PromptText {
    Text(String),
    Blocks(Vec<String>),
}
impl PromptText {
    pub(crate) fn blocks(&self) -> Vec<String> {
        match self {
            Self::Text(text) => vec![text.clone()],
            Self::Blocks(blocks) => blocks.clone(),
        }
    }
}

/// `Options.systemPrompt`. Without one, or with an empty text, the system prompt is empty.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum SystemPrompt {
    /// `{ type: "preset", preset: "claude_code", … }`: Claude Code's own.
    #[serde(rename_all = "camelCase")]
    Preset {
        #[serde(default = "claude_code")]
        preset: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        append: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exclude_dynamic_sections: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<bool>,
    },
    /// `{ type: "custom", prompt, snapshot? }`.
    Custom {
        prompt: PromptText,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<bool>,
    },
    /// `string | string[]`.
    #[serde(untagged)]
    Plain(PromptText),
}
impl SystemPrompt {
    /// `{ type: "preset", preset: "claude_code", append }`.
    pub fn claude_code(append: Option<String>) -> Self {
        Self::Preset { preset: claude_code(), append, exclude_dynamic_sections: None, snapshot: None }
    }
}
fn claude_code() -> String {
    "claude_code".into()
}

/// `Options.tools`: the built-in tools there are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Tools {
    /// Only these; none with an empty list.
    List(Vec<String>),
    /// `{ type: "preset", preset: "claude_code" }`: all of them.
    Preset {
        #[serde(rename = "type")]
        type_: String,
        preset: String,
    },
}

/// `Options.skills`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Skills {
    List(Vec<String>),
    /// `"all"`.
    All(AllSkills),
}
string_union! {
    /// The text `"all"`.
    AllSkills { All = "all" }
}

/// `SdkPluginConfig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SdkPluginConfig {
    /// Always `local`.
    #[serde(rename = "type")]
    pub type_: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_mcp_discovery: Option<bool>,
}
impl SdkPluginConfig {
    /// `{ type: "local", path }`.
    pub fn local(path: impl Into<String>) -> Self {
        Self { type_: "local".into(), path: path.into(), skip_mcp_discovery: None }
    }
}

/// `ToolConfig`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ask_user_question: Option<AskUserQuestionConfig>,
}
/// `ToolConfig.askUserQuestion`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AskUserQuestionConfig {
    /// `markdown` or `html`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_format: Option<String>,
}

/// `Options.stderr`: told what the CLI writes to stderr. Only the built-in spawn calls it.
pub type OnStderr = Rc<dyn Fn(&str)>;

/// `Options`, in the order of `sdk.d.ts`; a field left `None` (and `false`, for the plain flags) is one left out.
/// `Debug` and `Serialize` show it as the TypeScript object, callbacks left out.
///
/// It has only the options the daemon sets.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// Ends the query: stdin closes at once, the process gets SIGTERM 2 s later and SIGKILL 5 s after that.
    #[serde(skip)]
    pub abort_controller: Option<AbortController>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_directories: Option<Vec<String>>,
    /// Tools and rules that run without asking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(skip)]
    pub can_use_tool: Option<CanUseTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disallowed_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Tools>,
    /// The CLI's whole environment; this process's own when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Env>,
    /// Further CLI flags, without their dashes; `None` for a flag without a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<IndexMap<String, Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<ToolConfig>,
    #[serde(skip)]
    pub hooks: Option<IndexMap<HookEvent, Vec<HookCallbackMatcher>>>,
    #[serde(skip)]
    pub on_user_dialog: Option<OnUserDialog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_dialog_kinds: Option<Vec<String>>,
    /// `Some(false)` leaves no transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist_session: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_partial_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<IndexMap<String, McpServerConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The CLI: a program, or a script (`.js`, `.mjs`, `.ts`, `.tsx`, `.jsx`) for `executable`. The npm package's own when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_to_claude_code_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_dangerously_skip_permissions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<SdkPluginConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_progress_summaries: Option<bool>,
    /// The session to go on with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    /// The new session's id, a UUID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// With `resume`: only up to this message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_session_at: Option<String>,
    /// Settings over the files': an object, or a string with a path or JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    /// The settings files to read; all when `None`, none with an empty list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting_sources: Option<Vec<SettingSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Skills>,
    #[serde(skip)]
    pub stderr: Option<OnStderr>,
    /// Only `mcp_servers`: none of the settings' or the project's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict_mcp_config: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<SystemPrompt>,
    /// Starts the CLI instead of the built-in spawn.
    #[serde(skip)]
    pub spawn_claude_code_process: Option<SpawnClaudeCodeProcess>,
}
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Options {}", json::stringify(self))
    }
}
