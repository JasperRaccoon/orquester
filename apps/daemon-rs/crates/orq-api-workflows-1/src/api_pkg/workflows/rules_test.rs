use super::*;
use crate::api_pkg::workflows::expressions::ExpressionNodeState;
use serde_json::json;

fn node(output: Value) -> ExpressionNodeState {
    ExpressionNodeState { output: Some(output), status: "succeeded".into(), error: None }
}

fn context() -> ExpressionContext {
    ExpressionContext {
        nodes: [
            ("Fetch".to_owned(), node(json!({"count": 3, "tickets": ["A-1", "A-2"], "none": [], "flag": true, "text": "Hello World\n"}))),
            ("Agent".to_owned(), node(json!({"text": "  "}))),
        ]
        .into(),
        input: Some(json!({"n": "10", "s": "abc", "obj": {}, "full": {"a": 1}, "t": "TRUE", "f": "false", "nil": null})),
        trigger: Some(json!({"kind": "manual"})),
        run: Some(json!({})),
        project: Some(json!({})),
        ..Default::default()
    }
}

fn rule<'a>(left: &str, op: RuleOperator, right: impl Into<Option<&'a str>>) -> WorkflowRule {
    WorkflowRule { left: left.into(), op, right: right.into().map(str::to_owned), extra: Default::default() }
}

fn matcher() -> RuleMatcher {
    Rc::new(|RuleMatchJob { source, flags, text }| {
        Box::pin(async move { Ok(RuleMatchAnswer { result: Regex::new(&source, &flags)?.test(&text), warning: None }) })
    })
}

async fn evaluate(rule: WorkflowRule) -> RuleEvaluation {
    evaluate_rule_async(&rule, &context(), &matcher()).await
}

async fn check<'a>(left: &str, op: RuleOperator, right: impl Into<Option<&'a str>>) -> bool {
    evaluate(rule(left, op, right)).await.result
}

use RuleOperator::*;

