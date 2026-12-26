//! Port of packages/api/src/workflows/fields.ts
//!
//! Automated workflows: which fields of a block are `{{ … }}` templates. One list, read by the validator (syntax, references,
//! secrets) and by renames (rewriting `nodes.<Name>`), so the two can never disagree about where a reference may hide.
//!
//! A shell script is deliberately NOT a template field: values reach it only through `env` (§4). A code block's source is
//! JavaScript, not a template: it reads `nodes` as an argument.
use super::types::WorkflowNode;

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

/// Every template-bearing string field of a block that is set, with its dotted path.
pub fn node_template_fields(node: &WorkflowNode) -> Vec<TemplateField> {
    todo!()
}

/// A copy of the block with every template field passed through `rewrite(value, field)`.
pub fn map_node_template_fields(node: &WorkflowNode, rewrite: impl FnMut(&str, &TemplateField) -> String) -> WorkflowNode {
    todo!()
}
