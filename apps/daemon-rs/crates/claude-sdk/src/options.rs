//! `Options` of `query()`.
use crate::hooks::{HookCallbackMatcher, HookEvent, OnElicitation, OnUserDialog};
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
string_union! {
    /// `Options.permissionPrompts`.
    PermissionPrompts { Host = "host", None = "none" }
}
string_union! {
    /// `Options.pluginDelivery`.
    PluginDelivery { Argv = "argv", Initialize = "initialize" }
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
impl From<&str> for SystemPrompt {
    fn from(text: &str) -> Self {
        Self::Plain(PromptText::Text(text.into()))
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
impl Tools {
    /// `{ type: "preset", preset: "claude_code" }`.
    pub fn claude_code() -> Self {
        Self::Preset { type_: "preset".into(), preset: claude_code() }
    }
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
impl Skills {
    /// `"all"`.
    pub const ALL: Self = Self::All(AllSkills::All);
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

/// `Options.taskBudget`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBudget {
    pub total: i64,
}

/// `Options.outputFormat`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutputFormat {
    /// Always `json_schema`.
    #[serde(rename = "type")]
    pub type_: String,
    pub schema: Value,
}
impl OutputFormat {
    /// `{ type: "json_schema", schema }`.
    pub fn json_schema(schema: Value) -> Self {
        Self { type_: "json_schema".into(), schema }
    }
}

/// `Options.stderr`: told what the CLI writes to stderr. Only the built-in spawn calls it.
pub type OnStderr = Rc<dyn Fn(&str)>;

/// `Options`, in the order of `sdk.d.ts`; a field left `None` (and `false`, for the plain flags) is one left out.
/// `Debug` and `Serialize` show it as the TypeScript object, callbacks left out.
///
/// Not here: `sessionStore`, `sessionStoreFlush` and `loadTimeoutMs` (a transcript kept elsewhere), which the daemon does not use.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Options {
    /// Ends the query: stdin closes at once, the process gets SIGTERM 2 s later and SIGKILL 5 s after that.
    #[serde(skip)]
    pub abort_controller: Option<AbortController>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_directories: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_config_root: Option<String>,
    /// The agent (of `agents` or the settings) that is the main thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `AgentDefinition` by name, as JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agents: Option<IndexMap<String, Value>>,
    /// Tools and rules that run without asking.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(skip)]
    pub can_use_tool: Option<CanUseTool>,
    /// Takes up the last conversation of `cwd`.
    #[serde(rename = "continue", skip_serializing_if = "Option::is_none")]
    pub continue_: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disallowed_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_aliases: Option<IndexMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Tools>,
    /// The CLI's whole environment; this process's own when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<Env>,
    /// What runs a `path_to_claude_code_executable` that is a script: `node`, `bun` or `deno`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub executable_args: Option<Vec<String>>,
    /// Further CLI flags, without their dashes; `None` for a flag without a value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_args: Option<IndexMap<String, Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enable_file_checkpointing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_config: Option<ToolConfig>,
    /// With `resume`: goes on in a new session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fork_session: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub betas: Option<Vec<String>>,
    #[serde(skip)]
    pub hooks: Option<IndexMap<HookEvent, Vec<HookCallbackMatcher>>>,
    #[serde(skip)]
    pub on_elicitation: Option<OnElicitation>,
    #[serde(skip)]
    pub on_user_dialog: Option<OnUserDialog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_dialog_kinds: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_task_stop_affordance: Option<bool>,
    /// `Some(false)` leaves no transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub persist_session: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_hook_events: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_partial_messages: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forward_subagent_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<EffortLevel>,
    /// Older than `thinking`, which wins.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_thinking_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_budget_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<TaskBudget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<IndexMap<String, McpServerConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_format: Option<OutputFormat>,
    /// The CLI: a program, or a script (`.js`, `.mjs`, `.ts`, `.tsx`, `.jsx`) for `executable`. The npm package's own when `None`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path_to_claude_code_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<PermissionMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_mode_instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_dangerously_skip_permissions: Option<bool>,
    /// An MCP tool that is asked instead of `can_use_tool`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_prompt_tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_prompts: Option<PermissionPrompts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<SdkPluginConfig>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plugin_delivery: Option<PluginDelivery>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_suggestions: Option<bool>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_drops_turn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<Value>,
    /// Settings over the files': an object, or a string with a path or JSON.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub managed_settings: Option<Value>,
    /// The settings files to read; all when `None`, none with an empty list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting_sources: Option<Vec<SettingSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skills: Option<Skills>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debug_file: Option<String>,
    #[serde(skip)]
    pub stderr: Option<OnStderr>,
    /// Only `mcp_servers`: none of the settings' or the project's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strict_mcp_config: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<SystemPrompt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Starts the CLI instead of the built-in spawn.
    #[serde(skip)]
    pub spawn_claude_code_process: Option<SpawnClaudeCodeProcess>,
}
impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Options {}", json::stringify(self))
    }
}
