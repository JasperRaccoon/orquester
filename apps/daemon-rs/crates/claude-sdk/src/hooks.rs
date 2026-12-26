//! Hooks, user dialogs and MCP elicitation: the other questions a query answers.
use crate::string_union::string_union;
use rt::abort::AbortSignal;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::rc::Rc;

string_union! {
    /// `HookEvent`; `HookEvent::ALL` is `HOOK_EVENTS`.
    HookEvent {
        PreToolUse = "PreToolUse",
        PostToolUse = "PostToolUse",
        PostToolUseFailure = "PostToolUseFailure",
        PostToolBatch = "PostToolBatch",
        Notification = "Notification",
        UserPromptSubmit = "UserPromptSubmit",
        UserPromptExpansion = "UserPromptExpansion",
        SessionStart = "SessionStart",
        SessionEnd = "SessionEnd",
        Stop = "Stop",
        StopFailure = "StopFailure",
        SubagentStart = "SubagentStart",
        SubagentStop = "SubagentStop",
        PreCompact = "PreCompact",
        PostCompact = "PostCompact",
        PreModelSwitch = "PreModelSwitch",
        PostModelSwitch = "PostModelSwitch",
        PermissionRequest = "PermissionRequest",
        PermissionDenied = "PermissionDenied",
        Setup = "Setup",
        TeammateIdle = "TeammateIdle",
        TaskCreated = "TaskCreated",
        TaskCompleted = "TaskCompleted",
        Elicitation = "Elicitation",
        ElicitationResult = "ElicitationResult",
        ConfigChange = "ConfigChange",
        WorktreeCreate = "WorktreeCreate",
        WorktreeRemove = "WorktreeRemove",
        InstructionsLoaded = "InstructionsLoaded",
        CwdChanged = "CwdChanged",
        FileChanged = "FileChanged",
        DirectoryAdded = "DirectoryAdded",
        MessageDisplay = "MessageDisplay",
    }
}

/// The third argument of a [`HookCallback`].
#[derive(Clone)]
pub struct HookCallbackOptions {
    /// Aborted when the CLI gives up on the hook and when the query ends.
    pub signal: AbortSignal,
}

/// `HookCallback`: `(input, toolUseID, { signal })`, giving the hook's output (`{}` to let things be).
pub type HookCallback = Rc<dyn Fn(Value, Option<String>, HookCallbackOptions) -> LocalBoxFuture<'static, Result<Value>>>;

/// A [`HookCallback`] out of an async closure.
pub fn hook_callback<F>(f: impl Fn(Value, Option<String>, HookCallbackOptions) -> F + 'static) -> HookCallback
where
    F: Future<Output = Result<Value>> + 'static,
{
    Rc::new(move |input, tool_use_id, options| Box::pin(f(input, tool_use_id, options)))
}

/// `HookCallbackMatcher`.
#[derive(Clone, Default)]
pub struct HookCallbackMatcher {
    /// The tool names it is for, as in the settings files; all, when `None`.
    pub matcher: Option<String>,
    pub hooks: Vec<HookCallback>,
    /// Seconds.
    pub timeout: Option<i64>,
}

/// The second argument of [`OnUserDialog`] and [`OnElicitation`].
#[derive(Clone)]
pub struct DialogOptions {
    /// Aborted when the CLI takes the question back and when the query ends.
    pub signal: AbortSignal,
    pub request_id: String,
}

/// `UserDialogRequest`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"), default)]
pub struct UserDialogRequest {
    /// An open set: answer `Cancelled` to what is not known.
    pub dialog_kind: String,
    pub payload: Value,
    #[serde(rename(serialize = "toolUseID"), skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// `UserDialogResult`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
pub enum UserDialogResult {
    Completed { result: Value },
    Cancelled,
}

/// `OnUserDialog`. `None` answers nothing; an `Err` tells the CLI its message.
pub type OnUserDialog = Rc<dyn Fn(UserDialogRequest, DialogOptions) -> LocalBoxFuture<'static, Result<Option<UserDialogResult>>>>;

/// An [`OnUserDialog`] out of an async closure.
pub fn on_user_dialog<F>(f: impl Fn(UserDialogRequest, DialogOptions) -> F + 'static) -> OnUserDialog
where
    F: Future<Output = Result<Option<UserDialogResult>>> + 'static,
{
    Rc::new(move |request, options| Box::pin(f(request, options)))
}

/// `ElicitationRequest`: an MCP server asks the user something.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"), default)]
pub struct ElicitationRequest {
    #[serde(rename(deserialize = "mcp_server_name"))]
    pub server_name: String,
    pub message: String,
    /// `form` or `url`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elicitation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requested_schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// `OnElicitation`, giving an MCP `ElicitResult` (`{ action, content? }`). Without one, every elicitation is declined.
pub type OnElicitation = Rc<dyn Fn(ElicitationRequest, DialogOptions) -> LocalBoxFuture<'static, Result<Value>>>;

/// An [`OnElicitation`] out of an async closure.
pub fn on_elicitation<F>(f: impl Fn(ElicitationRequest, DialogOptions) -> F + 'static) -> OnElicitation
where
    F: Future<Output = Result<Value>> + 'static,
{
    Rc::new(move |request, options| Box::pin(f(request, options)))
}
