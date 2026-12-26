//! Port of packages/api/src/workflows/inputs.ts
//!
//! Automated workflows, typed manual-trigger inputs (spec 2026-11-10 §4). One module for the daemon (every run's input, a
//! sub-workflow block's input) and the MCP (`run_workflow`'s errors): the declaration rules `validate_workflow` reports, and the
//! check that turns a run's raw input into the validated, defaulted one.
//!
//! The check applies defaults, refuses a missing required input, a wrong type, an enum value not among its values and an unknown
//! key, and coerces only a plain decimal numeral → its number ("42", "-1.5") and "true"/"false" → booleans: agents often send
//! every value as a string. Every problem is returned at once, each naming the input and the fix. Agent outputs (§5.2) use the
//! same coercion ([`coerce_typed_value`]).
use std::borrow::Borrow;
use std::collections::HashSet;

use orq_api_workflows_1::api_pkg::workflows::expressions::{ExpressionPathKey, ExpressionRoot, TemplateReference};
use orq_api_workflows_2::api_pkg::workflows::types::{
    WORKFLOW_LIMITS, WorkflowInputDecl, WorkflowInputError, WorkflowInputType, WorkflowNode, WorkflowNodeOf, WorkflowOutputDecl,
    WorkflowOutputType, WorkflowProblem, WorkflowProblemSeverity,
};
use orq_config_3::config_pkg::TriggerManualConfig;
use indexmap::{IndexMap, IndexSet};
use rt::json::{self, Map, Value};
use rt::{num, re, str16};

use super::graph::EdgeLike;

/// The type and allowed values of a typed value: an input (§4.1) or an agent output (§5.1). An input's or an output's declaration
/// converts into it: `coerce_typed_value(&decl, value)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkflowTypedValueSpec<'a> {
    pub r#type: WorkflowOutputType,
    pub values: Option<&'a [String]>,
}
impl WorkflowTypedValueSpec<'_> {
    /// A type with no `values`.
    pub const fn of(r#type: WorkflowOutputType) -> Self {
        Self { r#type, values: None }
    }
}
impl<'a> From<&'a WorkflowInputDecl> for WorkflowTypedValueSpec<'a> {
    fn from(decl: &'a WorkflowInputDecl) -> Self {
        let r#type = match decl.r#type {
            WorkflowInputType::String => WorkflowOutputType::String,
            WorkflowInputType::Number => WorkflowOutputType::Number,
            WorkflowInputType::Boolean => WorkflowOutputType::Boolean,
            WorkflowInputType::Enum => WorkflowOutputType::Enum,
            WorkflowInputType::Unknown(name) => WorkflowOutputType::Unknown(name),
        };
        Self { r#type, values: decl.values.as_deref() }
    }
}
impl<'a> From<&'a WorkflowOutputDecl> for WorkflowTypedValueSpec<'a> {
    fn from(decl: &'a WorkflowOutputDecl) -> Self {
        Self { r#type: decl.r#type, values: decl.values.as_deref() }
    }
}

/// `Ok`: the value to store. `Err`: what was expected, as the end of "input `x` …".
pub type WorkflowCoercion = Result<Value, String>;

/// "must be one of: a, b": the values listed, at most 20.
fn one_of(values: Option<&[String]>) -> String {
    let list = values.unwrap_or_default();
    if list.is_empty() {
        return "has no allowed values (declare its values)".into();
    }
    let more = if list.len() > 20 { format!(", … ({} more)", list.len() - 20) } else { String::new() };
    format!("must be one of: {}{more}", first(list, 20).join(", "))
}

/// `list.slice(0, count)`.
fn first<T>(list: &[T], count: usize) -> &[T] {
    &list[..list.len().min(count)]
}

/// What a type expects, as the end of "input `x` …".
pub fn typed_value_expectation<'a>(spec: impl Into<WorkflowTypedValueSpec<'a>>) -> String {
    let spec = spec.into();
    match spec.r#type {
        WorkflowOutputType::String => "must be text".into(),
        WorkflowOutputType::Number => "must be a number".into(),
        WorkflowOutputType::Boolean => "must be true or false".into(),
        WorkflowOutputType::Enum => one_of(spec.values),
        WorkflowOutputType::Json => "must be JSON".into(),
        // Only in a run's frozen definition.
        WorkflowOutputType::Unknown(_) => "undefined".into(),
    }
}

