//! Port of packages/api/src/agent-chat/plan.test.ts
use super::{build_plan_implementation_prompt, is_plan_implementation_message};

/// the implementation prompt is the prefix plus the trimmed plan
#[test]
fn the_implementation_prompt_is_the_prefix_plus_the_trimmed_plan() {
    assert_eq!(build_plan_implementation_prompt("  # Plan  "), "PLEASE IMPLEMENT THIS PLAN:\n# Plan");
}

/// isPlanImplementationMessage matches only the prefixed message
#[test]
fn is_plan_implementation_message_matches_only_the_prefixed_message() {
    assert!(is_plan_implementation_message("PLEASE IMPLEMENT THIS PLAN:\nx"));
    assert!(!is_plan_implementation_message("please implement this plan"));
}
