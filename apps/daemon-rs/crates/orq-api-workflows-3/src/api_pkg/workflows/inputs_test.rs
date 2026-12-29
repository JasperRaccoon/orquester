use super::*;
use orq_api_workflows_2::api_pkg::workflows::types::{Workflow, WorkflowNodeType};
use rt::json::with;
use serde_json::json;

use super::super::testing::{test_edge, test_node, test_workflow};

type Spec = WorkflowTypedValueSpec<'static>;
const STRING: Spec = Spec { r#type: WorkflowOutputType::String, values: None };
const NUMBER: Spec = Spec { r#type: WorkflowOutputType::Number, values: None };
const BOOLEAN: Spec = Spec { r#type: WorkflowOutputType::Boolean, values: None };
const JSON: Spec = Spec { r#type: WorkflowOutputType::Json, values: None };

fn decl(value: Value) -> WorkflowInputDecl {
    rt::json::from_value(value).unwrap()
}
fn env() -> WorkflowInputDecl {
    decl(env_json())
}
fn env_json() -> Value {
    json!({ "name": "env", "type": "enum", "values": ["stg", "prd"], "required": true })
}
fn count_json() -> Value {
    json!({ "name": "count", "type": "number", "default": 3 })
}
fn count() -> WorkflowInputDecl {
    decl(count_json())
}
fn dry_json() -> Value {
    json!({ "name": "dry", "type": "boolean" })
}
fn note_json() -> Value {
    json!({ "name": "note", "type": "string", "multiline": true })
}
fn decls() -> Vec<WorkflowInputDecl> {
    [env_json(), count_json(), dry_json(), note_json()].map(decl).into()
}
fn validate(inputs: &[WorkflowInputDecl], input: Value) -> WorkflowInputCheck {
    validate_workflow_input(Some(inputs), Some(&input), ValidateWorkflowInputOptions::default()).unwrap()
}
fn validate_lenient(inputs: &[WorkflowInputDecl], input: Value) -> WorkflowInputCheck {
    validate_workflow_input(Some(inputs), Some(&input), ValidateWorkflowInputOptions { require_all: Some(false) }).unwrap()
}
fn good(value: Value) -> WorkflowInputCheck {
    WorkflowInputCheck { value: Some(value), errors: Vec::new() }
}
fn errors(list: &[(&str, &str)]) -> Vec<WorkflowInputError> {
    list.iter().map(|(input, message)| WorkflowInputError { input: Some((*input).into()), message: (*message).into() }).collect()
}

/// "numbers: numbers and plain decimal numerals only"
#[test]
fn numbers_and_plain_decimal_numerals_only() {
    assert_eq!(coerce_typed_value(NUMBER, &json!(42)).unwrap(), Ok(json!(42)));
    assert_eq!(coerce_typed_value(NUMBER, &json!("42")).unwrap(), Ok(json!(42)));
    assert_eq!(coerce_typed_value(NUMBER, &json!(" -1.5 ")).unwrap(), Ok(json!(-1.5)));
    assert_eq!(coerce_typed_value(NUMBER, &json!("0.25")).unwrap(), Ok(json!(0.25)));
    // TS's NaN and Infinity have no `Value`: they can only come as `null`.
    let bad = json!([
        "", "abc", "0x10", "0b11", "0o7", "1e3", "-1.5e2", "+1", ".5", "1.", "-", "- 1", "Infinity", "1,5", true, null, [], {}, f64::NAN,
        f64::INFINITY
    ]);
    for bad in bad.as_array().unwrap() {
        assert!(coerce_typed_value(NUMBER, bad).unwrap().is_err(), "rejects {bad}");
    }
    assert!(coerce_typed_value(NUMBER, &json!("9".repeat(400))).unwrap().is_err(), "a numeral past every number");
}

/// "booleans: true/false and their exact text only"
#[test]
fn booleans_and_their_exact_text_only() {
    assert_eq!(coerce_typed_value(BOOLEAN, &json!(true)).unwrap(), Ok(json!(true)));
    assert_eq!(coerce_typed_value(BOOLEAN, &json!("false")).unwrap(), Ok(json!(false)));
    for bad in [json!("TRUE"), json!("yes"), json!(1), json!(0), json!("1"), json!("")] {
        assert!(coerce_typed_value(BOOLEAN, &bad).unwrap().is_err());
    }
}

/// "text is never coerced from another type"
#[test]
fn text_is_never_coerced() {
    assert_eq!(coerce_typed_value(STRING, &json!("")).unwrap(), Ok(json!("")));
    assert!(coerce_typed_value(STRING, &json!(42)).unwrap().is_err());
    assert!(coerce_typed_value(STRING, &json!(false)).unwrap().is_err());
}

/// "an enum value must be one of the values, exactly"
#[test]
fn an_enum_value_must_be_one_of_the_values() {
    assert_eq!(coerce_typed_value(&env(), &json!("stg")).unwrap(), Ok(json!("stg")));
    assert_eq!(coerce_typed_value(&env(), &json!("STG")).unwrap(), Err("must be one of: stg, prd".into()));
    let values = ["1".to_owned()];
    let spec = WorkflowTypedValueSpec { r#type: WorkflowOutputType::Enum, values: Some(&values) };
    assert!(coerce_typed_value(spec, &json!(1)).unwrap().is_err());
}

/// "json takes any value"
#[test]
fn json_takes_any_value() {
    assert_eq!(coerce_typed_value(JSON, &json!({ "a": [1] })).unwrap(), Ok(json!({ "a": [1] })));
    assert_eq!(coerce_typed_value(JSON, &Value::Null).unwrap(), Ok(Value::Null));
}

/// "passes any input through when nothing is declared"
#[test]
fn passes_any_input_through_when_nothing_is_declared() {
    let options = ValidateWorkflowInputOptions::default();
    assert_eq!(validate_workflow_input(None, Some(&json!([1, 2])), options).unwrap(), good(json!([1, 2])));
    assert_eq!(validate_workflow_input(Some(&[]), Some(&json!("text")), options).unwrap(), good(json!("text")));
    assert_eq!(validate_workflow_input(None, None, options).unwrap(), WorkflowInputCheck { value: None, errors: Vec::new() });
}

/// "applies defaults and coerces, in declared order"
#[test]
fn applies_defaults_and_coerces_in_declared_order() {
    let result = validate(&decls(), json!({ "note": "hi", "dry": "true", "env": "prd" }));
    assert_eq!(result, good(json!({ "env": "prd", "count": 3, "dry": true, "note": "hi" })));
    assert_eq!(rt::json::keys(result.value.unwrap().as_object().unwrap()), ["env", "count", "dry", "note"]);
}

/// "a given value wins over the default; null counts as absent for an optional input"
#[test]
fn a_given_value_wins_over_the_default() {
    assert_eq!(validate(&decls(), json!({ "env": "stg", "count": "7" })).value, Some(json!({ "env": "stg", "count": 7 })));
    let nulls = json!({ "env": "stg", "count": null, "dry": null });
    assert_eq!(validate(&decls(), nulls).value, Some(json!({ "env": "stg", "count": 3 })));
}

/// "null for a required input is a wrong type, also with a default and in a test run"
#[test]
fn null_for_a_required_input_is_a_wrong_type() {
    let required = [decl(json!({ "name": "count", "type": "number", "required": true, "default": 3 }))];
    let expected = errors(&[("count", "input `count` must be a number (got null)")]);
    assert_eq!(validate(&required, json!({ "count": null })).errors, expected);
    assert_eq!(validate_lenient(&required, json!({ "count": null })).errors, expected);
    let expected = errors(&[("env", "input `env` must be one of: stg, prd (got null)")]);
    assert_eq!(validate(&[env()], json!({ "env": null })).errors, expected);
}

/// "an absent optional input without a default stays absent"
#[test]
fn an_absent_optional_input_stays_absent() {
    assert_eq!(validate(&[dry_json(), note_json()].map(decl), json!({})), good(json!({})));
}

/// "absent or null input counts as an empty object"
#[test]
fn absent_or_null_input_counts_as_an_empty_object() {
    assert_eq!(validate(&[count()], Value::Null), good(json!({ "count": 3 })));
    let absent = validate_workflow_input(Some(&[count()]), None, ValidateWorkflowInputOptions::default()).unwrap();
    assert_eq!(absent, good(json!({ "count": 3 })));
}

/// "returns every error at once, each naming the input and the fix"
#[test]
fn returns_every_error_at_once() {
    let result = validate(&decls(), json!({ "count": "many", "dry": "yes", "note": 5, "extra": 1 }));
    let expected = errors(&[
        ("env", "input `env` is required: pass one of: stg, prd"),
        ("count", r#"input `count` must be a number (got "many")"#),
        ("dry", r#"input `dry` must be true or false (got "yes")"#),
        ("note", "input `note` must be text (got 5)"),
        ("extra", "unknown input `extra`: remove it (this workflow takes env, count, dry, note)"),
    ]);
    assert_eq!(result.errors, expected);
}

/// "names the allowed values for a bad enum value"
#[test]
fn names_the_allowed_values_for_a_bad_enum_value() {
    let expected = errors(&[("env", r#"input `env` must be one of: stg, prd (got "dev")"#)]);
    assert_eq!(validate(&[env()], json!({ "env": "dev" })).errors, expected);
}

/// "an empty text is missing when the input is required"
#[test]
fn an_empty_text_is_missing_when_required() {
    let title = |required: bool| [decl(json!({ "name": "title", "type": "string", "required": required }))];
    let expected = errors(&[("title", "input `title` is required: it cannot be empty")]);
    assert_eq!(validate(&title(true), json!({ "title": "" })).errors, expected);
    assert_eq!(validate(&title(false), json!({ "title": "" })), good(json!({ "title": "" })));
}

/// "suggests the declared name for a key in another case"
#[test]
fn suggests_the_declared_name_for_another_case() {
    let result = validate(&[env()], json!({ "env": "stg", "ENV": "prd" }));
    assert_eq!(result.errors, errors(&[("ENV", "unknown input `ENV`: did you mean `env`?")]));
}

/// "refuses an input that is not an object"
#[test]
fn refuses_an_input_that_is_not_an_object() {
    for bad in [json!("text"), json!(5), json!([1]), json!(true)] {
        let result = validate(&decls(), bad);
        assert_eq!(result.errors.len(), 1);
        assert_eq!(result.errors[0].input, None);
        let expected = r#"must be a JSON object of named inputs, e.g. {"env": …, "count": …, "dry": …}"#;
        assert!(result.errors[0].message.contains(expected), "{}", result.errors[0].message);
    }
}

/// "requireAll: false (test runs) skips only the missing required inputs"
#[test]
fn require_all_false_skips_only_missing_required_inputs() {
    assert_eq!(validate_lenient(&decls(), json!({})), good(json!({ "count": 3 })));
    let wrong = validate_lenient(&decls(), json!({ "count": "x" }));
    assert_eq!(wrong.errors.len(), 1);
    assert_eq!(wrong.errors[0].input.as_deref(), Some("count"));
}

/// "names at most ten unknown keys, then counts the rest"
#[test]
fn names_at_most_ten_unknown_keys() {
    let mut input = json!({ "env": "stg" });
    for i in 0..25 {
        input[format!("k{i}")] = json!(i);
    }
    let errors = validate(&[env()], input).errors;
    assert_eq!(errors.len(), 11);
    assert_eq!(errors[10].message, "15 more unknown inputs: this workflow takes only env");
}

/// "an own __proto__ key is an unknown input, never a prototype write"
#[test]
fn an_own_proto_key_is_an_unknown_input() {
    let input = rt::json::parse(r#"{"env":"stg","__proto__":{"polluted":1}}"#).unwrap();
    let result = validate(&[env()], input);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(result.errors[0].input.as_deref(), Some("__proto__"));
    assert_eq!(result.value, Some(json!({ "env": "stg" })));
}

/// "quotes long values short"
#[test]
fn quotes_long_values_short() {
    let result = validate(&[count()], json!({ "count": "x".repeat(200) }));
    assert!(rt::str16::len(&result.errors[0].message) < 100);
}

/// a quoted value is never cut inside an emoji
#[test]
fn a_quoted_value_is_never_cut_inside_an_emoji() {
    assert_eq!(describe_typed_value(&json!("x".repeat(39) + "😀")), format!("\"{}…\"", "x".repeat(39)));
}

/// How an error quotes a value, in full: TS only checks that the message is short. The cut counts UTF-16 units.
#[test]
fn values_as_an_error_quotes_them() {
    let x = |count: usize| "x".repeat(count);
    for (raw, shown) in [
        (json!([1]), "a list".to_owned()),
        (json!({ "a": 1 }), "an object".into()),
        (json!(null), "null".into()),
        (json!(1.5), "1.5".into()),
        (json!("a \"b\"\n"), r#""a \"b\"\n""#.into()),
        (json!(x(40)), format!("\"{}\"", x(40))),
        (json!(x(41)), format!("\"{}…\"", x(40))),
        (json!(x(38) + "😀"), format!("\"{}😀\"", x(38))),
        (json!(x(38) + "😀x"), format!("\"{}😀…\"", x(38))),
    ] {
        assert_eq!(describe_typed_value(&raw), shown);
    }
}

/// The messages TS words but does not test: a default that does not fit, a long list of values, an enum with none.
#[test]
fn messages_of_odd_declarations() {
    let bad_default = decl(json!({ "name": "n", "type": "number", "default": "x" }));
    let expected = errors(&[("n", "input `n`'s default must be a number: fix the trigger's default")]);
    assert_eq!(validate(&[bad_default], json!({})).errors, expected);
    let values: Vec<String> = (0..22).map(|i| format!("v{i}")).collect();
    let many = decl(json!({ "name": "e", "type": "enum", "required": true, "values": values }));
    let shown = values[..20].join(", ");
    assert_eq!(typed_value_expectation(&many), format!("must be one of: {shown}, … (2 more)"));
    assert_eq!(validate(&[many], json!({})).errors[0].message, format!("input `e` is required: pass one of: {shown}"));
    let none = [decl(json!({ "name": "e", "type": "enum", "required": true }))];
    assert_eq!(validate(&none, json!({})).errors[0].message, "input `e` is required: pass one of: (no values declared)");
    let expected = errors(&[("e", r#"input `e` has no allowed values (declare its values) (got "a")"#)]);
    assert_eq!(validate(&none, json!({ "e": "a" })).errors, expected);
}

/// "workflowInputErrorsText joins and caps"
#[test]
fn workflow_input_errors_text_joins_and_caps() {
    let errors: Vec<_> = (0..12).map(|i| WorkflowInputError { input: None, message: format!("e{i}") }).collect();
    assert_eq!(workflow_input_errors_text(&errors[..2], None), "e0; e1");
    assert!(workflow_input_errors_text(&errors, None).ends_with("e9; … (2 more)"));
}

// which trigger's inputs a run uses

fn triggers() -> Workflow {
    let first = json!({ "name": "First", "disabled": true });
    let nodes = [
        test_node("m1", WorkflowNodeType::TriggerManual, json!({ "inputs": [env_json()] }), first),
        test_node("m2", WorkflowNodeType::TriggerManual, json!({ "inputs": [count_json()] }), json!({ "name": "Second" })),
        test_node("s", WorkflowNodeType::TriggerSchedule, json!({ "cron": "0 * * * *" }), json!({ "name": "Hourly" })),
    ];
    test_workflow(&nodes, &[], Value::Null)
}

/// "the named manual trigger, else the first enabled one"
#[test]
fn the_named_manual_trigger_else_the_first_enabled() {
    let nodes = triggers().nodes;
    let id = |trigger: Option<&str>| manual_trigger_for(&nodes, trigger).map(|node| node.id.clone());
    assert_eq!(id(Some("m1")).as_deref(), Some("m1"));
    assert_eq!(id(None).as_deref(), Some("m2"));
    assert_eq!(id(Some("s")), None);
    assert_eq!(workflow_run_inputs(&nodes, None), Some(&[count()][..]));
    assert_eq!(workflow_run_inputs(&nodes, Some("m1")), Some(&[env()][..]));
    assert_eq!(workflow_run_inputs(&nodes, Some("s")), None);
}

/// "an empty list declares nothing"
#[test]
fn an_empty_list_declares_nothing() {
    assert_eq!(declared_inputs(Some(&[])), None);
    assert_eq!(declared_inputs(None), None);
    assert_eq!(declared_inputs(Some(&[env()])), Some(&[env()][..]));
}

// inputDeclarationProblems

fn problems(inputs: Value) -> Vec<WorkflowProblem> {
    let node = test_node("t", WorkflowNodeType::TriggerManual, json!({ "inputs": inputs }), json!({ "name": "Manual" }));
    input_declaration_problems(node.as_node_of().unwrap())
}
fn codes_at(inputs: Value) -> Vec<String> {
    let line = |problem: WorkflowProblem| format!("{}:{}@{}", problem.severity.as_str(), problem.code, problem.field.unwrap());
    problems(inputs).into_iter().map(line).collect()
}
const NONE: [&str; 0] = [];

/// "a good declaration has no problems"
#[test]
fn a_good_declaration_has_no_problems() {
    assert_eq!(codes_at(json!([env_json(), count_json(), dry_json(), note_json()])), NONE);
    assert_eq!(codes_at(json!([])), NONE);
}

/// "names are unique"
#[test]
fn names_are_unique() {
    let inputs = json!([count_json(), with(dry_json(), json!({ "name": "count" }))]);
    assert_eq!(codes_at(inputs), ["error:duplicate_input@config.inputs.1.name"]);
}

/// "at most 30 inputs"
#[test]
fn at_most_30_inputs() {
    let many: Vec<Value> = (0..31).map(|i| json!({ "name": format!("i{i}"), "type": "string" })).collect();
    assert_eq!(codes_at(many.into()), ["error:too_many_inputs@config.inputs"]);
}

/// "an enum has 1–50 unique, non-empty values"
#[test]
fn an_enum_has_1_to_50_unique_values() {
    let fifty: Vec<String> = (0..51).map(|i| format!("v{i}")).collect();
    for input in [
        json!({ "name": "e", "type": "enum" }),
        json!({ "name": "e", "type": "enum", "values": [] }),
        json!({ "name": "e", "type": "enum", "values": fifty }),
    ] {
        assert_eq!(codes_at(json!([input])), ["error:input_values@config.inputs.0.values"]);
    }
    let codes = codes_at(json!([{ "name": "e", "type": "enum", "values": ["a", "a", " "] }]));
    assert_eq!(codes, ["error:input_values@config.inputs.0.values.1", "error:input_values@config.inputs.0.values.2"]);
}

/// "values on a non-enum only warn"
#[test]
fn values_on_a_non_enum_only_warn() {
    let codes = codes_at(json!([{ "name": "s", "type": "string", "values": ["a"] }]));
    assert_eq!(codes, ["warning:input_values_ignored@config.inputs.0.values"]);
}

/// "the default fits the type and the values exactly"
#[test]
fn the_default_fits_the_type_exactly() {
    let dev = with(env_json(), json!({ "default": "dev" }));
    for input in [
        json!({ "name": "n", "type": "number", "default": "42" }),
        json!({ "name": "b", "type": "boolean", "default": "true" }),
        json!({ "name": "s", "type": "string", "default": 1 }),
        dev.clone(),
    ] {
        assert_eq!(codes_at(json!([input])), ["error:input_default@config.inputs.0.default"]);
    }
    let prd = with(env_json(), json!({ "default": "prd" }));
    let good = json!([prd, { "name": "n", "type": "number", "default": 0 }, { "name": "b", "type": "boolean", "default": false }]);
    assert_eq!(codes_at(good), NONE);
    assert_eq!(problems(json!([dev]))[0].message, r#"Manual: input `env`: the default must be one of: stg, prd (it is "dev")"#);
}

/// "the description is at most 300 characters"
#[test]
fn the_description_is_at_most_300_characters() {
    let described = |length: usize| json!([{ "name": "s", "type": "string", "description": "x".repeat(length) }]);
    assert_eq!(codes_at(described(301)), ["error:input_description_too_long@config.inputs.0.description"]);
    assert_eq!(codes_at(described(300)), NONE);
}

/// "only text can be multi-line"
#[test]
fn only_text_can_be_multi_line() {
    let number = |multiline: bool| json!([{ "name": "n", "type": "number", "multiline": multiline }]);
    assert_eq!(codes_at(number(true)), ["error:input_multiline@config.inputs.0.multiline"]);
    assert_eq!(codes_at(number(false)), NONE);
}

/// The undeclared-input check, which TS covers through `validate.test.ts`, a crate further on.
#[test]
fn undeclared_inputs_of_references() {
    use orq_api_workflows_1::api_pkg::workflows::expressions::template_references;
    let workflow = triggers();
    let edges = [test_edge("m1", "code", None, None), test_edge("s", "far", None, None)];
    let check = create_undeclared_input_check(&workflow.nodes, &edges);
    let code = test_node("code", WorkflowNodeType::Code, Value::Null, Value::Null);
    let far = test_node("far", WorkflowNodeType::Code, Value::Null, Value::Null);
    let read = |node: &WorkflowNode, source: &str| {
        let found = check(node, &template_references(source)[0])?;
        Some(format!("{} of {}", found.name, found.declared.join(",")))
    };
    assert_eq!(read(&code, "{{ trigger.input.other }}").as_deref(), Some("other of env,count"));
    assert_eq!(read(&code, "{{ trigger.input.count }}"), None);
    assert_eq!(read(&code, "{{ nodes.First.output.input.count }}").as_deref(), Some("count of env"));
    assert_eq!(read(&code, "{{ nodes.Hourly.output.input.count }}"), None);
    assert_eq!(read(&code, "{{ input.input.count }}").as_deref(), Some("count of env"));
    assert_eq!(read(&far, "{{ input.input.count }}"), None);
    let undeclared = create_undeclared_input_check(&workflow.nodes[2..], &edges);
    assert_eq!(undeclared(&code, &template_references("{{ trigger.input.other }}")[0]), None);
}

/// Not in TS's tests: a type this build does not know, in a frozen definition, is the `TypeError` TS ends with.
#[test]
fn a_type_this_build_does_not_know_is_a_type_error() {
    let inputs = [decl(json!({ "name": "day", "type": "date", "default": "x" }))];
    let options = ValidateWorkflowInputOptions::default();
    for input in [json!({}), json!({ "day": "2026-01-01" })] {
        let error = validate_workflow_input(Some(&inputs), Some(&input), options).unwrap_err();
        assert_eq!(error.message(), "Cannot read properties of undefined (reading 'ok')");
    }
    let required = [decl(json!({ "name": "day", "type": "date", "required": true }))];
    let check = validate_workflow_input(Some(&required), None, options).unwrap();
    assert_eq!(check.errors, errors(&[("day", "input `day` is required: undefined")]));
}
