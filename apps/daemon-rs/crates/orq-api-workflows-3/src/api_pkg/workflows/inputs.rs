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

use orq_api_workflows_1::api_pkg::workflows::expressions::TemplateReference;
use orq_api_workflows_2::api_pkg::workflows::types::{
    WorkflowInputDecl, WorkflowInputError, WorkflowInputType, WorkflowNode, WorkflowNodeOf, WorkflowOutputDecl, WorkflowOutputType,
    WorkflowProblem,
};
use orq_config_3::config_pkg::TriggerManualConfig;
use rt::json::Value;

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

/// What a type expects, as the end of "input `x` …".
pub fn typed_value_expectation<'a>(spec: impl Into<WorkflowTypedValueSpec<'a>>) -> String {
    todo!()
}

/// One value against its type: the value to store, or what was expected. Only a plain decimal numeral (surrounding whitespace
/// ignored: "42", " -1.5 ") for a number and "true" / "false" for a boolean are coerced; an enum value must be one of `values`
/// exactly; `json` takes any JSON value. (An absent value, TS's `undefined`, is the caller's to refuse.)
pub fn coerce_typed_value<'a>(spec: impl Into<WorkflowTypedValueSpec<'a>>, raw: &Value) -> WorkflowCoercion {
    todo!()
}

/// A value quoted in an error, short.
pub fn describe_typed_value(raw: &Value) -> String {
    todo!()
}

/// The declared inputs when there are any; `None` for none (any JSON input, as before inputs existed).
pub fn declared_inputs(inputs: Option<&[WorkflowInputDecl]>) -> Option<&[WorkflowInputDecl]> {
    inputs.filter(|inputs| !inputs.is_empty())
}

/// The manual trigger of a workflow's `nodes` whose inputs a run is checked against: `trigger_node_id` when it names a manual
/// trigger, else (no id given) the first enabled one, the one a run without a named trigger starts from.
pub fn manual_trigger_for<'a>(nodes: &'a [WorkflowNode], trigger_node_id: Option<&str>) -> Option<WorkflowNodeOf<'a, TriggerManualConfig>> {
    todo!()
}

/// The declared inputs a run of the workflow with these `nodes` is checked against (see [`manual_trigger_for`]); `None` for none.
pub fn workflow_run_inputs<'a>(nodes: &'a [WorkflowNode], trigger_node_id: Option<&str>) -> Option<&'a [WorkflowInputDecl]> {
    todo!()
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

/// A run's input against its trigger's declared inputs (§4.2). Without declarations the input passes through untouched. With them
/// it must be an object (`null` / absent counts as `{}`). `null` for an optional input counts as absent (its default applies);
/// for a required one it is a wrong type, like any other value that does not fit.
pub fn validate_workflow_input(
    inputs: Option<&[WorkflowInputDecl]>,
    input: Option<&Value>,
    options: ValidateWorkflowInputOptions,
) -> WorkflowInputCheck {
    todo!()
}

/// The errors as one sentence for a refusal's message ("…; …"), at most `max` (default 10) named.
pub fn workflow_input_errors_text(errors: &[WorkflowInputError], max: Option<usize>) -> String {
    todo!()
}

// Declaration rules (validate_workflow)

/// A manual trigger's `inputs` against the rules the schema does not hold (§4.1): ≤ 30 inputs, unique names, an enum's 1–50 unique
/// non-empty values, a default that fits, a description of at most 300 characters, `multiline` only on text.
pub fn input_declaration_problems(node: WorkflowNodeOf<'_, TriggerManualConfig>) -> Vec<WorkflowProblem> {
    todo!()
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
    todo!()
}
