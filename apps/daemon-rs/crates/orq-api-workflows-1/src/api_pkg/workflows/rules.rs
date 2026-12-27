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

use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{RuleOperator, SwitchCase, SwitchConfig, WorkflowCombine, WorkflowRule};
use rt::{Regex, num, sort, str16};
use serde_json::Value;

use super::expressions::{ExpressionContext, RenderOptions, evaluate_expression, render_template, single_expression, stringify_expression_value};

const RULE_MATCH_MAX_INPUT: usize = 100 * 1024;
const RULE_MATCH_MAX_PATTERN: usize = 1000;

/// A rule's (or a rule list's) answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuleEvaluation {
    pub result: bool,
    pub warnings: Vec<String>,
}

/// Operators whose point is to test for absence: a missing left side is an answer, not a warning.
fn is_presence_operator(op: RuleOperator) -> bool {
    matches!(op, RuleOperator::Exists | RuleOperator::IsEmpty | RuleOperator::IsNotEmpty)
}

fn rule_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => stringify_expression_value(value, false).unwrap_or_default(),
    }
}

/// A finite number from a number or a numeric text; `None` otherwise.
fn rule_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|n| n.is_finite()),
        Value::String(text) => text_number(text),
        _ => None,
    }
}

fn text_number(text: &str) -> Option<f64> {
    let trimmed = str16::trim(text);
    if trimmed.is_empty() || !rt::re!(r"^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$").test(trimmed) {
        return None;
    }
    Some(num::number(trimmed)).filter(|n| n.is_finite())
}

fn loose_equals(left: Option<&Value>, right: &str) -> bool {
    if rule_text(left) == right {
        return true;
    }
    if let (Some(a), Some(b)) = (rule_number(left), text_number(right)) {
        return a == b;
    }
    if let Some(Value::Bool(left)) = left {
        return str16::trim(right).to_lowercase() == left.to_string();
    }
    false
}

fn is_empty_value(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(text)) => str16::trim(text).is_empty(),
        Some(Value::Array(list)) => list.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        Some(_) => false,
    }
}

// --- The regex guard ---

/// `index` is a byte offset. The guard only looks for ASCII, which no byte of a longer character is.
fn is_quantifier_at(pattern: &str, index: usize) -> bool {
    match pattern.as_bytes().get(index) {
        Some(b'*' | b'+') => true,
        Some(b'{') => rt::re!(r"^\{\d+(,\d*)?\}").test(&pattern[index..]),
        _ => false,
    }
}

/// A repeated alternation is safe only when its alternatives are plain words that start differently.
fn safe_repeated_alternation(body: &str) -> bool {
    let content = rt::re!(r"^\?(:|<[A-Za-z_][A-Za-z0-9_]*>)").replace(body, "");
    if rt::re!(r"[()[\]\\.*+?{}^$]").test(&content) {
        return false;
    }
    let mut firsts: IndexSet<Vec<u16>> = IndexSet::new();
    for alternative in content.split('|') {
        // The first UTF-16 unit in lower case; half of a surrogate pair stays as it is.
        let Some(first) = alternative.chars().next() else { return false };
        let units = if first.len_utf16() == 1 {
            str16::units(&first.to_string().to_lowercase())
        } else {
            str16::char_code_at(alternative, 0).into_iter().collect()
        };
        if !firsts.insert(units) {
            return false;
        }
    }
    true
}

struct Group {
    start: usize,
    quantified: bool,
    alternation: bool,
}

/// Why a pattern is refused, or `None` when it may be compiled. A heuristic against catastrophic
/// backtracking: a repeated group that itself contains a repeat (`(a+)+`, `(.*)*`), a repeated
/// alternation whose branches may overlap (`(a|aa)*`), and backreferences.
fn unsafe_regex_reason(pattern: &str) -> Option<String> {
    if str16::len(pattern) > RULE_MATCH_MAX_PATTERN {
        return Some(format!("the pattern is longer than {RULE_MATCH_MAX_PATTERN} characters"));
    }
    let bytes = pattern.as_bytes();
    let mut groups: Vec<Group> = Vec::new();
    let mut in_class = false;
    let mut i = 0;
    while let Some(&ch) = bytes.get(i) {
        let at = i;
        i += 1;
        if ch == b'\\' {
            let next = bytes.get(at + 1).copied();
            if !in_class && (matches!(next, Some(b'1'..=b'9')) || (next == Some(b'k') && bytes.get(at + 2) == Some(&b'<'))) {
                return Some("backreferences are not allowed".into());
            }
            i += 1;
            continue;
        }
        if in_class {
            if ch == b']' {
                in_class = false;
            }
            continue;
        }
        match ch {
            b'[' => in_class = true,
            b'(' => groups.push(Group { start: at, quantified: false, alternation: false }),
            b'|' => {
                if let Some(top) = groups.last_mut() {
                    top.alternation = true;
                }
            }
            _ if is_quantifier_at(pattern, at) => groups.iter_mut().for_each(|group| group.quantified = true),
            b')' => {
                let Some(group) = groups.pop() else { continue };
                if is_quantifier_at(pattern, at + 1) {
                    if group.quantified {
                        return Some("nested quantifiers (like (a+)+ or (.*)*) can take forever to match".into());
                    }
                    if group.alternation && !safe_repeated_alternation(&pattern[group.start + 1..at]) {
                        return Some("a repeated alternation (like (a|aa)*) can take forever to match".into());
                    }
                }
                if group.quantified {
                    groups.iter_mut().for_each(|outer| outer.quantified = true);
                }
            }
            _ => {}
        }
    }
    None
}