/// equals / notEquals compare loosely across representations
#[rt::test]
async fn equals_compares_loosely() {
    assert!(check("{{ nodes.Fetch.output.count }}", Equals, "3").await);
    assert!(check("{{ nodes.Fetch.output.count }}", Equals, "3.0").await);
    assert!(check("{{ input.n }}", Equals, "10").await);
    assert!(check("{{ nodes.Fetch.output.flag }}", Equals, "true").await);
    assert!(check("{{ nodes.Fetch.output.flag }}", Equals, " TRUE ").await);
    assert!(check("{{ input.s }}", Equals, "abc").await);
    assert!(!check("{{ input.s }}", Equals, "ABC").await);
    assert!(check("{{ input.s }}", NotEquals, "x").await);
    assert!(check("{{ nodes.Fetch.output.tickets }}", Equals, r#"["A-1","A-2"]"#).await);
    assert!(check("x-{{ input.s }}", Equals, "x-abc").await, "a mixed template compares as text");
}

/// contains searches lists by element and text by substring
#[rt::test]
async fn contains_searches_lists_and_text() {
    assert!(check("{{ nodes.Fetch.output.tickets }}", Contains, "A-2").await);
    assert!(!check("{{ nodes.Fetch.output.tickets }}", Contains, "A-").await, "elements, not substrings");
    assert!(check("{{ nodes.Fetch.output.text }}", Contains, "World").await);
    assert!(check("{{ nodes.Fetch.output.text }}", NotContains, "Mars").await);
    assert!(check("{{ nodes.Fetch.output.text }}", StartsWith, "Hello").await);
    assert!(check("{{ nodes.Fetch.output.text }}", EndsWith, "World\n").await);
}

/// numeric comparisons parse numbers and warn on non-numbers
#[rt::test]
async fn numeric_comparisons() {
    assert!(check("{{ nodes.Fetch.output.count }}", Gt, "2").await);
    assert!(check("{{ input.n }}", Gte, "10").await);
    assert!(!check("{{ input.n }}", Lt, "9.5").await);
    assert!(check("{{ input.n }}", Lte, "1e2").await);
    let bad = evaluate(rule("{{ input.s }}", Gt, "1")).await;
    assert!(!bad.result);
    assert_eq!(bad.warnings.len(), 1);
    // A warning must redact before clipping: clipping first leaks a prefix of a long secret.
    let secret = format!("{}-very-long-secret-value-that-passes-sixty-chars", "S".repeat(40));
    let ctx = ExpressionContext {
        input: Some(Value::String(secret.clone())),
        secrets: [("TOKEN".to_owned(), secret)].into(),
        ..context()
    };
    let redacted = evaluate_rules_async(WorkflowCombine::All, &[rule("{{ input }}", Gt, "3")], &ctx, &matcher()).await;
    assert!(!redacted.result);
    let warning = redacted.warnings.join("\n");
    assert!(!warning.contains("SSSSSSSSSS"), "{warning}");
    assert!(warning.contains("«secret:TOKEN»"), "{warning}");

    for invalid in ["0x10", "", "Infinity"] {
        let result = evaluate(rule(invalid, Gt, "-1")).await;
        assert!(!result.result);
        assert_eq!(result.warnings.len(), 1);
    }
}

/// presence operators treat a missing value as an answer, without a warning
#[rt::test]
async fn presence_operators() {
    let missing = evaluate(rule("{{ nodes.Fetch.output.nope }}", Exists, None)).await;
    assert_eq!(missing, RuleEvaluation { result: false, warnings: vec![] });
    assert!(check("{{ nodes.Fetch.output.count }}", Exists, None).await);
    assert!(check("{{ input.nil }}", Exists, None).await, "null is a value");
    assert_eq!(evaluate(rule("{{ nodes.Nope.output }}", IsEmpty, None)).await, RuleEvaluation { result: true, warnings: vec![] });
    assert!(check("{{ nodes.Fetch.output.none }}", IsEmpty, None).await);
    assert!(check("{{ input.obj }}", IsEmpty, None).await);
    assert!(check("{{ nodes.Agent.output.text }}", IsEmpty, None).await, "whitespace only");
    assert!(check("{{ input.full }}", IsNotEmpty, None).await);
    assert!(check("{{ nodes.Fetch.output.count }}", IsNotEmpty, None).await);
    let warned = evaluate(rule("{{ nodes.Fetch.output.nope }}", Equals, "")).await;
    assert!(warned.result);
    assert_eq!(warned.warnings.len(), 1, "a comparison on a missing value warns");
}

/// isTrue / isFalse
#[rt::test]
async fn is_true_is_false() {
    assert!(check("{{ nodes.Fetch.output.flag }}", IsTrue, None).await);
    assert!(check("{{ input.t }}", IsTrue, None).await);
    assert!(check("{{ input.f }}", IsFalse, None).await);
    assert!(!check("{{ input.s }}", IsTrue, None).await);
    assert!(!check("{{ input.s }}", IsFalse, None).await);
}

/// matches with plain and /literal/flags patterns
#[rt::test]
async fn matches_plain_and_literal_patterns() {
    assert!(check("{{ input.s }}", Matches, "^a.c$").await);
    assert!(!check("{{ input.s }}", Matches, "^A").await);
    assert!(check("{{ input.s }}", Matches, "/^A/i").await);
    assert!(check("{{ input.s }}", Matches, "/b/g").await);
    let invalid = evaluate(rule("{{ input.s }}", Matches, "(unclosed")).await;
    assert!(!invalid.result);
    assert_eq!(invalid.warnings.len(), 1);
    assert_eq!(evaluate(rule("x", Matches, "/a/q")).await.warnings.len(), 1);
}

/// matches refuses catastrophic patterns
#[rt::test]
async fn matches_refuses_catastrophic_patterns() {
    for pattern in ["(a+)+$", "(.*)*", r"(\w+\s?)*$", "((ab)+)*", "(a|aa)*b", "(x+){2,}", r"(a)\1", r"(?<x>a)\k<x>"] {
        let evaluated = evaluate(rule("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!", Matches, pattern)).await;
        assert!(!evaluated.result, "{pattern}");
        assert_eq!(evaluated.warnings.len(), 1, "{pattern}");
    }
    for pattern in [r"^v\d+\.\d+", "(foo|bar)+", "(?:ab)+c", "[(+)]+", "a{2,3}", "(ab)?c*", r"\(a+\)+", "x(a+)y"] {
        assert_eq!(evaluate(rule("anything", Matches, pattern)).await.warnings, Vec::<String>::new(), "{pattern}");
    }
    assert_eq!(evaluate(rule("x", Matches, "a".repeat(1001).as_str())).await.warnings.len(), 1);
}

/// matches only searches the first 100 KB
#[rt::test]
async fn matches_searches_the_first_100_kb() {
    let big = ExpressionContext { input: Some(json!({"text": format!("{}NEEDLE", "x".repeat(100 * 1024))})), ..context() };
    let evaluated = evaluate_rule_async(&rule("{{ input.text }}", Matches, "NEEDLE"), &big, &matcher()).await;
    assert!(!evaluated.result);
    assert_eq!(evaluated.warnings.len(), 1);
}

/// combines with all / any
#[rt::test]
async fn combines_with_all_or_any() {
    let yes = || rule("{{ input.s }}", Equals, "abc");
    let no = || rule("{{ input.s }}", Equals, "zzz");
    for (combine, rules, expected) in [
        (WorkflowCombine::All, vec![yes(), yes()], true),
        (WorkflowCombine::All, vec![yes(), no()], false),
        (WorkflowCombine::Any, vec![no(), yes()], true),
        (WorkflowCombine::Any, vec![no(), no()], false),
        (WorkflowCombine::All, vec![], true),
        (WorkflowCombine::Any, vec![], false),
    ] {
        assert_eq!(evaluate_rules_async(combine, &rules, &context(), &matcher()).await.result, expected, "{combine} {rules:?}");
    }
}

/// collects every rule's warnings
#[rt::test]
async fn collects_every_rules_warnings() {
    let rules = [rule("{{ input.s }}", Equals, "abc"), rule("{{ input.x }}", Equals, "1"), rule("{{ input.y }}", Equals, "1")];
    assert_eq!(evaluate_rules_async(WorkflowCombine::Any, &rules, &context(), &matcher()).await.warnings.len(), 2);
}

fn switch_config() -> SwitchConfigLike {
    let case = |label: &str, over: &str| SwitchCaseLike {
        label: Some(label.into()),
        combine: WorkflowCombine::All,
        rules: vec![rule("{{ nodes.Fetch.output.count }}", Gt, over)],
    };
    SwitchConfigLike { cases: vec![case("big", "5"), case("some", "0"), case("also", "1")], fallback: true }
}

/// takes the first matching case
#[rt::test]
async fn switch_takes_the_first_matching_case() {
    let evaluated = evaluate_switch_async(&switch_config(), &context(), &matcher()).await;
    assert_eq!(evaluated, SwitchEvaluation { handle: Some("case:1".into()), warnings: vec![] });
}

/// falls back to default, or to nothing
#[rt::test]
async fn switch_falls_back_to_default_or_nothing() {
    let mut none = switch_config();
    none.cases.truncate(1);
    assert_eq!(evaluate_switch_async(&none, &context(), &matcher()).await.handle.as_deref(), Some("default"));
    none.fallback = false;
    assert_eq!(evaluate_switch_async(&none, &context(), &matcher()).await.handle, None);
}