/// One value against its type: the value to store, or what was expected. Only a plain decimal numeral (surrounding whitespace
/// ignored: "42", " -1.5 ") for a number and "true" / "false" for a boolean are coerced; an enum value must be one of `values`
/// exactly; `json` takes any JSON value. (An absent value, TS's `undefined`, is the caller's to refuse.) A type this build does not
/// know, in a frozen definition, is the `TypeError` every TS caller ends with.
pub fn coerce_typed_value<'a>(spec: impl Into<WorkflowTypedValueSpec<'a>>, raw: &Value) -> rt::Result<WorkflowCoercion> {
    let spec = spec.into();
    if let WorkflowOutputType::Unknown(_) = spec.r#type {
        return Err(rt::Error::type_error("Cannot read properties of undefined (reading 'ok')"));
    }
    let stored = match (spec.r#type, raw) {
        (WorkflowOutputType::String, Value::String(_)) | (WorkflowOutputType::Boolean, Value::Bool(_)) | (WorkflowOutputType::Json, _) => {
            Some(raw.clone())
        }
        (WorkflowOutputType::Number, Value::Number(_)) => is_finite_number(raw).then(|| raw.clone()),
        (WorkflowOutputType::Number, Value::String(text)) => {
            // A plain decimal numeral: an optional leading `-`, digits, an optional `.` and fraction digits; no `+`, no leading or
            // trailing `.`, no exponent, no hex / binary / octal, no Infinity.
            let text = str16::trim(text);
            Some(text).filter(|text| re!(r"^-?\d+(?:\.\d+)?$").test(text)).map(num::number).filter(|value| value.is_finite()).map(json::number)
        }
        (WorkflowOutputType::Boolean, Value::String(text)) => match text.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            _ => None,
        },
        (WorkflowOutputType::Enum, Value::String(text)) => spec.values.is_some_and(|values| values.contains(text)).then(|| raw.clone()),
        _ => None,
    };
    Ok(stored.ok_or_else(|| typed_value_expectation(spec)))
}

fn is_finite_number(value: &Value) -> bool {
    json::num(value).is_some_and(f64::is_finite)
}

/// A value quoted in an error, short.
pub fn describe_typed_value(raw: &Value) -> String {
    match raw {
        Value::Array(_) => "a list".into(),
        Value::Object(_) => "an object".into(),
        Value::String(text) => match str16::char_code_at(text, 39) {
            // The cut splits a pair: `JSON.stringify` writes the half left over as an escape, which no `str` can hold.
            Some(half @ 0xD800..=0xDBFF) => {
                let quoted = json::quote(&str16::slice(text, 0, 39));
                format!("{}\\u{half:04x}…\"", quoted.strip_suffix('"').unwrap_or(&quoted))
            }
            _ => json::quote(&shortened(text)),
        },
        Value::Null | Value::Bool(_) | Value::Number(_) => json::string(raw),
    }
}

/// At most 40 UTF-16 units, then "…".
fn shortened(text: &str) -> String {
    if str16::len(text) > 40 { format!("{}…", str16::slice(text, 0, 40)) } else { text.to_owned() }
}

/// The declared inputs when there are any; `None` for none (any JSON input, as before inputs existed).
pub fn declared_inputs(inputs: Option<&[WorkflowInputDecl]>) -> Option<&[WorkflowInputDecl]> {
    inputs.filter(|inputs| !inputs.is_empty())
}

/// The manual trigger of a workflow's `nodes` whose inputs a run is checked against: `trigger_node_id` when it names a manual
/// trigger, else (no id given) the first enabled one, the one a run without a named trigger starts from.
pub fn manual_trigger_for<'a>(nodes: &'a [WorkflowNode], trigger_node_id: Option<&str>) -> Option<WorkflowNodeOf<'a, TriggerManualConfig>> {
    if let Some(id) = trigger_node_id {
        return nodes.iter().find(|node| node.id == id)?.as_node_of::<TriggerManualConfig>();
    }
    nodes.iter().filter(|node| node.disabled != Some(true)).find_map(WorkflowNode::as_node_of::<TriggerManualConfig>)
}

