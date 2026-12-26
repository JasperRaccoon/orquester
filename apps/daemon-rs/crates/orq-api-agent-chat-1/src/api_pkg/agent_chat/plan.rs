//! Port of packages/api/src/agent-chat/plan.ts
//!
//! The proposed-plan follow-up contract shared by the UI (Implement button), the host
//! (`has_actionable_proposed_plan`) and the MCP (`implement_plan`): one spelling of the prefix, so no surface can drift.

pub const PLAN_IMPLEMENTATION_PROMPT_PREFIX: &str = "PLEASE IMPLEMENT THIS PLAN:\n";

/// The turn the client sends when the user clicks Implement.
pub fn build_plan_implementation_prompt(plan_markdown: &str) -> String {
    format!("{PLAN_IMPLEMENTATION_PROMPT_PREFIX}{}", rt::str16::trim(plan_markdown))
}

/// True for a user message that implements a plan (retires the latest proposed plan).
pub fn is_plan_implementation_message(text: &str) -> bool {
    text.starts_with(PLAN_IMPLEMENTATION_PROMPT_PREFIX)
}

#[cfg(test)]
#[path = "plan_test.rs"]
mod plan_test;