/// `/pattern/flags` or a bare pattern as a regex, or the reason it is refused.
fn compile_rule_pattern(source: &str) -> Result<Regex, String> {
    let mut pattern = source;
    let mut flags = String::new();
    if let Some(literal) = rt::re!(r"^\/([\s\S]*)\/([A-Za-z]*)$").exec(source) {
        pattern = literal.str(1);
        let given = literal.str(2);
        if !rt::re!(r"^[gimsuy]*$").test(given) {
            return Err(format!("unknown regular-expression flags \"{given}\""));
        }
        // Stateful flags make `test` depend on the previous call: dropped.
        flags = given.chars().filter(|flag| !matches!(flag, 'g' | 'y')).collect::<IndexSet<char>>().into_iter().collect();
    }
    if let Some(reason) = unsafe_regex_reason(pattern) {
        return Err(reason);
    }
    Regex::new(pattern, &flags).map_err(|error| error.message().to_owned())
}

// --- Rules ---

/// A secret value inside a text that is about to be CLIPPED into a warning: replaced by its
/// placeholder first, so a clip can never leave a secret's prefix behind that the engine's redactor
/// (which matches whole values) would no longer recognise.
fn redact_for_clip(text: &str, secrets: &IndexMap<String, String>) -> String {
    let mut entries: Vec<(&str, &str, usize)> = secrets
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str(), str16::len(value)))
        .filter(|(_, _, length)| *length >= 4)
        .collect();
    sort::sort_by(&mut entries, |a, b| str16::compare(a.0, b.0));
    sort::sort_by(&mut entries, |a, b| b.2.cmp(&a.2));
    let mut out = text.to_owned();
    for (name, value, _) in entries {
        if out.contains(value) {
            out = out.replace(value, &format!("«secret:{name}»"));
        }
    }
    out
}

fn clipped(text: &str, ctx: &ExpressionContext) -> String {
    str16::slice(&redact_for_clip(text, &ctx.secrets), 0, 60).into_owned()
}

struct RuleOperands {
    left: Option<Value>,
    right: String,
    warnings: Vec<String>,
}

fn rule_operands(rule: &WorkflowRule, ctx: &ExpressionContext) -> RuleOperands {
    let mut warnings: Vec<String> = Vec::new();
    let left = if let Some(single) = single_expression(&rule.left) {
        let evaluated = evaluate_expression(&single, ctx);
        if !is_presence_operator(rule.op) {
            warnings.extend(evaluated.warnings);
        }
        evaluated.value
    } else {
        let rendered = render_template(&rule.left, ctx, RenderOptions::default());
        warnings.extend(rendered.warnings);
        Some(Value::String(rendered.text))
    };
    let mut right = String::new();
    if let Some(template) = &rule.right {
        let rendered = render_template(template, ctx, RenderOptions::default());
        right = rendered.text;
        warnings.extend(rendered.warnings);
    }
    RuleOperands { left, right, warnings }
}

/// What a `matches` rule searches: the compiled pattern's source and flags, and the (capped) text.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RuleMatchJob {
    pub source: String,
    pub flags: String,
    pub text: String,
}

