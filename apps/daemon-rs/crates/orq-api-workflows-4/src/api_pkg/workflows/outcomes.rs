//! Port of packages/api/src/workflows/outcomes.ts
//!
//! Automated workflows, an agent block's typed outcomes and outputs (spec 2026-11-10 §5): whether a block needs a report, how a
//! `report_step_result` call is checked against its declarations, and the handle a disabled or pinned block with outcomes takes
//! (§7.5). Pure; shared by the daemon (the engine and the tool) and the validator.
use std::borrow::Cow;

use indexmap::IndexSet;
use orq_api_workflows_2::api_pkg::workflows::types::{
    ReportWorkflowStepRequest, WORKFLOW_LIMITS, WorkflowNodeConfig, WorkflowNodeType, WorkflowOutcomeDecl, WorkflowOutputDecl,
    WorkflowOutputType,
};
use orq_api_workflows_3::api_pkg::workflows::graph::{
    NodeConfigView, NodeLike, agent_outcome_ids, choice_handle, gate_choice_ids, outcome_handle, output_handles,
};
use orq_api_workflows_3::api_pkg::workflows::inputs::{WorkflowTypedValueSpec, coerce_typed_value};
use orq_config_3::config_pkg::AgentBlockConfig;
use rt::json::{self, Value};
use rt::str16;
use serde::Serialize;
use serde::de::DeserializeOwned;

type Map = rt::json::Map<String, Value>;

/// What a block declares for its report (the agent config's `outcomes` / `outputs`). An [`AgentBlockConfig`] converts into it:
/// `report_required(&config.into())`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepReportDecl<'a> {
    pub outcomes: Option<Cow<'a, [WorkflowOutcomeDecl]>>,
    pub outputs: Option<Cow<'a, [WorkflowOutputDecl]>>,
}
impl<'a> From<&'a AgentBlockConfig> for StepReportDecl<'a> {
    fn from(config: &'a AgentBlockConfig) -> Self {
        Self { outcomes: config.outcomes.as_deref().map(Cow::Borrowed), outputs: config.outputs.as_deref().map(Cow::Borrowed) }
    }
}

/// The declarations of an agent block's config; other blocks declare none. Borrowed from a typed config, read out of a raw one.
pub fn step_report_decl<N: NodeLike + ?Sized>(node: &N) -> StepReportDecl<'_> {
    if node.node_type() != WorkflowNodeType::Agent {
        return StepReportDecl::default();
    }
    match node.config_view() {
        NodeConfigView::Typed(WorkflowNodeConfig::Agent(config)) => config.into(),
        NodeConfigView::Typed(_) => StepReportDecl::default(),
        NodeConfigView::Raw(config) => {
            StepReportDecl { outcomes: raw_decls(config, "outcomes").map(Cow::Owned), outputs: raw_decls(config, "outputs").map(Cow::Owned) }
        }
    }
}

/// The declarations under `key` of a raw config when it holds a list, as TS casts them: an odd field reads as absent. Only an entry
/// without its id, or its name and known type, is left out (`agent_outcome_ids` leaves out the same).
fn raw_decls<T: DeserializeOwned>(config: &Value, key: &str) -> Option<Vec<T>> {
    let list = config.as_object()?.get(key)?.as_array()?;
    Some(list.iter().filter_map(|decl| json::from_ref(decl).ok().or_else(|| readable_decl(decl))).collect())
}

fn readable_decl<T: DeserializeOwned>(decl: &Value) -> Option<T> {
    let (mut kept, others): (Map, Map) =
        decl.as_object()?.clone().into_iter().partition(|(key, _)| matches!(key.as_str(), "id" | "name" | "type"));
    for (key, value) in others {
        kept.insert(key.clone(), value);
        if json::from_value::<T>(Value::Object(kept.clone())).is_err() {
            json::delete(&mut kept, &key);
        }
    }
    json::from_value(Value::Object(kept)).ok()
}

/// A block that declared outcomes or outputs must report with `report_step_result` (§5.1).
pub fn report_required(decl: &StepReportDecl<'_>) -> bool {
    decl.outcomes.as_deref().is_some_and(|outcomes| !outcomes.is_empty())
        || decl.outputs.as_deref().is_some_and(|outputs| !outputs.is_empty())
}

/// An output's `required`: absent = true (unlike inputs).
pub fn output_required(output: &WorkflowOutputDecl) -> bool {
    output.required != Some(false)
}

