//! `canUseTool` and what it speaks of.
use crate::string_union::string_union;
use rt::abort::AbortSignal;
use rt::json::{self, Map, Value};
use rt::{LocalBoxFuture, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::rc::Rc;

string_union! {
    /// `PermissionMode`.
    PermissionMode {
        Default = "default",
        AcceptEdits = "acceptEdits",
        BypassPermissions = "bypassPermissions",
        Plan = "plan",
        DontAsk = "dontAsk",
        Auto = "auto",
    }
}
string_union! {
    /// `PermissionDecisionClassification`.
    PermissionDecisionClassification { UserTemporary = "user_temporary", UserPermanent = "user_permanent", UserReject = "user_reject" }
}

/// `PermissionRuleValue`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PermissionRuleValue {
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

/// `PermissionUpdate`, every kind in one struct: a field its `type_` does not have is `None`. What the CLI suggests comes
/// back as it was, unknown fields and values included; `{ ...suggestion, destination: "session" }` is
/// `PermissionUpdate { destination: "session".into(), ..suggestion.clone() }`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "Map<String, Value>")]
pub struct PermissionUpdate {
    /// `addRules`, `replaceRules`, `removeRules`, `setMode`, `addDirectories` or `removeDirectories`.
    #[serde(rename = "type")]
    pub type_: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<PermissionRuleValue>>,
    /// `allow`, `deny` or `ask`, for the rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behavior: Option<String>,
    /// A [`PermissionMode`], for `setMode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub directories: Option<Vec<String>>,
    /// `userSettings`, `projectSettings`, `localSettings`, `session` or `cliArg`.
    pub destination: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
/// A field its Rust type cannot hold whole stays in `extra` as the CLI wrote it: one odd suggestion must not lose them all, as "always allow"
/// without any grants the whole tool.
impl From<Map<String, Value>> for PermissionUpdate {
    fn from(mut extra: Map<String, Value>) -> Self {
        fn known<T: DeserializeOwned + Serialize>(extra: &mut Map<String, Value>, key: &str) -> Option<T> {
            let raw = extra.get(key)?;
            let value = json::from_ref::<T>(raw).ok().filter(|value| json::to_value(value) == *raw)?;
            json::delete(extra, key);
            Some(value)
        }
        let type_ = known(&mut extra, "type").unwrap_or_default();
        let destination = known(&mut extra, "destination").unwrap_or_default();
        // These two are always written: an odd one left in `extra` would be written over them.
        json::delete(&mut extra, "type");
        json::delete(&mut extra, "destination");
        Self {
            type_,
            rules: known(&mut extra, "rules"),
            behavior: known(&mut extra, "behavior"),
            mode: known(&mut extra, "mode"),
            directories: known(&mut extra, "directories"),
            destination,
            extra,
        }
    }
}
impl PermissionUpdate {
    /// `{ type: "addRules", rules: [{ toolName }], behavior: "allow", destination }`.
    pub fn allow_tool(tool_name: impl Into<String>, destination: impl Into<String>) -> Self {
        Self {
            type_: "addRules".into(),
            rules: Some(vec![PermissionRuleValue { tool_name: tool_name.into(), rule_content: None }]),
            behavior: Some("allow".into()),
            destination: destination.into(),
            ..Self::default()
        }
    }
}

/// `PermissionResult`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "behavior", rename_all = "lowercase")]
pub enum PermissionResult {
    #[serde(rename_all = "camelCase")]
    Allow {
        /// The input to run the tool with; as asked, when `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_permissions: Option<Vec<PermissionUpdate>>,
        #[serde(rename = "toolUseID", default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_classification: Option<PermissionDecisionClassification>,
    },
    #[serde(rename_all = "camelCase")]
    Deny {
        /// Told to the model.
        message: String,
        /// Also ends the turn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrupt: Option<bool>,
        #[serde(rename = "toolUseID", default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_classification: Option<PermissionDecisionClassification>,
    },
}
impl PermissionResult {
    /// `{ behavior: "allow", updatedInput }`.
    pub fn allow(updated_input: Value) -> Self {
        Self::Allow { updated_input: Some(updated_input), updated_permissions: None, tool_use_id: None, decision_classification: None }
    }
    /// `{ behavior: "allow", updatedInput, updatedPermissions }`.
    pub fn allow_with(updated_input: Value, updated_permissions: Vec<PermissionUpdate>) -> Self {
        Self::Allow {
            updated_input: Some(updated_input),
            updated_permissions: Some(updated_permissions),
            tool_use_id: None,
            decision_classification: None,
        }
    }
    /// `{ behavior: "deny", message }`.
    pub fn deny(message: impl Into<String>) -> Self {
        Self::Deny { message: message.into(), interrupt: None, tool_use_id: None, decision_classification: None }
    }
}

/// `options.mcpServer`: whose tool it is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpServerRef {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// `options.matchedAskRule`: the `ask` rule that made it a question.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"), default)]
pub struct MatchedAskRule {
    pub source: String,
    pub tool_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

/// The third argument of [`CanUseTool`].
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CanUseToolOptions {
    /// Aborted when the CLI takes the question back and when the query ends.
    #[serde(skip)]
    pub signal: AbortSignal,
    /// The updates that would keep it from asking again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<PermissionUpdate>>,
    /// The path that triggered the question.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocked_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<McpServerRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_reason: Option<String>,
    /// The whole question, as the CLI would put it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// A short name of the action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_to_no: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suppress_always_allow_rule: Option<bool>,
    #[serde(rename = "toolUseID")]
    pub tool_use_id: String,
    /// The subagent that asks.
    #[serde(rename = "agentID", skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub request_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_ask_rule: Option<MatchedAskRule>,
}

/// `CanUseTool`: `(toolName, input, options)`. `None` answers nothing; an `Err` tells the CLI its message.
pub type CanUseTool = Rc<dyn Fn(String, Value, CanUseToolOptions) -> LocalBoxFuture<'static, Result<Option<PermissionResult>>>>;

/// A [`CanUseTool`] out of an async closure.
pub fn can_use_tool<F>(f: impl Fn(String, Value, CanUseToolOptions) -> F + 'static) -> CanUseTool
where
    F: Future<Output = Result<Option<PermissionResult>>> + 'static,
{
    Rc::new(move |name, input, options| Box::pin(f(name, input, options)))
}
