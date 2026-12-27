//! Port of packages/api/src/workflows/validate.ts
//!
//! Automated workflows, validation (spec §7.2). One function for the daemon (on every write) and the MCP (`validate_workflow`).
//! Errors block ENABLING, not saving, except schema errors, which the daemon cannot store. Warnings (a secret in a prompt,
//! untrusted trigger text in a prompt) never block. Codes are stable: clients key help text and UI on them.
//!
//! The definition is parsed piecewise (the record, then each node, then each edge), so one broken block reports its own problem
//! while every other block is still checked.
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use indexmap::IndexSet;
use orq_api_workflows_1::api_pkg::workflows::expressions::{
    ExpressionPathKey, ExpressionRoot, TemplateReference, has_template, parse_template, template_references,
};
use orq_api_workflows_2::api_pkg::workflows::fields::{TemplateField, TemplateFieldRole, node_template_fields};
use orq_api_workflows_2::api_pkg::workflows::schedule::{is_valid_time_zone, preset_to_cron, schedule_interval_problem, validate_cron};
use orq_api_workflows_2::api_pkg::workflows::types::{
    AgentBlockConfig, AgentChainEntry, AgentPrompt, GateBlockConfig, GitRepoRef, GitTriggerEvent, WORKFLOW_LIMITS,
    WORKFLOW_NODE_NAME_PATTERN, Workflow, WorkflowEdge, WorkflowGateDecider, WorkflowLimitRange, WorkflowNode, WorkflowNodeConfig,
    WorkflowNodeType, WorkflowOutputType, WorkflowProblem, WorkflowProblemSeverity, is_trigger_type,
};
use orq_api_workflows_3::api_pkg::workflows::block_types::UNSET_SUBWORKFLOW_ID;
use orq_api_workflows_3::api_pkg::workflows::graph::{
    GraphLike, GraphView, accepts_input, agent_outcome_ids, find_cycles, gate_choice_ids, is_loop_edge, loop_reset_set, output_handles,
    reachable_from_triggers, upstream_of, without_loop_edges,
};
use orq_api_workflows_3::api_pkg::workflows::inputs::{create_undeclared_input_check, input_declaration_problems};
use orq_config_3::config_pkg::workflows::{
    AgentSessionMode, WORKFLOW_EDGE_SCHEMA, WORKFLOW_NODE_SCHEMA, WORKFLOW_RECORD_SCHEMA, WaitConfig, WorkflowGateTimeoutThen,
};
use rt::json::{self, Value};
use rt::{num, re, str16};
use zod::ZodIssue;

use super::outcomes::{pass_through_handle, pinned_outcome_problem};

/// One chat agent of a [`WorkflowAgentCatalog`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowAgentCatalogEntry {
    /// Registry refId (claude, codex, grok, opencode).
    pub id: String,
    /// `Some(false)` when the agent is known but not usable on this host (not installed).
    pub enabled: Option<bool>,
    /// The model slugs the provider lists; `None` (or empty) when that catalogue is not loaded yet (a provider still being
    /// probed): a model is then only warned about.
    pub models: Option<Vec<String>>,
}

/// The host's agent catalogue, for the agent blocks' chains: every chat agent the registry knows and the model slugs its provider
/// lists. Built through `to_workflow_agent_catalog` (`agent_catalog`), so every caller judges a chain alike. Given only once the
/// registry could be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkflowAgentCatalog {
    pub agents: Vec<WorkflowAgentCatalogEntry>,
}

/// The options of [`validate_workflow`]: what the host knows. An absent list is not checked against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ValidateWorkflowOptions {
    /// The host's agent catalogue: a chain entry naming an agent it does not know is an error (`unknown_agent`); a model its loaded
    /// catalogue does not list an error (`unknown_model`), a warning while that catalogue is empty or unknown. Without it nothing
    /// is checked. Shared: one reading serves many validations.
    pub catalog: Option<Rc<WorkflowAgentCatalog>>,
    /// Secret names visible to this workflow (global + its own); unknown `secrets.X` warns only when given.
    pub secret_names: Option<Vec<String>>,
    /// Saved prompt ids; an unknown one warns only when given.
    pub saved_prompt_ids: Option<Vec<String>>,
    /// Agent Profile ids (spec 2026-10-18 §5.5); an agent block naming one not among them warns (`unknown_profile`: its runs would
    /// fail), only when given.
    pub session_profile_ids: Option<Vec<String>>,
    /// Workflow ids; an unknown sub-workflow warns only when given.
    pub known_workflow_ids: Option<Vec<String>>,
    /// A save (or a check of one): an "every N" schedule preset whose N does not divide the hour (day) is an ERROR. Without it (a
    /// stored definition being run or summarised) only a warning, so a workflow saved before the rule keeps running.
    pub strict_schedule_intervals: Option<bool>,
}

/// The answer of [`validate_workflow`].
#[derive(Clone, Debug, PartialEq)]
pub struct ValidateWorkflowResult {
    /// The parsed definition (defaults applied) when it passes the schema, else `None`.
    pub workflow: Option<Workflow>,
    pub problems: Vec<WorkflowProblem>,
}

/// True when any problem is an error (enabling is refused).
pub fn has_workflow_errors(problems: &[WorkflowProblem]) -> bool {
    problems.iter().any(|problem| problem.severity == WorkflowProblemSeverity::Error)
}

fn error(code: &str, message: impl Into<String>) -> WorkflowProblem {
    WorkflowProblem::new(WorkflowProblemSeverity::Error, code, message)
}
fn warning(code: &str, message: impl Into<String>) -> WorkflowProblem {
    WorkflowProblem::new(WorkflowProblemSeverity::Warning, code, message)
}
fn info(code: &str, message: impl Into<String>) -> WorkflowProblem {
    WorkflowProblem::new(WorkflowProblemSeverity::Info, code, message)
}

/// Where a problem is.
trait Place {
    fn node<'a>(self, id: impl Into<Option<&'a str>>) -> Self;
    fn edge<'a>(self, id: impl Into<Option<&'a str>>) -> Self;
    fn field(self, field: impl Into<String>) -> Self;
}
impl Place for WorkflowProblem {
    fn node<'a>(self, id: impl Into<Option<&'a str>>) -> Self {
        Self { node_id: id.into().map(str::to_owned), ..self }
    }
    fn edge<'a>(self, id: impl Into<Option<&'a str>>) -> Self {
        Self { edge_id: id.into().map(str::to_owned), ..self }
    }
    fn field(self, field: impl Into<String>) -> Self {
        Self { field: Some(field.into()), ..self }
    }
}

fn issue_text(issue: &ZodIssue) -> String {
    if issue.path.is_empty() { issue.message.clone() } else { format!("{}: {}", issue.path_join("."), issue.message) }
}

/// Untrusted parts of a git event (attacker-controlled text, §6.2).
const UNTRUSTED_TRIGGER_PATHS: &[&[&str]] = &[&["pr", "title"], &["pr", "body"], &["release", "body"]];