/// The declared inputs a run of the workflow with these `nodes` is checked against (see [`manual_trigger_for`]); `None` for none.
pub fn workflow_run_inputs<'a>(nodes: &'a [WorkflowNode], trigger_node_id: Option<&str>) -> Option<&'a [WorkflowInputDecl]> {
    declared_inputs(manual_trigger_for(nodes, trigger_node_id)?.config.inputs.as_deref())
}

/// The options of [`validate_workflow_input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValidateWorkflowInputOptions {
    /// `Some(false)` for a test run or "Test one block" (§7.5): defaults still apply, but a required input that is missing is not
    /// an error. Default true.
    pub require_all: Option<bool>,
}

/// The answer of [`validate_workflow_input`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkflowInputCheck {
    /// The validated input with its defaults (declared order); the raw input itself when nothing is declared or it is not an object.
    /// `None` only for an absent input with nothing declared.
    pub value: Option<Value>,
    /// Every problem, in declared order, then the unknown keys. Empty = the input is good.
    pub errors: Vec<WorkflowInputError>,
}

/// At most this many unknown keys are named one by one; the rest are counted.
const MAX_UNKNOWN_NAMED: usize = 10;

/// A run's input against its trigger's declared inputs (§4.2). Without declarations the input passes through untouched. With them
/// it must be an object (`null` / absent counts as `{}`). `null` for an optional input counts as absent (its default applies);
/// for a required one it is a wrong type, like any other value that does not fit.
pub fn validate_workflow_input(
    inputs: Option<&[WorkflowInputDecl]>,
    input: Option<&Value>,
    options: ValidateWorkflowInputOptions,
) -> rt::Result<WorkflowInputCheck> {
    let Some(declared) = declared_inputs(inputs) else {
        return Ok(WorkflowInputCheck { value: input.cloned(), errors: Vec::new() });
    };
    let names: Vec<&str> = declared.iter().map(|decl| decl.name.as_str()).collect();
    let empty = Map::new();
    let raw = match input {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(raw)) => raw,
        Some(other) => {
            let example = first(&names, 3).iter().map(|name| format!("\"{name}\": …")).collect::<Vec<_>>().join(", ");
            let got = describe_typed_value(other);
            let message = format!("The input must be a JSON object of named inputs, e.g. {{{example}}} (got {got})");
            return Ok(WorkflowInputCheck { value: Some(other.clone()), errors: vec![WorkflowInputError { input: None, message }] });
        }
    };
    let require_all = options.require_all != Some(false);
    let mut errors: Vec<WorkflowInputError> = Vec::new();
    let mut value = Map::new();
    for decl in declared {
        let name = &decl.name;
        let required = decl.required == Some(true);
        let mut error = |message: String| errors.push(WorkflowInputError { input: Some(name.clone()), message });
        let Some(given) = raw.get(name).filter(|given| required || !given.is_null()) else {
            if let Some(default) = &decl.default {
                match coerce_typed_value(decl, default)? {
                    Ok(fallback) => {
                        value.insert(name.clone(), fallback);
                    }
                    Err(expected) => error(format!("input `{name}`'s default {expected}: fix the trigger's default")),
                }
            } else if required && require_all {
                error(format!("input `{name}` is required: {}", required_hint(decl)));
            }
            continue;
        };
        if required && require_all && given.as_str() == Some("") {
            error(format!("input `{name}` is required: it cannot be empty"));
            continue;
        }
        match coerce_typed_value(decl, given)? {
            Ok(coerced) => {
                value.insert(name.clone(), coerced);
            }
            Err(expected) => error(format!("input `{name}` {expected} (got {})", describe_typed_value(given))),
        }
    }
    let known: HashSet<&str> = names.iter().copied().collect();
    let unknown: Vec<&str> = json::keys(raw).into_iter().filter(|key| !known.contains(key)).collect();
    for &key in first(&unknown, MAX_UNKNOWN_NAMED) {
        let shown = shortened(key);
        let near = names.iter().find(|name| name.to_lowercase() == key.to_lowercase());
        let message = match near {
            Some(near) => format!("unknown input `{shown}`: did you mean `{near}`?"),
            None => format!("unknown input `{shown}`: remove it (this workflow takes {})", names.join(", ")),
        };
        errors.push(WorkflowInputError { input: Some(key.to_owned()), message });
    }
    if unknown.len() > MAX_UNKNOWN_NAMED {
        let more = unknown.len() - MAX_UNKNOWN_NAMED;
        let message = format!("{more} more unknown inputs: this workflow takes only {}", names.join(", "));
        errors.push(WorkflowInputError { input: None, message });
    }
    Ok(WorkflowInputCheck { value: Some(Value::Object(value)), errors })
}

