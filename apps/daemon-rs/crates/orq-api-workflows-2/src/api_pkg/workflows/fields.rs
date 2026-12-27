//! Port of packages/api/src/workflows/fields.ts
//!
//! Automated workflows: which fields of a block are `{{ … }}` templates. One list, read by the validator (syntax, references,
//! secrets) and by renames (rewriting `nodes.<Name>`), so the two can never disagree about where a reference may hide.
//!
//! A shell script is deliberately NOT a template field: values reach it only through `env` (§4). A code block's source is
//! JavaScript, not a template: it reads `nodes` as an argument.
use orq_config_3::config_pkg::{AgentSessionMode, HttpBody};

use super::types::{AgentPrompt, WorkflowGateDecider, WorkflowNode, WorkflowNodeConfig};

rt::string_enum! {
    /// What a template field's text becomes.
    pub enum TemplateFieldRole {
        /// An agent's prompt: secrets and untrusted trigger text land in the transcript.
        Prompt = "prompt",
        /// A new chat's title: shown on the tab, never sent to the agent as input, and rendered with every secret as its
        /// `«secret:NAME»` placeholder.
        Title = "title",
        /// A value rendered to text or to a raw value.
        Value = "value",
    }
}

/// One template of a block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateField {
    /// Dotted path inside the node, e.g. "config.headers.0.value".
    pub field: String,
    pub value: String,
    pub role: TemplateFieldRole,
}

/// Calls `$visit(path below config, role, text)` for every template field of `$node` that is set, in order: the one list, over a
/// `&WorkflowNode`, or over a `&mut` one with `mut` as the last argument.
macro_rules! each_template_field {
    ($node:expr, $visit:expr $(, $m:tt)?) => {{
        use TemplateFieldRole::{Prompt, Title, Value};
        let mut visit = $visit;
        match &$($m)? $node.config {
            WorkflowNodeConfig::Agent(config) => {
                match &$($m)? config.prompt {
                    AgentPrompt::Text { text, .. } => visit("prompt.text".into(), Prompt, text),
                    AgentPrompt::Saved { append: Some(append), .. } => visit("prompt.append".into(), Prompt, append),
                    AgentPrompt::Saved { append: None, .. } | AgentPrompt::Other(_) => {}
                }
                if let AgentSessionMode::New { title: Some(title), .. } = &$($m)? config.session {
                    visit("session.title".into(), Title, title);
                }
            }
            WorkflowNodeConfig::Shell(config) => {
                for (index, entry) in (&$($m)? config.env).into_iter().enumerate() {
                    visit(format!("env.{index}.value"), Value, &$($m)? entry.value);
                }
            }
            WorkflowNodeConfig::Http(config) => {
                visit("url".into(), Value, &$($m)? config.url);
                for (index, entry) in (&$($m)? config.headers).into_iter().enumerate() {
                    visit(format!("headers.{index}.value"), Value, &$($m)? entry.value);
                }
                for (index, entry) in (&$($m)? config.query).into_iter().enumerate() {
                    visit(format!("query.{index}.value"), Value, &$($m)? entry.value);
                }
                match &$($m)? config.body {
                    Some(HttpBody::Json { value, .. } | HttpBody::Text { value, .. }) => visit("body.value".into(), Value, value),
                    Some(HttpBody::Form { fields, .. }) => {
                        for (index, entry) in fields.into_iter().enumerate() {
                            visit(format!("body.fields.{index}.value"), Value, &$($m)? entry.value);
                        }
                    }
                    Some(HttpBody::Other(_)) | None => {}
                }
            }
            WorkflowNodeConfig::If(config) => {
                for (index, rule) in (&$($m)? config.rules).into_iter().enumerate() {
                    visit(format!("rules.{index}.left"), Value, &$($m)? rule.left);
                    if let Some(right) = &$($m)? rule.right {
                        visit(format!("rules.{index}.right"), Value, right);
                    }
                }
            }
            WorkflowNodeConfig::Switch(config) => {
                for (case_index, case) in (&$($m)? config.cases).into_iter().enumerate() {
                    for (index, rule) in (&$($m)? case.rules).into_iter().enumerate() {
                        visit(format!("cases.{case_index}.rules.{index}.left"), Value, &$($m)? rule.left);
                        if let Some(right) = &$($m)? rule.right {
                            visit(format!("cases.{case_index}.rules.{index}.right"), Value, right);
                        }
                    }
                }
            }
            WorkflowNodeConfig::Stop(config) => {
                if let Some(value) = &$($m)? config.value {
                    visit("value".into(), Value, value);
                }
                if let Some(message) = &$($m)? config.message {
                    visit("message".into(), Value, message);
                }
            }
            WorkflowNodeConfig::Workflow(config) => {
                if let Some(input) = &$($m)? config.input {
                    visit("input".into(), Value, input);
                }
            }
            WorkflowNodeConfig::Gate(config) => {
                visit("question".into(), Value, &$($m)? config.question);
                if let Some(details) = &$($m)? config.details {
                    visit("details".into(), Value, details);
                }
                if let WorkflowGateDecider::Agent { prompt, .. } = &$($m)? config.decider {
                    match prompt {
                        AgentPrompt::Text { text, .. } => visit("decider.prompt.text".into(), Prompt, text),
                        AgentPrompt::Saved { append: Some(append), .. } => visit("decider.prompt.append".into(), Prompt, append),
                        AgentPrompt::Saved { append: None, .. } | AgentPrompt::Other(_) => {}
                    }
                }
            }
            WorkflowNodeConfig::TriggerManual(_)
            | WorkflowNodeConfig::TriggerSchedule(_)
            | WorkflowNodeConfig::TriggerGit(_)
            | WorkflowNodeConfig::Code(_)
            | WorkflowNodeConfig::Merge(_)
            | WorkflowNodeConfig::Wait(_)
            | WorkflowNodeConfig::Note(_)
            | WorkflowNodeConfig::Other { .. } => {}
        }
    }};
}

/// Every template-bearing string field of a block that is set, with its dotted path.
pub fn node_template_fields(node: &WorkflowNode) -> Vec<TemplateField> {
    let mut out = Vec::new();
    each_template_field!(node, |path: String, role, value: &String| {
        out.push(TemplateField { field: format!("config.{path}"), value: value.clone(), role });
    });
    out
}

/// A copy of the block with every template field passed through `rewrite(value, field)`.
pub fn map_node_template_fields(node: &WorkflowNode, mut rewrite: impl FnMut(&str, &TemplateField) -> String) -> WorkflowNode {
    let mut copy = node.clone();
    each_template_field!(
        copy,
        |path: String, role, value: &mut String| {
            let field = TemplateField { field: format!("config.{path}"), value: value.clone(), role };
            *value = rewrite(&field.value, &field);
        },
        mut
    );
    copy
}