/// "a", "a or b", "a, b or c": a list of allowed values, each in backticks.
fn one_of<S: AsRef<str>>(values: impl IntoIterator<Item = S>) -> String {
    let mut quoted: Vec<String> = values.into_iter().map(|value| format!("`{}`", value.as_ref())).collect();
    match quoted.pop() {
        None => String::new(),
        Some(last) if quoted.is_empty() => last,
        Some(last) => format!("{} or {last}", quoted.join(", ")),
    }
}

/// An output's type in words, for the protocol block and the errors: `output_type_text(&decl)`.
pub fn output_type_text<'a>(output: impl Into<WorkflowTypedValueSpec<'a>>) -> String {
    let output = output.into();
    match output.r#type {
        WorkflowOutputType::Enum => format!("one of {}", one_of(output.values.unwrap_or_default())),
        WorkflowOutputType::Json => "any JSON value".into(),
        r#type => format!("a {}", r#type.as_str()),
    }
}

/// A `report_step_result` call's arguments, as the agent sent them: any JSON. An explicit `null` and an absent key read the same.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepReportArgs {
    pub outcome: Option<Value>,
    pub summary: Option<Value>,
    pub outputs: Option<Value>,
}
impl From<&Value> for StepReportArgs {
    /// From a request body nothing has checked; anything but an object holds no arguments.
    fn from(body: &Value) -> Self {
        let read = |key: &str| body.as_object().and_then(|body| body.get(key)).cloned();
        Self { outcome: read("outcome"), summary: read("summary"), outputs: read("outputs") }
    }
}
impl From<&ReportWorkflowStepRequest> for StepReportArgs {
    fn from(request: &ReportWorkflowStepRequest) -> Self {
        Self {
            outcome: request.outcome.clone().map(Value::String),
            summary: Some(Value::String(request.summary.clone())),
            outputs: request.outputs.clone().map(Value::Object),
        }
    }
}

/// A report that passed the check.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckedStepReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// Trimmed.
    pub summary: String,
    /// Coerced, in declared order; absent when the block declares no outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outputs: Option<Map>,
}

/// `Ok`: the report to store. `Err`: every problem, each naming what is allowed.
pub type StepReportCheck = Result<CheckedStepReport, Vec<String>>;

/// Check a report against the block's declarations (§5.2): the outcome is a declared id (required when outcomes are declared,
/// refused when none are), the summary is text of at most `report_summary_chars`, every required output is present, each output
/// fits its type (with §4.2's coercion) and enum values, there is no undeclared output, and the outputs are at most
/// `report_outputs_bytes` as JSON. Every problem is listed, each naming what is allowed.
pub fn check_step_report(decl: &StepReportDecl<'_>, args: &StepReportArgs) -> rt::Result<StepReportCheck> {
    let mut problems: Vec<String> = Vec::new();
    let outcomes: Vec<&str> = decl.outcomes.iter().flat_map(|outcomes| outcomes.iter()).map(|outcome| outcome.id.as_str()).collect();
    let declared_outputs = decl.outputs.as_deref().unwrap_or_default();

    let mut outcome = None;
    let given = args.outcome.as_ref().filter(|outcome| !outcome.is_null() && outcome.as_str() != Some(""));
    if !outcomes.is_empty() {
        match given {
            None => problems.push(format!("outcome is required: one of {}.", one_of(&outcomes))),
            Some(given) => match given.as_str().filter(|given| outcomes.contains(given)) {
                Some(given) => outcome = Some(given.to_owned()),
                None => problems.push(format!(
                    "outcome {} is not one of this step's outcomes: use {}.",
                    str16::slice(&json::stringify(given), 0, 60),
                    one_of(&outcomes)
                )),
            },
        }
    } else if given.is_some() {
        problems.push("This step declares no outcomes: leave outcome out.".into());
    }

    let mut summary = String::new();
    match args.summary.as_ref().and_then(Value::as_str).filter(|summary| !str16::trim(summary).is_empty()) {
        None => problems.push("summary is required: a short text saying what you did and found.".into()),
        Some(given) => {
            let length = str16::len(given);
            if length > WORKFLOW_LIMITS.report_summary_chars {
                problems.push(format!("summary is {length} characters; at most {}.", WORKFLOW_LIMITS.report_summary_chars));
            } else {
                summary = str16::trim(given).to_owned();
            }
        }
    }

    let mut outputs = Map::new();
    let none = Value::Object(Map::new());
    let given = args.outputs.as_ref().filter(|outputs| !outputs.is_null()).unwrap_or(&none);
    if let Some(given) = given.as_object() {
        let names: IndexSet<&str> = declared_outputs.iter().map(|output| output.name.as_str()).collect();
        let unknown: Vec<&str> = json::keys(given).into_iter().filter(|key| !names.contains(key)).collect();
        if !unknown.is_empty() {
            problems.push(if names.is_empty() {
                "This step declares no outputs: leave outputs out.".into()
            } else {
                format!(
                    "Unknown output{} {}: this step's outputs are {}.",
                    if unknown.len() == 1 { "" } else { "s" },
                    one_of(unknown.iter().map(|key| str16::slice(key, 0, 40))),
                    one_of(&names)
                )
            });
        }
        for output in declared_outputs {
            let Some(value) = given.get(&output.name).filter(|value| !value.is_null()) else {
                if output_required(output) {
                    problems.push(format!("outputs.{} is required: {}.", output.name, output_type_text(output)));
                }
                continue;
            };
            // The run inputs' coercion (§4.2): numbers and booleans may come as their text.
            match coerce_typed_value(output, value)? {
                Err(_) => problems.push(format!("outputs.{} must be {}.", output.name, output_type_text(output))),
                Ok(value) => {
                    outputs.insert(output.name.clone(), value);
                }
            }
        }
        let bytes = json::stringify(&outputs).len();
        if bytes > WORKFLOW_LIMITS.report_outputs_bytes {
            problems.push(format!(
                "outputs are {} KiB as JSON; at most {} KiB. Shorten the values, or write large content to a file in the project and report its path instead.",
                bytes.div_ceil(1024),
                WORKFLOW_LIMITS.report_outputs_bytes / 1024
            ));
        }
    } else {
        problems.push(if declared_outputs.is_empty() {
            "This step declares no outputs: leave outputs out.".into()
        } else {
            format!("outputs must be an object with {}.", one_of(declared_outputs.iter().map(|output| &output.name)))
        });
    }

    if !problems.is_empty() {
        return Ok(Err(problems));
    }
    Ok(Ok(CheckedStepReport { outcome, summary, outputs: (!declared_outputs.is_empty()).then_some(outputs) }))
}