fn required_hint(decl: &WorkflowInputDecl) -> String {
    match decl.r#type {
        WorkflowInputType::String => "pass some text".into(),
        WorkflowInputType::Number => "pass a number".into(),
        WorkflowInputType::Boolean => "pass true or false".into(),
        WorkflowInputType::Enum => {
            let values = first(decl.values.as_deref().unwrap_or_default(), 20).join(", ");
            format!("pass one of: {}", if values.is_empty() { "(no values declared)" } else { &values })
        }
        WorkflowInputType::Unknown(_) => typed_value_expectation(decl),
    }
}

/// The errors as one sentence for a refusal's message ("…; …"), at most `max` (default 10) named.
pub fn workflow_input_errors_text(errors: &[WorkflowInputError], max: Option<usize>) -> String {
    let max = max.unwrap_or(10);
    let shown = first(errors, max).iter().map(|error| error.message.as_str()).collect::<Vec<_>>().join("; ");
    let more = if errors.len() > max { format!("; … ({} more)", errors.len() - max) } else { String::new() };
    format!("{shown}{more}")
}

// Declaration rules (validate_workflow)

/// Whether a declared default fits its input: the exact JSON type (no coercion), an enum's among its values.
fn default_fits(decl: &WorkflowInputDecl, value: &Value) -> bool {
    match decl.r#type {
        WorkflowInputType::String => value.is_string(),
        WorkflowInputType::Number => is_finite_number(value),
        WorkflowInputType::Boolean => value.is_boolean(),
        WorkflowInputType::Enum => {
            value.as_str().is_some_and(|value| decl.values.iter().flatten().any(|allowed| allowed == value))
        }
        WorkflowInputType::Unknown(_) => false,
    }
}

/// A manual trigger's `inputs` against the rules the schema does not hold (§4.1): ≤ 30 inputs, unique names, an enum's 1–50 unique
/// non-empty values, a default that fits, a description of at most 300 characters, `multiline` only on text.
pub fn input_declaration_problems(node: WorkflowNodeOf<'_, TriggerManualConfig>) -> Vec<WorkflowProblem> {
    let Some(inputs) = declared_inputs(node.config.inputs.as_deref()) else { return Vec::new() };
    let mut problems: Vec<WorkflowProblem> = Vec::new();
    let mut problem = |severity: WorkflowProblemSeverity, code: &str, message: String, field: String| {
        problems.push(WorkflowProblem {
            node_id: Some(node.id.clone()),
            field: Some(field),
            ..WorkflowProblem::new(severity, code, format!("{}: {message}", node.name))
        });
    };
    const ERROR: WorkflowProblemSeverity = WorkflowProblemSeverity::Error;
    if inputs.len() > WORKFLOW_LIMITS.max_inputs {
        let message = format!("at most {} inputs (it has {})", WORKFLOW_LIMITS.max_inputs, inputs.len());
        problem(ERROR, "too_many_inputs", message, "config.inputs".into());
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let (min, max) = (WORKFLOW_LIMITS.enum_values.min, WORKFLOW_LIMITS.enum_values.max);
    for (index, decl) in inputs.iter().enumerate() {
        let at = |key: &str| format!("config.inputs.{index}.{key}");
        let name = format!("input `{}`", decl.name);
        if !seen.insert(&decl.name) {
            problem(ERROR, "duplicate_input", format!("two inputs are named \"{}\" — names must be unique", decl.name), at("name"));
        }
        if decl.r#type == WorkflowInputType::Enum {
            let values = decl.values.as_deref().unwrap_or_default();
            if values.len() < min || values.len() > max {
                let message = format!("{name} needs {min}–{max} values to choose from (it has {})", values.len());
                problem(ERROR, "input_values", message, at("values"));
            }
            let mut listed: HashSet<&str> = HashSet::new();
            for (value_index, value) in values.iter().enumerate() {
                let field = at(&format!("values.{value_index}"));
                if str16::trim(value).is_empty() {
                    problem(ERROR, "input_values", format!("{name}: value {} is empty", value_index + 1), field);
                } else if listed.contains(value.as_str()) {
                    problem(ERROR, "input_values", format!("{name}: \"{}\" is listed twice", str16::slice(value, 0, 60)), field);
                }
                listed.insert(value);
            }
        } else if decl.values.is_some() {
            let message = format!("{name} is not a choice, so its values are ignored");
            problem(WorkflowProblemSeverity::Warning, "input_values_ignored", message, at("values"));
        }
        if decl.multiline == Some(true) && decl.r#type != WorkflowInputType::String {
            problem(ERROR, "input_multiline", format!("{name}: only a text input can be multi-line"), at("multiline"));
        }
        if let Some(default) = decl.default.as_ref().filter(|default| !default_fits(decl, default)) {
            let message = format!("{name}: the default {} (it is {})", typed_value_expectation(decl), describe_typed_value(default));
            problem(ERROR, "input_default", message, at("default"));
        }
        let limit = WORKFLOW_LIMITS.input_description_chars;
        if decl.description.as_deref().is_some_and(|description| str16::len(description) > limit) {
            let message = format!("{name}: the description is longer than {limit} characters");
            problem(ERROR, "input_description_too_long", message, at("description"));
        }
    }
    problems
}