/// Whether one path is a prefix of the other.
fn overlaps_untrusted(path: &[ExpressionPathKey]) -> bool {
    UNTRUSTED_TRIGGER_PATHS.iter().any(|untrusted| untrusted.iter().zip(path).all(|(untrusted, key)| key.as_str() == Some(untrusted)))
}

/// UTF-8 bytes of a value as JSON; `None` when it cannot be written as JSON.
fn size_of(value: &Value) -> Option<usize> {
    json::try_stringify(value, "").ok().map(|text| text.len())
}

/// The edges a depth-first walk (from the triggers, then every other block, in definition order) finds pointing back to a block
/// still on its path: in a cycle, the connection that goes "back".
fn forward_back_edges<'a>(nodes: &'a [WorkflowNode], edges: &'a [WorkflowEdge]) -> Vec<&'a WorkflowEdge> {
    #[derive(PartialEq)]
    enum State {
        Open,
        Done,
    }
    let mut outs: HashMap<&str, Vec<&WorkflowEdge>> = nodes.iter().map(|node| (node.id.as_str(), Vec::new())).collect();
    for edge in edges {
        if outs.contains_key(edge.target.as_str())
            && let Some(list) = outs.get_mut(edge.source.as_str())
        {
            list.push(edge);
        }
    }
    let mut state: HashMap<&str, State> = HashMap::new();
    let mut back = Vec::new();
    let (triggers, others): (Vec<_>, Vec<_>) = nodes.iter().partition(|node| is_trigger_type(node.node_type()));
    for root in triggers.into_iter().chain(others) {
        if state.contains_key(root.id.as_str()) {
            continue;
        }
        // Iterative: no recursion depth limit on hostile input.
        let mut stack: Vec<(&str, usize)> = vec![(&root.id, 0)];
        state.insert(&root.id, State::Open);
        while let Some(&mut (id, ref mut next)) = stack.last_mut() {
            let Some(edge) = outs.get(id).and_then(|list| list.get(*next)).copied() else {
                state.insert(id, State::Done);
                stack.pop();
                continue;
            };
            *next += 1;
            match state.get(edge.target.as_str()) {
                Some(State::Open) => back.push(edge),
                Some(State::Done) => {}
                None => {
                    state.insert(&edge.target, State::Open);
                    stack.push((&edge.target, 0));
                }
            }
        }
    }
    back
}

type NodesById<'a> = HashMap<&'a str, &'a WorkflowNode>;

/// A block's name, else the id.
fn label<'a>(by_id: &NodesById<'a>, id: &'a str) -> &'a str {
    by_id.get(id).map_or(id, |node| &node.name)
}

fn has_untrusted_git_trigger(node: &WorkflowNode) -> bool {
    matches!(&node.config, WorkflowNodeConfig::TriggerGit(config)
        if matches!(config.event, GitTriggerEvent::PullRequest { .. } | GitTriggerEvent::Release { .. }))
}

/// The definition's valid blocks and connections, as the per-block checks look them up.
struct Definition<'a> {
    /// `input.id`.
    workflow_id: Option<&'a str>,
    timezone: &'a str,
    nodes: &'a [WorkflowNode],
    edges: &'a [WorkflowEdge],
    by_id: NodesById<'a>,
    by_name: HashMap<&'a str, &'a WorkflowNode>,
    upstream: RefCell<HashMap<String, Rc<IndexSet<String>>>>,
}
impl<'a> Definition<'a> {
    /// `upstream_of(graph, id)`, computed once per block.
    fn upstream(&self, id: &str) -> Rc<IndexSet<String>> {
        if let Some(set) = self.upstream.borrow().get(id) {
            return set.clone();
        }
        let set = Rc::new(upstream_of(&GraphView::new(self.nodes, self.edges), id));
        self.upstream.borrow_mut().insert(id.to_owned(), set.clone());
        set
    }

    /// A reference's path within a git event, when it reads one; `None` when it reads something else.
    fn trigger_path_of<'r>(&self, node: &WorkflowNode, reference: &'r TemplateReference) -> Option<&'r [ExpressionPathKey]> {
        let path = reference.path.as_slice();
        match reference.root {
            ExpressionRoot::Trigger => Some(path),
            ExpressionRoot::Input => {
                let mut direct = self.edges.iter().filter(|edge| edge.target == node.id);
                let untrusted = direct.any(|edge| self.by_id.get(edge.source.as_str()).is_some_and(|node| has_untrusted_git_trigger(node)));
                untrusted.then_some(path)
            }
            ExpressionRoot::Nodes => {
                let referenced = path.first().and_then(ExpressionPathKey::as_str).and_then(|name| self.by_name.get(name));
                let reads_output = path.get(1).is_none_or(|key| key.as_str() == Some("output"));
                (referenced.is_some_and(|node| has_untrusted_git_trigger(node)) && reads_output).then(|| path.get(2..).unwrap_or_default())
            }
            _ => None,
        }
    }

    /// Whether a prompt's reference includes text of a git event that others write.
    fn reads_untrusted(&self, node: &WorkflowNode, reference: &TemplateReference) -> bool {
        match self.trigger_path_of(node, reference) {
            None => false,
            // A bare `trigger` covers everything: it matters when a PR / release trigger can start this block.
            Some([]) => {
                self.upstream(&node.id).iter().any(|id| self.by_id.get(id.as_str()).is_some_and(|node| has_untrusted_git_trigger(node)))
            }
            Some(path) => overlaps_untrusted(path),
        }
    }
}