/// `None` when the pattern is refused.
fn prepare_match(operands: &mut RuleOperands) -> Option<RuleMatchJob> {
    let regex = match compile_rule_pattern(&operands.right) {
        Ok(regex) => regex,
        Err(error) => {
            operands.warnings.push(format!("Rule \"matches\": the pattern is refused — {error}"));
            return None;
        }
    };
    let mut text = rule_text(operands.left.as_ref());
    if str16::len(&text) > RULE_MATCH_MAX_INPUT {
        operands.warnings.push(format!("Rule \"matches\": only the first {} KB of the value were searched", RULE_MATCH_MAX_INPUT / 1024));
        text = str16::slice(&text, 0, RULE_MATCH_MAX_INPUT as i64).into_owned();
    }
    Some(RuleMatchJob { source: regex.source().to_owned(), flags: regex.flags().to_owned(), text })
}

/// Every operator but `matches`, which runs through the supplied matcher.
fn decide_rule(rule: &WorkflowRule, operands: &mut RuleOperands, ctx: &ExpressionContext) -> bool {
    let RuleOperands { left, right, warnings } = operands;
    let (left, right) = (left.as_ref(), right.as_str());
    let mut numeric = |compare: fn(&f64, &f64) -> bool| match (rule_number(left), text_number(right)) {
        (Some(a), Some(b)) => compare(&a, &b),
        (a, _) => {
            let shown = if a.is_none() { clipped(&rule_text(left), ctx) } else { clipped(right, ctx) };
            warnings.push(format!("Rule \"{}\": \"{shown}\" is not a number", rule.op));
            false
        }
    };
    let contains = || match left {
        Some(Value::Array(list)) => list.iter().any(|item| loose_equals(Some(item), right)),
        _ => rule_text(left).contains(right),
    };
    let says = |flag: bool| match left {
        Some(Value::Bool(value)) => *value == flag,
        Some(Value::String(text)) => str16::trim(text).to_lowercase() == flag.to_string(),
        _ => false,
    };

    match rule.op {
        RuleOperator::Equals => loose_equals(left, right),
        RuleOperator::NotEquals => !loose_equals(left, right),
        RuleOperator::Contains => contains(),
        RuleOperator::NotContains => !contains(),
        RuleOperator::StartsWith => rule_text(left).starts_with(right),
        RuleOperator::EndsWith => rule_text(left).ends_with(right),
        // Decided by evaluate_rule_async before entering this match.
        RuleOperator::Matches => false,
        RuleOperator::Gt => numeric(f64::gt),
        RuleOperator::Gte => numeric(f64::ge),
        RuleOperator::Lt => numeric(f64::lt),
        RuleOperator::Lte => numeric(f64::le),
        RuleOperator::IsEmpty => is_empty_value(left),
        RuleOperator::IsNotEmpty => !is_empty_value(left),
        RuleOperator::Exists => left.is_some(),
        RuleOperator::IsTrue => says(true),
        RuleOperator::IsFalse => says(false),
        // A run's frozen definition may name one another version knows.
        RuleOperator::Unknown(op) => {
            warnings.push(format!("Unknown rule operator \"{op}\""));
            false
        }
    }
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
    let mut operands = rule_operands(rule, ctx);
    if rule.op != RuleOperator::Matches {
        let result = decide_rule(rule, &mut operands, ctx);
        return RuleEvaluation { result, warnings: operands.warnings };
    }
    let Some(prepared) = prepare_match(&mut operands) else {
        return RuleEvaluation { result: false, warnings: operands.warnings };
    };
    let mut warnings = operands.warnings;
    match matcher(prepared).await {
        Ok(answer) => {
            warnings.extend(answer.warning);
            RuleEvaluation { result: answer.result, warnings }
        }
        Err(error) => {
            warnings.push(format!("Rule \"matches\": the pattern could not be evaluated — {}", error.message()));
            RuleEvaluation { result: false, warnings }
        }
    }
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
    let mut warnings: Vec<String> = Vec::new();
    let mut all = true;
    let mut any = false;
    for rule in rules {
        let evaluated = evaluate_rule_async(rule, ctx, matcher).await;
        warnings.extend(evaluated.warnings);
        all &= evaluated.result;
        any |= evaluated.result;
    }
    RuleEvaluation { result: if combine == WorkflowCombine::All { all } else { any }, warnings }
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
    let mut warnings: Vec<String> = Vec::new();
    for (index, current) in config.cases.iter().enumerate() {
        let evaluated = evaluate_rules_async(current.combine, &current.rules, ctx, matcher).await;
        warnings.extend(evaluated.warnings);
        if evaluated.result {
            return SwitchEvaluation { handle: Some(format!("case:{index}")), warnings };
        }
    }
    SwitchEvaluation { handle: config.fallback.then(|| "default".to_owned()), warnings }
}

#[cfg(test)]
#[path = "rules_test.rs"]
mod rules_test;