/// An input a reference reads and no manual trigger declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UndeclaredInput {
    pub name: String,
    /// What is declared.
    pub declared: Vec<String>,
}

/// What [`create_undeclared_input_check`] answers: the undeclared input a reference of a block reads, if any.
pub type UndeclaredInputCheck<'a> = Box<dyn Fn(&WorkflowNode, &TemplateReference) -> Option<UndeclaredInput> + 'a>;

/// For `validate_workflow`'s reference loop: the input name a reference reads that no manual trigger declares
/// (`{{ trigger.input.x }}`, `{{ nodes.<Manual>.output.input.x }}`, and `{{ input.input.x }}` in a block wired straight from the
/// trigger), with what is declared; `None` when it reads a declared input, something else, or no manual trigger declares inputs
/// (any input is fine then). `nodes` and `edges` may be lists of values or of references.
pub fn create_undeclared_input_check<'a, N: Borrow<WorkflowNode>, E: EdgeLike>(nodes: &'a [N], edges: &'a [E]) -> UndeclaredInputCheck<'a> {
    let mut by_id: IndexMap<&str, Vec<&str>> = IndexMap::new();
    let mut by_name: IndexMap<&str, Vec<&str>> = IndexMap::new();
    let mut all: IndexSet<&str> = IndexSet::new();
    for node in nodes {
        let node: &WorkflowNode = node.borrow();
        let Some(config) = node.config_of::<TriggerManualConfig>() else { continue };
        let Some(inputs) = declared_inputs(config.inputs.as_deref()) else { continue };
        let names: Vec<&str> = inputs.iter().map(|decl| decl.name.as_str()).collect();
        all.extend(&names);
        by_id.insert(&node.id, names.clone());
        by_name.insert(&node.name, names);
    }
    if by_id.is_empty() {
        return Box::new(|_, _| None);
    }
    let all: Vec<&str> = all.into_iter().collect();
    fn verdict(name: Option<&str>, declared: &[&str]) -> Option<UndeclaredInput> {
        let name = name.filter(|name| !declared.contains(name))?;
        Some(UndeclaredInput { name: name.to_owned(), declared: declared.iter().map(|&name| name.to_owned()).collect() })
    }
    Box::new(move |node, reference| {
        let key = |index: usize| reference.path.get(index).and_then(ExpressionPathKey::as_str);
        match reference.root {
            ExpressionRoot::Trigger if key(0) == Some("input") => verdict(key(1), &all),
            ExpressionRoot::Nodes => {
                let declared = by_name.get(key(0)?)?;
                if key(1) == Some("output") && key(2) == Some("input") { verdict(key(3), declared) } else { None }
            }
            ExpressionRoot::Input if key(0) == Some("input") => {
                let sources = edges.iter().filter(|edge| edge.target() == node.id).filter_map(|edge| by_id.get(edge.source()));
                let declared: IndexSet<&str> = sources.flatten().copied().collect();
                // A declared trigger names at least one input: none here means no such source.
                if declared.is_empty() { None } else { verdict(key(1), &declared.into_iter().collect::<Vec<_>>()) }
            }
            _ => None,
        }
    })
}

#[cfg(test)]
#[path = "inputs_test.rs"]
mod inputs_test;