/// Validate a definition, as JSON (a stored [`Workflow`] is serialised first). Never fails: what is wrong is in `problems`.
pub fn validate_workflow(input: &Value, opts: &ValidateWorkflowOptions) -> ValidateWorkflowResult {
    let mut problems: Vec<WorkflowProblem> = Vec::new();
    let Some(record) = input.as_object() else {
        problems.push(error("schema", "A workflow must be an object"));
        return ValidateWorkflowResult { workflow: None, problems };
    };

    // Size
    let Some(bytes) = size_of(input) else {
        problems.push(error("not_json", "The workflow cannot be written as JSON"));
        return ValidateWorkflowResult { workflow: None, problems };
    };
    if bytes > WORKFLOW_LIMITS.max_definition_bytes {
        problems.push(error(
            "definition_too_large",
            format!("The definition is {} KiB; the limit is {} KiB", bytes.div_ceil(1024), WORKFLOW_LIMITS.max_definition_bytes / 1024),
        ));
    }
    // Past a hard limit nothing else is checked: the per-block and graph checks are superlinear, and a request that is refused
    // anyway must not hold the event loop.
    let list = |key: &str| record.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    let (raw_nodes, raw_edges) = (list("nodes"), list("edges"));
    if raw_nodes.len() > WORKFLOW_LIMITS.max_nodes {
        problems.push(error("too_many_nodes", format!("At most {} blocks per workflow", WORKFLOW_LIMITS.max_nodes)));
    }
    if raw_edges.len() > WORKFLOW_LIMITS.max_edges {
        problems.push(error("too_many_edges", format!("At most {} connections per workflow", WORKFLOW_LIMITS.max_edges)));
    }
    if !problems.is_empty() {
        return ValidateWorkflowResult { workflow: None, problems };
    }

    // The record, without its nodes and edges
    let top: json::Map<String, Value> = record
        .iter()
        .map(|(key, value)| {
            let value = if key == "nodes" || key == "edges" { Value::Array(Vec::new()) } else { value.clone() };
            (key.clone(), value)
        })
        .collect();
    if let Err(failed) = WORKFLOW_RECORD_SCHEMA.safe_parse(&Value::Object(top)) {
        for issue in &failed.issues {
            problems.push(error("schema", issue_text(issue)).field(issue.path_join(".")));
        }
    }
    if record.get("name").and_then(Value::as_str).is_some_and(|name| str16::len(name) > WORKFLOW_LIMITS.max_name_length) {
        problems.push(
            error("name_too_long", format!("The name is longer than {} characters", WORKFLOW_LIMITS.max_name_length)).field("name"),
        );
    }
    let workflow_id = record.get("id").and_then(Value::as_str);
    let timezone = json::get_str(input, &["settings", "timezone"]).unwrap_or("UTC");
    if !is_valid_time_zone(timezone) {
        problems.push(error("invalid_timezone", format!("Unknown time zone \"{timezone}\"")).field("settings.timezone"));
    }

    // Nodes
    if record.get("nodes").is_some_and(|nodes| !nodes.is_array()) {
        problems.push(error("schema", "nodes must be a list").field("nodes"));
    }
    let mut nodes: Vec<WorkflowNode> = Vec::new();
    let mut all_ids: HashSet<&str> = HashSet::new();
    let mut seen_names: HashSet<&str> = HashSet::new();
    for (index, raw) in raw_nodes.iter().enumerate() {
        let raw_id = raw.get("id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let raw_name = raw.get("name").and_then(Value::as_str);
        if let Some(id) = raw_id
            && !all_ids.insert(id)
        {
            problems.push(error("duplicate_node_id", format!("Two blocks share the id \"{id}\"")).node(id));
        }
        if let Some(name) = raw_name.filter(|name| !name.is_empty()) {
            if !seen_names.insert(name) {
                problems.push(
                    error("duplicate_node_name", format!("Two blocks are named \"{name}\" — names must be unique"))
                        .node(raw_id)
                        .field("name"),
                );
            }
            if !WORKFLOW_NODE_NAME_PATTERN.test(name) {
                let message = format!(
                    "\"{}\" is not a valid block name: a letter, then letters, digits or _ (at most 40)",
                    str16::slice(name, 0, 60)
                );
                problems.push(error("invalid_node_name", message).node(raw_id).field("name"));
            }
        }
        match WORKFLOW_NODE_SCHEMA.safe_parse_as::<WorkflowNode>(raw) {
            Ok(node) => nodes.push(node),
            Err(failed) => {
                let shown = raw_name.or(raw_id).map_or_else(|| format!("#{}", index + 1), str::to_owned);
                for issue in &failed.issues {
                    problems.push(
                        error("schema", format!("Block {shown}: {}", issue_text(issue))).node(raw_id).field(issue.path_join(".")),
                    );
                }
            }
        }
    }

    // Edges
    if record.get("edges").is_some_and(|edges| !edges.is_array()) {
        problems.push(error("schema", "edges must be a list").field("edges"));
    }
    let by_id: NodesById<'_> = nodes.iter().map(|node| (node.id.as_str(), node)).collect();
    let edges = read_edges(raw_edges, &all_ids, &by_id, &mut problems);

    let graph = GraphView::new(&nodes, &edges);
    // The forward graph: what every order, readiness and reachability helper reads (§7.1).
    let forward = without_loop_edges(&graph);

    // Cycles (of the forward graph) and loop edges
    let back_edges = forward_back_edges(forward.nodes(), forward.edges());
    for cycle in find_cycles(&forward) {
        let members: HashSet<&str> = cycle.iter().map(String::as_str).collect();
        let back = back_edges.iter().find(|edge| members.contains(edge.source.as_str()) && members.contains(edge.target.as_str()));
        let path = cycle.iter().chain(cycle.first()).map(|id| label(&by_id, id)).collect::<Vec<_>>().join(" → ");
        problems.push(match back {
            Some(back) => error(
                "cycle",
                format!(
                    "{} → {} goes back to an earlier block ({path}): make it a loop edge with a limit (`loop: {{ maxLoops: 1–{} }}`), or remove it",
                    label(&by_id, &back.source),
                    label(&by_id, &back.target),
                    WORKFLOW_LIMITS.loops.max
                ),
            )
            .node(back.target.as_str())
            .edge(back.id.as_str()),
            None => error(
                "cycle",
                format!(
                    "These blocks form a loop: {path} — connections run one way; to repeat steps, make the connection back to the earlier block a loop edge with a limit"
                ),
            )
            .node(cycle.first().map(String::as_str)),
        });
    }
    let mut handle_edge_count: HashMap<(&str, &str), usize> = HashMap::new();
    for edge in &edges {
        *handle_edge_count.entry((&edge.source, &edge.source_handle)).or_default() += 1;
    }
    let loops: Vec<&WorkflowEdge> = edges.iter().filter(|edge| is_loop_edge(*edge)).collect();
    for edge in &loops {
        let (source, target) = (label(&by_id, &edge.source), label(&by_id, &edge.target));
        let place = |problem: WorkflowProblem| problem.edge(edge.id.as_str()).node(edge.source.as_str());
        if !upstream_of(&forward, &edge.source).contains(&edge.target) {
            problems.push(place(error(
                "loop_not_ancestor",
                format!("{source} → {target}: a loop edge goes back to a block that runs before its source, and {target} does not"),
            )));
        }
        if handle_edge_count.get(&(edge.source.as_str(), edge.source_handle.as_str())).is_some_and(|count| *count > 1) {
            problems.push(place(error(
                "loop_handle_shared",
                format!(
                    "{source}: its \"{}\" output has a loop edge, so it can carry no other connection (a block there would be reset at once)",
                    edge.source_handle
                ),
            )));
        }
        // A disabled block passes through on its first outcome / choice (§7.5): were that a loop's handle, the loop would only
        // repeat itself, and the engine never takes it.
        if let Some(node) = by_id.get(edge.source.as_str())
            && node.disabled == Some(true)
            && pass_through_handle(*node) == edge.source_handle
        {
            problems.push(place(warning(
                "loop_from_disabled",
                format!(
                    "{} is disabled and passes through on \"{}\", which has a loop edge: the loop is not taken, so this path ends there",
                    node.name, edge.source_handle
                ),
            )));
        }
    }
    // Two blocks in one set run again together in some loop: the later one's previous pass is then readable.
    let reset_sets: Vec<IndexSet<String>> = loops.iter().map(|edge| loop_reset_set(&forward, &edge.target)).collect();

    // Per block
    let definition = Definition {
        workflow_id,
        timezone,
        nodes: &nodes,
        edges: &edges,
        by_id,
        by_name: nodes.iter().map(|node| (node.name.as_str(), node)).collect(),
        upstream: RefCell::default(),
    };
    let has_trigger = nodes.iter().any(|node| is_trigger_type(node.node_type()));
    let reachable = reachable_from_triggers(&graph);
    let undeclared_input = create_undeclared_input_check(&nodes, &edges);

    for node in &nodes {
        // Templates: syntax, references, secrets, untrusted text.
        for field in node_template_fields(node) {
            if !field.value.contains("{{") {
                continue;
            }
            let place = |problem: WorkflowProblem| problem.node(node.id.as_str()).field(field.field.as_str());
            for failed in parse_template(&field.value).errors {
                problems.push(place(error("template_syntax", format!("{}: {}", node.name, failed.message))));
            }
            let mut secrets = SecretsSeen::default();
            let mut untrusted_warned = false;
            for reference in template_references(&field.value) {
                let source = &reference.source;
                if let Some(undeclared) = undeclared_input(node, &reference) {
                    problems.push(place(warning(
                        "undeclared_input",
                        format!(
                            "{}: {{{{ {source} }}}} reads the input \"{}\", which the manual trigger does not declare (it declares {}) — declare it, or the value is always empty",
                            node.name,
                            str16::slice(&undeclared.name, 0, 60),
                            undeclared.declared.join(", ")
                        ),
                    )));
                }
                let key = reference.path.first();
                match reference.root {
                    ExpressionRoot::Nodes => {
                        let Some(name) = key.and_then(ExpressionPathKey::as_str) else {
                            problems.push(place(error(
                                "unknown_reference",
                                format!("{}: {{{{ {source} }}}} must name a block, e.g. nodes.Fetch.output", node.name),
                            )));
                            continue;
                        };
                        match definition.by_name.get(name) {
                            None => problems.push(place(error(
                                "unknown_reference",
                                format!("{}: there is no block named \"{name}\" ({{{{ {source} }}}})", node.name),
                            ))),
                            Some(referenced) if !definition.upstream(&node.id).contains(&referenced.id) => {
                                let loops_back = reset_sets.iter().any(|set| set.contains(&node.id) && set.contains(&referenced.id));
                                problems.push(place(warning(
                                    "reference_not_upstream",
                                    if loops_back {
                                        format!(
                                            "{}: \"{name}\" runs after this block, so {{{{ {source} }}}} reads its previous loop pass and is empty on the first pass",
                                            node.name
                                        )
                                    } else {
                                        format!(
                                            "{}: \"{name}\" does not run before this block, so {{{{ {source} }}}} may be empty",
                                            node.name
                                        )
                                    },
                                )));
                            }
                            Some(_) => {}
                        }
                    }
                    ExpressionRoot::Loop => {
                        let is = |name: &str| key.and_then(ExpressionPathKey::as_str) == Some(name);
                        if key.is_some() && !is("pass") && !is("feedback") {
                            problems.push(place(error(
                                "unknown_reference",
                                format!("{}: {{{{ {source} }}}} reads nothing — loop has `pass` and `feedback`", node.name),
                            )));
                        } else if !reset_sets.iter().any(|set| set.contains(&node.id)) {
                            problems.push(place(warning(
                                "loop_outside_loop",
                                format!(
                                    "{}: no loop edge runs this block again, so {{{{ {source} }}}} is always {}",
                                    node.name,
                                    if is("pass") { "1" } else { "empty" }
                                ),
                            )));
                        } else if is("feedback") && !loops.iter().any(|edge| edge.target == node.id) {
                            problems.push(place(warning(
                                "loop_feedback_not_target",
                                format!(
                                    "{}: only the block a loop edge points back to receives feedback, so {{{{ {source} }}}} is always empty here",
                                    node.name
                                ),
                            )));
                        }
                    }
                    ExpressionRoot::Secrets => {
                        let [ExpressionPathKey::Key(name)] = reference.path.as_slice() else {
                            problems.push(place(error(
                                "secret_reference",
                                format!("{}: {{{{ {source} }}}} must name exactly one secret, e.g. secrets.API_TOKEN", node.name),
                            )));
                            continue;
                        };
                        check_secret(&mut problems, opts, node, &field, name, &mut secrets);
                    }
                    _ => {}
                }
                if field.role == TemplateFieldRole::Prompt && !untrusted_warned && definition.reads_untrusted(node, &reference) {
                    untrusted_warned = true;
                    problems.push(place(warning(
                        "untrusted_prompt_input",
                        format!(
                            "{}: pull-request and release text is written by others — a prompt that includes it can be steered by them (prompt injection)",
                            node.name
                        ),
                    )));
                }
            }
        }

        check_timeout(&mut problems, node.timeout_minutes, max_timeout_minutes_for(node), node, "timeoutMinutes", "the timeout");
        check_config(&mut problems, opts, &definition, node);

        if has_trigger && !is_trigger_type(node.node_type()) && node.node_type() != WorkflowNodeType::Note && !reachable.contains(&node.id) {
            problems.push(
                warning("unreachable", format!("{} is not connected to a trigger, so it never runs", node.name)).node(node.id.as_str()),
            );
        }
    }

    // Pinned data
    if let Some(pinned) = json::record(record.get("pinned")) {
        // `Object.entries`: a patched definition may hold integer-like ids out of JS's order.
        for (node_id, value) in json::keys(pinned).into_iter().filter_map(|id| Some((id, pinned.get(id)?))) {
            check_pinned(&mut problems, &all_ids, &definition.by_id, node_id, value);
        }
    }

    if !has_trigger {
        problems.push(info("no_trigger", "No trigger: this workflow only runs with Run now"));
    }

    ValidateWorkflowResult { workflow: WORKFLOW_RECORD_SCHEMA.safe_parse_as::<Workflow>(input).ok(), problems }
}

/// The connections that fit the schema and join two valid blocks; what is wrong with the others goes to `problems`.
fn read_edges(
    raw_edges: &[Value],
    all_ids: &HashSet<&str>,
    by_id: &NodesById<'_>,
    problems: &mut Vec<WorkflowProblem>,
) -> Vec<WorkflowEdge> {
    let mut edges: Vec<WorkflowEdge> = Vec::new();
    let mut edge_ids: HashSet<String> = HashSet::new();
    let mut edge_keys: HashSet<(String, String, String)> = HashSet::new();
    for (index, raw) in raw_edges.iter().enumerate() {
        let raw_id = raw.get("id").and_then(Value::as_str);
        let shown = raw_id.map_or_else(|| format!("#{}", index + 1), str::to_owned);
        if let Some(raw_loop) = json::record(raw.get("loop")) {
            let WorkflowLimitRange { min, max } = WORKFLOW_LIMITS.loops;
            let limit = raw_loop.get("maxLoops").and_then(Value::as_f64);
            if !limit.is_some_and(|limit| num::is_integer(limit) && limit >= min as f64 && limit <= max as f64) {
                problems.push(
                    error("loop_limit_range", format!("Connection {shown}: a loop edge's maxLoops is a whole number from {min} to {max}"))
                        .edge(raw_id)
                        .field("loop.maxLoops"),
                );
                continue;
            }
        }
        let edge = match WORKFLOW_EDGE_SCHEMA.safe_parse_as::<WorkflowEdge>(raw) {
            Ok(edge) => edge,
            Err(failed) => {
                for issue in &failed.issues {
                    problems.push(
                        error("schema", format!("Connection {shown}: {}", issue_text(issue))).edge(raw_id).field(issue.path_join(".")),
                    );
                }
                continue;
            }
        };
        let id = edge.id.as_str();
        if !edge_ids.insert(edge.id.clone()) {
            problems.push(error("duplicate_edge_id", format!("Two connections share the id \"{id}\"")).edge(id));
            continue;
        }
        let mut valid = true;
        if !all_ids.contains(edge.source.as_str()) {
            problems.push(error("edge_unknown_source", format!("A connection starts at a missing block ({})", edge.source)).edge(id));
            valid = false;
        }
        if !all_ids.contains(edge.target.as_str()) {
            problems.push(error("edge_unknown_target", format!("A connection ends at a missing block ({})", edge.target)).edge(id));
            valid = false;
        }
        let source = by_id.get(edge.source.as_str()).copied();
        let target = by_id.get(edge.target.as_str()).copied();
        if let Some(source) = source {
            let handles = output_handles(source);
            if !handles.contains(&edge.source_handle) {
                let message = if handles.is_empty() {
                    format!("{} has no outputs", source.name)
                } else if edge.source_handle == "success" && !agent_outcome_ids(source).is_empty() {
                    format!(
                        "{} declares outcomes, so it has no \"success\" output: connect from one of {}",
                        source.name,
                        handles.join(", ")
                    )
                } else {
                    format!("{} has no \"{}\" output (it has {})", source.name, edge.source_handle, handles.join(", "))
                };
                problems.push(error("edge_invalid_handle", message).edge(id).node(source.id.as_str()));
                valid = false;
            }
        }
        if let Some(target) = target
            && !accepts_input(target)
        {
            let is_trigger = is_trigger_type(target.node_type());
            let message = if is_loop_edge(&edge) && is_trigger {
                format!("A loop edge cannot go back to a trigger ({}): point it at the first block after it", target.name)
            } else {
                format!("{} takes no input ({})", target.name, if is_trigger { "a trigger starts the run" } else { "a note never runs" })
            };
            problems.push(error("edge_target_no_input", message).edge(id).node(target.id.as_str()));
            valid = false;
        }
        let (from, to) = (label(by_id, &edge.source), label(by_id, &edge.target));
        if is_loop_edge(&edge) && edge.source_handle == "error" {
            let message = format!(
                "{from} → {to}: a loop edge cannot leave the error output — loop from an outcome, a choice or an If/Switch branch, and let retry handle failures"
            );
            problems.push(error("loop_from_error", message).edge(id).node(edge.source.as_str()));
            valid = false;
        }
        if edge.source == edge.target {
            problems.push(error("edge_self_loop", format!("{from} is connected to itself")).edge(id).node(edge.source.as_str()));
            valid = false;
        }
        if !edge_keys.insert((edge.source.clone(), edge.source_handle.clone(), edge.target.clone())) {
            problems.push(error("duplicate_edge", format!("{from} → {to} ({}) is connected twice", edge.source_handle)).edge(id));
            valid = false;
        }
        if valid && source.is_some() && target.is_some() {
            edges.push(edge);
        }
    }
    edges
}

/// The secrets one template field has warned about.
#[derive(Default)]
struct SecretsSeen {
    in_prompt: bool,
    in_title: HashSet<String>,
}

/// A template's `secrets.<name>`: known, and what the field does with it.
fn check_secret(
    problems: &mut Vec<WorkflowProblem>,
    opts: &ValidateWorkflowOptions,
    node: &WorkflowNode,
    field: &TemplateField,
    name: &str,
    seen: &mut SecretsSeen,
) {
    let place = |problem: WorkflowProblem| problem.node(node.id.as_str()).field(field.field.as_str());
    if opts.secret_names.as_ref().is_some_and(|names| !names.iter().any(|known| known == name)) {
        problems.push(place(warning("unknown_secret", format!("{}: there is no secret named {name}", node.name))));
    }
    if field.role == TemplateFieldRole::Prompt && !seen.in_prompt {
        seen.in_prompt = true;
        problems.push(place(warning(
            "secret_in_prompt",
            format!("{}: this secret will be written to the agent's transcript", node.name),
        )));
    } else if field.role == TemplateFieldRole::Title && seen.in_title.insert(name.to_owned()) {
        // Nothing leaks (the daemon renders the placeholder), but the title will not show the value.
        problems.push(place(info(
            "secret_in_title",
            format!("{}: the chat title shows this secret as «secret:{name}», never its value", node.name),
        )));
    }
}

fn check_timeout(problems: &mut Vec<WorkflowProblem>, minutes: Option<f64>, max: i64, node: &WorkflowNode, field: &str, what: &str) {
    if minutes.is_some_and(|minutes| minutes > max as f64) {
        let limit = if max >= 60 && max % 60 == 0 { format!("{} h", max / 60) } else { format!("{max} min") };
        problems.push(
            error("timeout_too_long", format!("{}: {what} is at most {limit}", node.name)).node(node.id.as_str()).field(field),
        );
    }
}

/// An agent chain (an agent block's, a gate's reviewer agent's): its length and the host's catalogue.
fn check_chain(
    problems: &mut Vec<WorkflowProblem>,
    opts: &ValidateWorkflowOptions,
    node: &WorkflowNode,
    chain: &[AgentChainEntry],
    base: &str,
) {
    let place = |problem: WorkflowProblem, field: String| problem.node(node.id.as_str()).field(field);
    if chain.len() > WORKFLOW_LIMITS.max_agent_chain {
        let message = format!("{}: at most {} agents in a fallback chain", node.name, WORKFLOW_LIMITS.max_agent_chain);
        problems.push(place(error("chain_too_long", message), base.into()));
    }
    let Some(catalog) = &opts.catalog else { return };
    let known: HashMap<&str, &WorkflowAgentCatalogEntry> = catalog.agents.iter().map(|agent| (agent.id.as_str(), agent)).collect();
    for (index, entry) in chain.iter().enumerate() {
        let (agent_field, model_field) = (format!("{base}.{index}.agent"), format!("{base}.{index}.model"));
        let Some(agent) = known.get(entry.agent.as_str()) else {
            let valid: Vec<&str> = catalog.agents.iter().take(20).map(|agent| agent.id.as_str()).collect();
            let valid = if valid.is_empty() { String::new() } else { format!(" (known: {})", valid.join(", ")) };
            let message = format!("{}: \"{}\" is not a chat agent on this host{valid}", node.name, str16::slice(&entry.agent, 0, 60));
            problems.push(place(error("unknown_agent", message), agent_field));
            continue;
        };
        if agent.enabled == Some(false) {
            let message = format!("{}: {} is not available on this host right now — the chain passes over it", node.name, entry.agent);
            problems.push(place(warning("unknown_agent", message), agent_field));
        }
        let models = agent.models.as_deref().unwrap_or_default();
        if models.contains(&entry.model) {
            continue;
        }
        let model = str16::slice(&entry.model, 0, 80);
        if models.is_empty() {
            let message = format!("{}: {}'s models are not known yet — \"{model}\" could not be checked", node.name, entry.agent);
            problems.push(place(warning("unknown_model", message), model_field));
            continue;
        }
        let message = format!(
            "{}: {} has no model \"{model}\" (it has {}{})",
            node.name,
            entry.agent,
            models.iter().take(20).map(String::as_str).collect::<Vec<_>>().join(", "),
            if models.len() > 20 { ", …" } else { "" }
        );
        problems.push(place(error("unknown_model", message), model_field));
    }
}

/// An agent prompt: not empty; a saved prompt that still exists.
fn check_prompt(
    problems: &mut Vec<WorkflowProblem>,
    opts: &ValidateWorkflowOptions,
    node: &WorkflowNode,
    prompt: &AgentPrompt,
    base: &str,
) {
    match prompt {
        AgentPrompt::Text { text, .. } if str16::trim(text).is_empty() => problems.push(
            error("empty_prompt", format!("{}: the prompt is empty", node.name)).node(node.id.as_str()).field(format!("{base}.text")),
        ),
        AgentPrompt::Saved { prompt_id, .. } if opts.saved_prompt_ids.as_ref().is_some_and(|ids| !ids.contains(prompt_id)) => problems
            .push(
                warning("unknown_saved_prompt", format!("{}: the saved prompt it uses no longer exists", node.name))
                    .node(node.id.as_str())
                    .field(format!("{base}.promptId")),
            ),
        _ => {}
    }
}

/// An Agent Profile id that still exists.
fn check_profile(
    problems: &mut Vec<WorkflowProblem>,
    opts: &ValidateWorkflowOptions,
    node: &WorkflowNode,
    profile_id: Option<&String>,
    field: &str,
) {
    if let (Some(profile_id), Some(ids)) = (profile_id, &opts.session_profile_ids)
        && !ids.contains(profile_id)
    {
        let message =
            format!("{}: the Agent Profile it launches with no longer exists — its runs fail until another is picked", node.name);
        problems.push(warning("unknown_profile", message).node(node.id.as_str()).field(field));
    }
}

/// What a block's own config must hold beyond its schema.
fn check_config(problems: &mut Vec<WorkflowProblem>, opts: &ValidateWorkflowOptions, definition: &Definition<'_>, node: &WorkflowNode) {
    let name = &node.name;
    let place = |problem: WorkflowProblem, field: &str| problem.node(node.id.as_str()).field(field);
    match &node.config {
        WorkflowNodeConfig::TriggerSchedule(config) => {
            if let Some(reason) = validate_cron(&config.cron, definition.timezone) {
                problems.push(place(error("invalid_cron", format!("{name}: {reason}")), "config.cron"));
            }
            if let Some(uneven) = schedule_interval_problem(&config.preset) {
                let problem = if opts.strict_schedule_intervals == Some(true) { error } else { warning };
                problems.push(place(problem("schedule_uneven_interval", format!("{name}: {uneven}")), "config.preset"));
            }
            let cron = config.cron.split(str16::is_whitespace).filter(|field| !field.is_empty()).collect::<Vec<_>>().join(" ");
            if preset_to_cron(&config.preset).is_some_and(|derived| derived != cron) {
                let message = format!("{name}: the cron ({}) no longer matches the chosen preset; the cron is used", config.cron);
                problems.push(place(warning("schedule_preset_mismatch", message), "config.cron"));
            }
        }
        WorkflowNodeConfig::TriggerManual(_) => {
            if let Some(node) = node.as_node_of() {
                problems.extend(input_declaration_problems(node));
            }
        }
        WorkflowNodeConfig::TriggerGit(config) => {
            if let (GitTriggerEvent::Release { .. }, GitRepoRef::Url { url, .. }) = (&config.event, &config.repo)
                && !re!(r"github\.com[/:]", "i").test(url)
            {
                let message = format!("{name}: releases are read from GitHub only — use a tag event for other hosts");
                problems.push(place(warning("release_github_only", message), "config.event"));
            }
        }
        WorkflowNodeConfig::Agent(config) => {
            check_chain(problems, opts, node, &config.chain, "config.chain");
            check_prompt(problems, opts, node, &config.prompt, "config.prompt");
            check_profile(problems, opts, node, config.profile_id.as_ref(), "config.profileId");
            if let AgentSessionMode::Continue { from_node, .. } = &config.session {
                let reason = match definition.by_name.get(from_node.as_str()) {
                    None => Some(format!("there is no block named \"{from_node}\"")),
                    Some(from) if from.node_type() != WorkflowNodeType::Agent => Some(format!("\"{}\" is not an agent block", from.name)),
                    Some(from) if !definition.upstream(&node.id).contains(&from.id) => {
                        Some(format!("\"{}\" does not run before this block", from.name))
                    }
                    Some(_) => None,
                };
                if let Some(reason) = reason {
                    let message = format!("{name}: cannot continue a session — {reason}");
                    problems.push(place(error("continue_invalid", message), "config.session.fromNode"));
                }
            }
            let minutes = Some(config.max_minutes as f64);
            check_timeout(problems, minutes, WORKFLOW_LIMITS.agent_max_minutes.max, node, "config.maxMinutes", "the working time");
            check_agent_report(problems, node, config);
        }
        WorkflowNodeConfig::Code(config) => {
            if config.source.len() > WORKFLOW_LIMITS.max_code_source_bytes {
                let message = format!("{name}: the code is larger than {} KiB", WORKFLOW_LIMITS.max_code_source_bytes / 1024);
                problems.push(place(error("code_too_large", message), "config.source"));
            }
            if !re!(r"\bexport\s+default\b").test(&config.source) {
                let message = format!("{name}: the code has no `export default` function to run");
                problems.push(place(warning("code_no_default_export", message), "config.source"));
            }
            let memory = WORKFLOW_LIMITS.code_memory_mb;
            if config.memory_mb.is_some_and(|mb| mb < memory.min || mb > memory.max) {
                let message = format!("{name}: memory is {}–{} MB", memory.min, memory.max);
                problems.push(place(error("memory_out_of_range", message), "config.memoryMb"));
            }
            let max = WORKFLOW_LIMITS.process_timeout_minutes.max;
            check_timeout(problems, config.timeout_minutes, max, node, "config.timeoutMinutes", "the timeout");
        }
        WorkflowNodeConfig::Shell(config) => {
            if has_template(&config.script) {
                let message = format!(
                    "{name}: {{{{ … }}}} cannot be used inside a shell script. Add an env entry (e.g. VALUE = {{{{ input.x }}}}) and read \"$VALUE\" in the script"
                );
                problems.push(place(error("shell_template", message), "config.script"));
            }
            let max = WORKFLOW_LIMITS.process_timeout_minutes.max;
            check_timeout(problems, config.timeout_minutes, max, node, "config.timeoutMinutes", "the timeout");
        }
        WorkflowNodeConfig::Http(config) => {
            let url = str16::trim(&config.url);
            if url.is_empty() {
                problems.push(place(error("http_url_missing", format!("{name}: the URL is empty")), "config.url"));
            } else if !url.starts_with("{{") && !re!(r"^https?:\/\/", "i").test(url) {
                let message = format!("{name}: the URL must start with http:// or https://");
                problems.push(place(error("http_url_invalid", message), "config.url"));
            }
            let max = WORKFLOW_LIMITS.http_timeout_seconds.max;
            if config.timeout_seconds.is_some_and(|seconds| seconds > max as f64) {
                let message = format!("{name}: the timeout is at most {} min", max / 60);
                problems.push(place(error("timeout_too_long", message), "config.timeoutSeconds"));
            }
        }
        WorkflowNodeConfig::Wait(config) => match config {
            WaitConfig::Duration { minutes, .. } if *minutes > WORKFLOW_LIMITS.wait_max_minutes as f64 => {
                problems.push(place(error("wait_too_long", format!("{name}: a wait is at most 7 days")), "config.minutes"));
            }
            WaitConfig::Until { timezone: Some(timezone), .. } if !is_valid_time_zone(timezone) => {
                let message = format!("{name}: unknown time zone \"{timezone}\"");
                problems.push(place(error("invalid_timezone", message), "config.timezone"));
            }
            _ => {}
        },
        WorkflowNodeConfig::Gate(config) => check_gate(problems, opts, node, config),
        WorkflowNodeConfig::Workflow(config) => {
            let target = &config.workflow_id;
            if target == UNSET_SUBWORKFLOW_ID {
                problems.push(place(error("subworkflow_unset", format!("{name}: pick the workflow to run")), "config.workflowId"));
            } else if definition.workflow_id == Some(target.as_str()) {
                problems.push(place(error("subworkflow_self", format!("{name}: a workflow cannot run itself")), "config.workflowId"));
            } else if opts.known_workflow_ids.as_ref().is_some_and(|ids| !ids.contains(target)) {
                let message = format!("{name}: the workflow it runs no longer exists");
                problems.push(place(warning("unknown_workflow", message), "config.workflowId"));
            }
        }
        WorkflowNodeConfig::If(_)
        | WorkflowNodeConfig::Switch(_)
        | WorkflowNodeConfig::Merge(_)
        | WorkflowNodeConfig::Stop(_)
        | WorkflowNodeConfig::Note(_)
        | WorkflowNodeConfig::Other { .. } => {}
    }
}

/// Spec 2026-11-10 §6.1: 2–8 unique choices, a question, a bounded person phase, a valid reviewer agent. Edges leave
/// `choice:<id>` / `error` only (`output_handles`, checked with the edges).
fn check_gate(problems: &mut Vec<WorkflowProblem>, opts: &ValidateWorkflowOptions, node: &WorkflowNode, config: &GateBlockConfig) {
    let name = &node.name;
    let place = |problem: WorkflowProblem, field: &str| problem.node(node.id.as_str()).field(field);
    let WorkflowLimitRange { min, max } = WORKFLOW_LIMITS.gate_choices;
    if config.choices.len() < min || config.choices.len() > max {
        problems.push(place(error("gate_choices", format!("{name}: a gate has {min}–{max} choices")), "config.choices"));
    }
    let mut choice_ids: IndexSet<&str> = IndexSet::new();
    for (index, choice) in config.choices.iter().enumerate() {
        if !choice_ids.insert(&choice.id) {
            let message = format!("{name}: two choices share the id \"{}\"", choice.id);
            problems.push(place(error("gate_choice_duplicate", message), &format!("config.choices.{index}.id")));
        }
        if str16::trim(&choice.label).is_empty() {
            let message = format!("{name}: the choice \"{}\" has no label", choice.id);
            problems.push(place(error("gate_choice_label", message), &format!("config.choices.{index}.label")));
        } else if choice.label.chars().count() > WORKFLOW_LIMITS.label_chars {
            let message = format!("{name}: the choice \"{}\"'s label is at most {} characters", choice.id, WORKFLOW_LIMITS.label_chars);
            problems.push(place(error("label_too_long", message), &format!("config.choices.{index}.label")));
        }
    }
    if str16::trim(&config.question).is_empty() {
        problems.push(place(error("gate_question_empty", format!("{name}: the question is empty")), "config.question"));
    } else if str16::len(&config.question) > WORKFLOW_LIMITS.gate_question_chars {
        let message =
            format!("{name}: the question is at most {} characters (put the rest in details)", WORKFLOW_LIMITS.gate_question_chars);
        problems.push(place(error("gate_question_too_long", message), "config.question"));
    }
    if config.details.as_ref().is_some_and(|details| details.len() > WORKFLOW_LIMITS.gate_details_bytes) {
        let message = format!("{name}: the details are at most {} KB", WORKFLOW_LIMITS.gate_details_bytes / 1024);
        problems.push(place(error("gate_details_too_large", message), "config.details"));
    }
    if let Some(timeout) = &config.timeout {
        if timeout.minutes > WORKFLOW_LIMITS.gate_person_phase_max_minutes as f64 {
            let message = format!("{name}: a gate's timeout is at most 7 days");
            problems.push(place(error("timeout_too_long", message), "config.timeout.minutes"));
        }
        if let WorkflowGateTimeoutThen::Choice { choice, .. } = &timeout.then
            && !choice_ids.contains(choice.as_str())
        {
            let ids = choice_ids.iter().copied().collect::<Vec<_>>().join(", ");
            let message = format!(
                "{name}: the timeout takes \"{}\", which is not one of its choices ({})",
                str16::slice(choice, 0, 60),
                json::non_empty(Some(&ids)).unwrap_or("none")
            );
            problems.push(place(error("gate_timeout_choice", message), "config.timeout.then.choice"));
        }
    }
    if let WorkflowGateDecider::Agent { prompt, chain, profile_id, .. } = &config.decider {
        check_chain(problems, opts, node, chain, "config.decider.chain");
        check_prompt(problems, opts, node, prompt, "config.decider.prompt");
        check_profile(problems, opts, node, profile_id.as_ref(), "config.decider.profileId");
    }
    if let WorkflowGateDecider::Agent { max_minutes, .. } | WorkflowGateDecider::Launcher { max_minutes, .. } = &config.decider {
        let (minutes, max) = (Some(*max_minutes as f64), WORKFLOW_LIMITS.agent_max_minutes.max);
        check_timeout(problems, minutes, max, node, "config.decider.maxMinutes", "the agent's time to decide");
    }
    if let Some(first) = config.choices.first()
        && node.disabled == Some(true)
    {
        let message =
            format!("{name} is disabled: it asks nobody and takes its first choice ({})", str16::slice(&first.label, 0, 60));
        problems.push(warning("gate_disabled", message).node(node.id.as_str()));
    }
}

/// One entry of `pinned`: a known block, an outcome or a choice when the block needs one, and its size.
fn check_pinned(problems: &mut Vec<WorkflowProblem>, all_ids: &HashSet<&str>, by_id: &NodesById<'_>, node_id: &str, value: &Value) {
    let field = format!("pinned.{node_id}");
    if !all_ids.contains(node_id) {
        problems.push(warning("pinned_unknown_node", format!("Pinned data for a missing block ({node_id})")).field(field));
        return;
    }
    let place = |problem: WorkflowProblem| problem.node(node_id).field(field.as_str());
    let node = by_id.get(node_id).copied();
    let name = node.map_or(node_id, |node| &node.name);
    if let Some(problem) = node.and_then(|node| pinned_outcome_problem(node, value)) {
        problems.push(place(error("pinned_outcome_missing", format!("{name}: {problem}"))));
    }
    if let Some(node) = node.filter(|node| node.node_type() == WorkflowNodeType::Gate) {
        // A pinned gate takes the choice its pin names (§7.5): one of its own.
        let choice = value.as_object().and_then(|value| value.get("choice")).and_then(Value::as_str);
        let ids = gate_choice_ids(node);
        if !choice.is_some_and(|choice| ids.iter().any(|id| id == choice)) {
            let ids = ids.join(", ");
            let message = format!(
                "{name}: pinned data for a gate needs a \"choice\" — one of {}",
                json::non_empty(Some(&ids)).unwrap_or("its choices")
            );
            problems.push(place(error("pinned_gate_choice", message)));
        }
    }
    if size_of(value).is_none_or(|size| size > WORKFLOW_LIMITS.max_pinned_bytes) {
        let message = format!("{name}: pinned data is limited to {} KiB of JSON", WORKFLOW_LIMITS.max_pinned_bytes / 1024);
        problems.push(place(error("pinned_too_large", message)));
    }
}

/// An agent block's declared outcomes and outputs (spec 2026-11-10 §5.1): 2–12 outcomes with unique ids, at most `max_outputs`
/// outputs with unique names, enum outputs with 1–50 unique values; a disabled block with outcomes passes through on its first
/// one (§7.5), which is worth a warning.
fn check_agent_report(problems: &mut Vec<WorkflowProblem>, node: &WorkflowNode, config: &AgentBlockConfig) {
    let name = &node.name;
    let place = |problem: WorkflowProblem, field: &str| problem.node(node.id.as_str()).field(field);
    let describe_limit = WORKFLOW_LIMITS.input_description_chars;
    let too_long = |description: &Option<String>| description.as_ref().is_some_and(|text| str16::len(text) > describe_limit);
    if let Some(outcomes) = &config.outcomes {
        let WorkflowLimitRange { min, max } = WORKFLOW_LIMITS.outcomes;
        if outcomes.len() < min || outcomes.len() > max {
            let message = format!(
                "{name}: declare {min}–{max} outcomes (it has {}){}",
                outcomes.len(),
                if outcomes.len() < min { " — remove the list for a block without outcomes" } else { "" }
            );
            problems.push(place(error("outcomes_count", message), "config.outcomes"));
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for (index, outcome) in outcomes.iter().enumerate() {
            let id = &outcome.id;
            if !seen.insert(id) {
                let message = format!("{name}: two outcomes share the id \"{id}\"");
                problems.push(place(error("duplicate_outcome", message), &format!("config.outcomes.{index}.id")));
            }
            if outcome.label.as_ref().is_some_and(|label| label.chars().count() > WORKFLOW_LIMITS.label_chars) {
                let message = format!("{name}: the outcome \"{id}\"'s label is at most {} characters", WORKFLOW_LIMITS.label_chars);
                problems.push(place(error("label_too_long", message), &format!("config.outcomes.{index}.label")));
            }
            if too_long(&outcome.description) {
                let message = format!("{name}: the outcome \"{id}\"'s description is longer than {describe_limit} characters");
                problems.push(place(error("description_too_long", message), &format!("config.outcomes.{index}.description")));
            }
        }
        if let Some(first) = outcomes.first()
            && node.disabled == Some(true)
        {
            let message = format!("{name} is disabled: it passes its input on through its first outcome, \"{}\"", first.id);
            problems.push(place(warning("disabled_takes_first_outcome", message), "disabled"));
        }
    }
    if let Some(outputs) = &config.outputs {
        if outputs.len() > WORKFLOW_LIMITS.max_outputs {
            let message = format!("{name}: at most {} outputs (it has {})", WORKFLOW_LIMITS.max_outputs, outputs.len());
            problems.push(place(error("outputs_count", message), "config.outputs"));
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for (index, output) in outputs.iter().enumerate() {
            let field = format!("config.outputs.{index}");
            let (output_name, values_field) = (&output.name, format!("{field}.values"));
            if !seen.insert(output_name) {
                let message = format!("{name}: two outputs are named \"{output_name}\"");
                problems.push(place(error("duplicate_output", message), &format!("{field}.name")));
            }
            if too_long(&output.description) {
                let message = format!("{name}: the output \"{output_name}\"'s description is longer than {describe_limit} characters");
                problems.push(place(error("description_too_long", message), &format!("{field}.description")));
            }
            if output.r#type == WorkflowOutputType::Enum {
                let values = output.values.as_deref().unwrap_or_default();
                let WorkflowLimitRange { min, max } = WORKFLOW_LIMITS.enum_values;
                if values.len() < min || values.len() > max {
                    let message =
                        format!("{name}: the enum output \"{output_name}\" needs {min}–{max} values (it has {})", values.len());
                    problems.push(place(error("enum_values", message), &values_field));
                } else if values.iter().collect::<HashSet<_>>().len() != values.len() {
                    let message = format!("{name}: the enum output \"{output_name}\" lists a value twice");
                    problems.push(place(error("enum_values", message), &values_field));
                } else if values.iter().any(String::is_empty) {
                    let message = format!("{name}: the enum output \"{output_name}\" has an empty value");
                    problems.push(place(error("enum_values", message), &values_field));
                }
            } else if output.values.is_some() {
                let message = format!("{name}: \"{output_name}\" is a {} output, so its values are ignored", output.r#type.as_str());
                problems.push(place(warning("enum_values", message), &values_field));
            }
        }
    }
}

/// A block's own `timeoutMinutes` cap (§5.9).
fn max_timeout_minutes_for(node: &WorkflowNode) -> i64 {
    match node.node_type() {
        WorkflowNodeType::Agent => WORKFLOW_LIMITS.agent_max_minutes.max,
        WorkflowNodeType::Http => WORKFLOW_LIMITS.http_timeout_seconds.max / 60,
        WorkflowNodeType::Wait => WORKFLOW_LIMITS.wait_max_minutes,
        _ => WORKFLOW_LIMITS.process_timeout_minutes.max,
    }
}

#[cfg(test)]
#[path = "validate_gates_test.rs"]
mod validate_gates_test;
#[cfg(test)]
#[path = "validate_test.rs"]
mod validate_test;
