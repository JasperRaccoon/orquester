//! Port of packages/api/src/workflows/rules.ts
//!
//! Automated workflows: IF / Switch rule evaluation (spec §4). A rule's `left` is a template rendered to its raw VALUE; its
//! `right` is a template rendered to text. Comparisons are deliberately forgiving about representation (`1` equals "1.0",
//! `true` equals "true") and never fail: one that cannot be made is `false` plus a warning on the block.
//!
//! `matches` is guarded, because the pattern is user text and the engine must not hang on it: patterns with nested
//! quantifiers or backreferences are refused, a pattern is at most 1 000 characters, and only the first 100 KB of the left
//! side is searched.
use std::rc::Rc;

use orq_config_3::config_pkg::{SwitchCase, SwitchConfig, WorkflowCombine, WorkflowRule};

use super::expressions::ExpressionContext;

/// A rule's (or a rule list's) answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleEvaluation {
    pub result: bool,
    pub warnings: Vec<String>,
}

/// What a `matches` rule searches: the compiled pattern's source and flags, and the (capped) text.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuleMatchJob {
    pub source: String,
    pub flags: String,
    pub text: String,
}

/// A matcher's answer; a warning (a timeout) reads as false.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleMatchAnswer {
    pub result: bool,
    pub warning: Option<String>,
}

/// Runs a `matches` search somewhere safe. An `Err` becomes a warning and `false`.
pub type RuleMatcher = Rc<dyn Fn(RuleMatchJob) -> rt::LocalBoxFuture<'static, rt::Result<RuleMatchAnswer>>>;

/// Evaluate one rule, handing `matches` to the isolated matcher. Never fails.
pub async fn evaluate_rule_async(rule: &WorkflowRule, ctx: &ExpressionContext, matcher: &RuleMatcher) -> RuleEvaluation {
    let _ = matcher;
    todo!("{rule:?} {ctx:?}")
}

/// One case of a `SwitchConfigLike`.
#[derive(Clone, Debug, PartialEq)]
pub struct SwitchCaseLike {
    pub label: Option<String>,
    pub combine: WorkflowCombine,
    pub rules: Vec<WorkflowRule>,
}

/// What `evaluate_switch_async` reads of a switch block's config (`&SwitchConfig` converts with `into()`).
#[derive(Clone, Debug, PartialEq)]
pub struct SwitchConfigLike {
    pub cases: Vec<SwitchCaseLike>,
    pub fallback: bool,
}

impl From<&SwitchCase> for SwitchCaseLike {
    fn from(case: &SwitchCase) -> Self {
        SwitchCaseLike { label: Some(case.label.clone()), combine: case.combine, rules: case.rules.clone() }
    }
}

impl From<&SwitchConfig> for SwitchConfigLike {
    fn from(config: &SwitchConfig) -> Self {
        SwitchConfigLike { cases: config.cases.iter().map(SwitchCaseLike::from).collect(), fallback: config.fallback }
    }
}

/// `all`: every rule holds (an empty list holds); `any`: at least one does. Every rule is evaluated.
pub async fn evaluate_rules_async(
    combine: WorkflowCombine,
    rules: &[WorkflowRule],
    ctx: &ExpressionContext,
    matcher: &RuleMatcher,
) -> RuleEvaluation {
    let _ = matcher;
    todo!("{combine} {rules:?} {ctx:?}")
}

/// What `evaluate_switch_async` answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SwitchEvaluation {
    /// `case:<n>`, `default`, or `None` when nothing matched and there is no fallback.
    pub handle: Option<String>,
    pub warnings: Vec<String>,
}

/// The first matching case wins; otherwise use `default` when enabled, or no output.
pub async fn evaluate_switch_async(config: &SwitchConfigLike, ctx: &ExpressionContext, matcher: &RuleMatcher) -> SwitchEvaluation {
    let _ = matcher;
    todo!("{config:?} {ctx:?}")
}