/// The handle a disabled block passes through on (§7.5): a gate takes its first choice, an agent block with outcomes its first
/// outcome; every other block `success` (a trigger's only handle).
pub fn pass_through_handle(node: &(impl NodeLike + ?Sized)) -> String {
    // A disabled gate takes its first choice (spec 2026-11-10 §7.5).
    if let Some(choice) = gate_choice_ids(node).first() {
        return choice_handle(choice);
    }
    agent_outcome_ids(node).first().map_or_else(|| "success".into(), |outcome| outcome_handle(outcome))
}

/// The string a pin holds under `key`, when it is one of `ids`.
fn declared_id<'a>(value: &'a Value, key: &str, ids: &[String]) -> Option<&'a str> {
    value.as_object()?.get(key)?.as_str().filter(|id| ids.iter().any(|declared| declared == id))
}

/// The handle a pinned output takes (§7.5): `success` for a block that has one; for an agent block with outcomes, the pin's
/// `outcome`, and for a gate its `choice` (each must be a declared id). `None` when the pin cannot stand in for the block (no
/// `success` handle, or a pin without a valid `outcome` / `choice`).
pub fn pinned_handle(node: &(impl NodeLike + ?Sized), value: &Value) -> Option<String> {
    // A pinned gate takes the choice its pin names (§7.5); a pin without a valid one is not used.
    if node.node_type() == WorkflowNodeType::Gate {
        return declared_id(value, "choice", &gate_choice_ids(node)).map(choice_handle);
    }
    let outcomes = agent_outcome_ids(node);
    if !outcomes.is_empty() {
        return declared_id(value, "outcome", &outcomes).map(outcome_handle);
    }
    output_handles(node).iter().any(|handle| handle == "success").then(|| "success".into())
}

/// Why a pin on an agent block with outcomes cannot be used, or `None` when it can.
pub fn pinned_outcome_problem(node: &(impl NodeLike + ?Sized), value: &Value) -> Option<String> {
    let outcomes = agent_outcome_ids(node);
    if outcomes.is_empty() || declared_id(value, "outcome", &outcomes).is_some() {
        return None;
    }
    Some(format!("pinned data must include \"outcome\": one of {} — it picks the handle the run takes", one_of(&outcomes)))
}

#[cfg(test)]
#[path = "outcomes_test.rs"]
mod outcomes_test;
