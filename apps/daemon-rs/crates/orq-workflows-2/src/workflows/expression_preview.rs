//! Port of apps/daemon/src/workflows/expression-preview.ts
//!
//! The expression preview (`POST /api/workflows/:id/expression-preview`): renders `{{ … }}` templates the way a block would, against
//! data already on record (a past run's outputs and/or the workflow's pinned outputs). Nothing runs and nothing is written.
//!
//! The context is the engine's: `nodes` holds every FINISHED block by name, `input` is the output of the block's live upstream (one
//! source as is, several as `{ [name]: output }`; in a workflow with no trigger, a starting block reads the run's input), and
//! trigger/run/project/workflow are as a run gives them. Taking a block's point of view leaves that block and everything after it out
//! of `nodes`. Pinned outputs replace recorded ones as a test run seeds them (a block that finishes on "success", never the block
//! itself).
//!
//! Secret values never leave: the context's DATA is redacted before rendering (a value `| json` or `| upper` transforms would no
//! longer match a pass over the text), while block names and the roots' own fields stay keys as the engine gives them;
//! `{{ secrets.X }}` renders as `«secret:X»`, and what is rendered (text, value, warnings, errors) is redacted once more. A render
//! stops at the byte cap.
use super::loops::state::loop_namespace;
use super::run_context::{is_finished_block_status, truncate_utf8};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    EXPRESSION_PREVIEW_LIMITS, ExpressionContext, ExpressionNodeState, ExpressionPreviewMode, ExpressionRoot, PreviewWorkflowExpressionRequest,
    PreviewWorkflowExpressionResponse, RenderOptions, RenderValueOptions, Workflow, WorkflowBlockError, WorkflowBlockStatus,
    WorkflowExpressionContextOutline, WorkflowExpressionLoopOutline, WorkflowExpressionNodeOutline, WorkflowExpressionPreviewNode,
    WorkflowExpressionPreviewResult, WorkflowExpressionPreviewRunSource, WorkflowExpressionPreviewSource, WorkflowExpressionShape,
    WorkflowExpressionWorkflowOutline, WorkflowNode, WorkflowNodeType, WorkflowRun, WorkflowRunStatus, downstream_of, is_loop_edge, is_trigger_type,
    output_handles, parse_template, render_template, render_template_value,
};
use orq_config_3::config_pkg::WorkflowProject;
use orq_root_3::workflows::sandbox::redact::{SecretRedactor, create_redactor, redact_context_value, secret_placeholder};
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::path::{basename, dirname};
use rt::{LocalBoxFuture, Result, str16};
use serde_json::json;
use std::rc::Rc;

/// Warnings (and parse errors) per template, as a block keeps them (engine.ts MAX_BLOCK_WARNINGS).
const MAX_WARNINGS: usize = 50;
/// Keys an outline lists per object.
const MAX_OUTLINE_KEYS: usize = 40;
/// The render budget in UTF-16 units: at most 3 UTF-8 bytes each, cut to the byte cap after.
const MAX_RENDER_LENGTH: usize = EXPRESSION_PREVIEW_LIMITS.max_rendered_bytes;

/// The run a preview reads, and how its whole outputs are fetched (the run may hold previews only).
#[derive(Clone)]
pub struct ExpressionPreviewRun {
    pub run: Rc<WorkflowRun>,
    /// `Requested`, `ReachedNode` or `Latest`.
    pub how: WorkflowExpressionPreviewRunSource,
    /// Why this run was taken over a newer one, for the notes.
    pub note: Option<String>,
    /// A block's whole output (its output file when the run kept a preview), by node id. `None` is JS `undefined`.
    pub output: Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<Value>>>>,
}

/// What [`preview_expressions`] reads.
#[derive(Clone)]
pub struct ExpressionPreviewInput<'a> {
    pub workflow: &'a Workflow,
    pub request: &'a PreviewWorkflowExpressionRequest,
    /// The block whose point of view is taken, or `None`.
    pub node: Option<&'a WorkflowNode>,
    pub source: Option<&'a ExpressionPreviewRun>,
    /// Resolved secret values (name → value): redacted, never returned.
    pub secrets: &'a IndexMap<String, String>,
    pub now: Date,
}

struct BlockState {
    name: String,
    status: WorkflowBlockStatus,
    handle: Option<String>,
    output: Option<Value>,
    error: Option<WorkflowBlockError>,
    /// The output is the run's inline preview of a larger one (not read whole).
    preview_only: bool,
}

fn json_type(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Array(_) => "array",
        value => json::type_of(value),
    }
}

/// A value's type in one word or two: "string", "array (3)", "object (5 keys)".
fn type_label(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Array(items)) => format!("array ({})", items.len()),
        Some(Value::Object(fields)) => format!("object ({} keys)", fields.len()),
        Some(value) => json_type(value).into(),
    }
}

/// `keys`, and `keysOmitted` when there are more than an outline lists.
fn keys_of<'a>(entries: impl ExactSizeIterator<Item = (&'a str, Option<&'a Value>)>) -> (IndexMap<String, String>, Option<usize>) {
    let count = entries.len();
    let keys = entries.take(MAX_OUTLINE_KEYS).map(|(key, item)| (key.to_owned(), type_label(item))).collect();
    (keys, (count > MAX_OUTLINE_KEYS).then(|| count - MAX_OUTLINE_KEYS))
}
fn fields_of(fields: &Map<String, Value>) -> impl ExactSizeIterator<Item = (&str, Option<&Value>)> {
    fields.iter().map(|(key, item)| (key.as_str(), Some(item)))
}

/// A value's shallow shape; `None` for a value that is not there.
fn shape_of(value: Option<&Value>) -> Option<WorkflowExpressionShape> {
    let value = value?;
    let mut shape = WorkflowExpressionShape { r#type: json_type(value).into(), ..Default::default() };
    if let Value::Object(fields) = value {
        let (keys, omitted) = keys_of(fields_of(fields));
        (shape.keys, shape.keys_omitted) = (Some(keys), omitted);
    }
    if let Value::Array(items) = value {
        shape.length = Some(items.len());
        if let Some(Value::Object(first)) = items.first() {
            shape.item_keys = Some(keys_of(fields_of(first)).0);
        }
    }
    Some(shape)
}

/// What templates read: the block names through `nodes` (`all` when one reads `nodes` itself), and the roots.
#[derive(Default)]
struct NodeReferences {
    all: bool,
    names: IndexSet<String>,
    roots: Vec<ExpressionRoot>,
    branch: bool,
}

fn node_references<S: AsRef<str>>(templates: &[S]) -> NodeReferences {
    let mut refs = NodeReferences::default();
    for template in templates {
        for segment in parse_template(template.as_ref()).segments {
            let Some(segment) = segment.as_expr() else { continue };
            if !refs.roots.contains(&segment.root) {
                refs.roots.push(segment.root);
            }
            let first = segment.path.first().and_then(|key| key.as_str());
            if segment.root == ExpressionRoot::Project && first == Some("branch") {
                refs.branch = true;
            }
            if segment.root != ExpressionRoot::Nodes {
                continue;
            }
            match first {
                Some(name) => _ = refs.names.insert(name.to_owned()),
                None => refs.all = true,
            }
        }
    }
    refs
}

/// engine.ts `handleOf`: the handle a finished block left by.
fn handle_of(state: &BlockState) -> Option<&str> {
    state.handle.as_deref().or(match state.status {
        WorkflowBlockStatus::Succeeded => Some("success"),
        WorkflowBlockStatus::Failed => Some("error"),
        _ => None,
    })
}

/// engine.ts `liveInputsOf`: the upstream blocks whose taken edge reaches `node_id`.
fn live_inputs(workflow: &Workflow, states: &IndexMap<String, BlockState>, node_id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for edge in &workflow.edges {
        if edge.target != node_id || out.contains(&edge.source) || is_loop_edge(edge) {
            continue;
        }
        let Some(state) = states.get(&edge.source) else { continue };
        if !matches!(state.status, WorkflowBlockStatus::Succeeded | WorkflowBlockStatus::Failed) {
            continue;
        }
        if handle_of(state) != Some(edge.source_handle.as_str()) {
            continue;
        }
        out.push(edge.source.clone());
    }
    out
}

/// engine.ts computeForced: in a workflow with no trigger, every block no connection reaches starts the run and reads the run's input (a
/// manual or sub-workflow run's `trigger.input`).
fn is_forced_with_run_input(workflow: &Workflow, node: &WorkflowNode) -> bool {
    let executable = workflow.nodes.iter().filter(|candidate| candidate.node_type() != WorkflowNodeType::Note);
    if node.node_type() == WorkflowNodeType::Note || executable.clone().any(|candidate| is_trigger_type(candidate.node_type())) {
        return false;
    }
    !workflow.edges.iter().any(|edge| edge.target == node.id && executable.clone().any(|candidate| candidate.id == edge.source) && !is_loop_edge(edge))
}

struct Capped {
    text: String,
    bytes: usize,
    truncated: bool,
}
fn cap_text(text: String) -> Capped {
    let bytes = text.len();
    if bytes <= EXPRESSION_PREVIEW_LIMITS.max_rendered_bytes {
        return Capped { text, bytes, truncated: false };
    }
    Capped { text: truncate_utf8(&text, EXPRESSION_PREVIEW_LIMITS.max_rendered_bytes), bytes, truncated: true }
}

/// Messages redacted and deduplicated, at most `MAX_WARNINGS`, with how many more there were.
fn cap_messages<'a>(messages: impl Iterator<Item = &'a String>, redactor: &dyn SecretRedactor, skip: &IndexSet<String>) -> (Vec<String>, Option<usize>) {
    let all: IndexSet<String> = messages.filter(|message| !skip.contains(*message)).map(|message| redactor.text(message)).collect();
    let omitted = all.len().saturating_sub(MAX_WARNINGS);
    (all.into_iter().take(MAX_WARNINGS).collect(), (omitted > 0).then_some(omitted))
}

/// A structural record (its keys are names the engine gives, not data): the values redacted, the keys kept.
fn redact_values(record: Value, redactor: &dyn SecretRedactor) -> Map<String, Value> {
    match record {
        Value::Object(fields) => fields.into_iter().map(|(key, value)| (key, redact_context_value(value, redactor))).collect(),
        _ => Map::new(),
    }
}

/// Renders the request's templates. Fails only when a whole output cannot be fetched.
pub async fn preview_expressions(input: ExpressionPreviewInput<'_>) -> Result<PreviewWorkflowExpressionResponse> {
    let ExpressionPreviewInput { workflow, request, node, source, secrets, now } = input;
    let redactor = create_redactor(secrets);
    let redactor = &*redactor;
    let refs = node_references(&request.templates);
    let mut notes: Vec<String> = Vec::new();

    // Which blocks a template here can read: never the block itself or what comes after it.
    let mut hidden: IndexSet<String> = IndexSet::new();
    if let Some(node) = node {
        hidden.insert(node.id.clone());
        hidden.extend(downstream_of(workflow, &node.id));
    }

    // Every readable block's state: its pin (`usePinned`), else what the run recorded.
    let mut states: IndexMap<String, BlockState> = IndexMap::new();
    let mut pinned_names: Vec<String> = Vec::new();
    for candidate in &workflow.nodes {
        if hidden.contains(&candidate.id) {
            continue;
        }
        let pin = workflow.pinned.as_ref().filter(|_| request.use_pinned == Some(true)).and_then(|pins| pins.get(&candidate.id));
        if let Some(pin) = pin.filter(|_| output_handles(candidate).iter().any(|handle| handle == "success")) {
            let state = BlockState {
                name: candidate.name.clone(),
                status: WorkflowBlockStatus::Succeeded,
                handle: Some("success".into()),
                output: Some(pin.clone()),
                error: None,
                preview_only: false,
            };
            states.insert(candidate.id.clone(), state);
            pinned_names.push(candidate.name.clone());
            continue;
        }
        let block = source.and_then(|source| source.run.blocks.get(&candidate.id));
        let Some(block) = block.filter(|block| is_finished_block_status(block.status)) else { continue };
        let state = BlockState {
            name: candidate.name.clone(),
            status: block.status,
            handle: block.handle.clone(),
            output: block.output.clone(),
            error: block.error.clone(),
            preview_only: block.output_truncated == Some(true),
        };
        states.insert(candidate.id.clone(), state);
    }

    // Whole outputs for what the templates read: the named blocks and the block's inputs.
    let input_ids = node.map(|node| live_inputs(workflow, &states, &node.id)).unwrap_or_default();
    if let Some(source) = source {
        for (id, state) in &mut states {
            if !state.preview_only || (!refs.all && !refs.names.contains(&state.name) && !input_ids.contains(id)) {
                continue;
            }
            state.output = (source.output)(id).await?;
            state.preview_only = false;
        }
    }

    // Redacted BEFORE rendering (a transformed value, `| json` escapes or `| upper`, would slip past a text pass), but only the data: block
    // names and the roots' own fields stay keys as the engine gives them, else a name that contains a secret value would read nothing (or
    // not be found).
    let mut nodes: IndexMap<String, ExpressionNodeState> = IndexMap::new();
    for state in states.values() {
        let entry = ExpressionNodeState {
            output: state.output.clone().map(|output| redact_context_value(output, redactor)),
            status: state.status.as_str().to_owned(),
            error: state.error.as_ref().map(|error| Value::Object(redact_values(json::to_value(error), redactor))),
        };
        nodes.insert(state.name.clone(), entry);
    }
    let run = source.map(|source| &source.run);
    // With no run, the payload a test run's trigger carries (engine.ts testNode).
    let trigger = match run {
        Some(run) => run.trigger_payload.as_ref().map_or(Value::Null, |payload| json::to_value(payload)),
        None => json!({ "kind": "manual", "input": null }),
    };

    // engine.ts inputOf: the live inputs; else, for a block a run forces with the run's input (computeForced: the starting blocks of a
    // workflow with no trigger), that input.
    let output_of = |id: &String| -> (String, Option<Value>) {
        let name = states.get(id).map(|state| state.name.clone()).unwrap_or_default();
        let output = nodes.get(&name).and_then(|entry| entry.output.clone());
        (name, output)
    };
    let mut block_input: Option<Value> = None;
    let mut input_shape: Option<WorkflowExpressionShape> = None;
    let mut root_input = false;
    match input_ids.as_slice() {
        [] => {
            let run_input = match json::get_str(&trigger, &["kind"]) {
                Some("manual" | "subworkflow") => trigger.get("input"),
                _ => None,
            };
            if let Some(run_input) = run_input.filter(|_| node.is_some_and(|node| is_forced_with_run_input(workflow, node))) {
                block_input = Some(redact_context_value(run_input.clone(), redactor));
                input_shape = shape_of(block_input.as_ref());
                root_input = true;
            }
        }
        [id] => {
            block_input = output_of(id).1;
            input_shape = shape_of(block_input.as_ref());
        }
        ids => {
            // A source with no output is a key whose value is `undefined`: listed in the shape, absent from any JSON.
            let outputs: Vec<(String, Option<Value>)> = ids.iter().map(output_of).collect();
            let (keys, keys_omitted) = keys_of(outputs.iter().map(|(name, output)| (name.as_str(), output.as_ref())));
            input_shape = Some(WorkflowExpressionShape { r#type: "object".into(), keys: Some(keys), keys_omitted, ..Default::default() });
            block_input = Some(outputs.into_iter().filter_map(|(name, output)| Some((name, output?))).collect::<Map<_, _>>().into());
        }
    }

    let own_block = node.and_then(|node| run?.blocks.get(&node.id));
    let attempt = own_block.map_or(1, |block| block.attempt.max(1));
    let project_path = run.and_then(|run| run.project_path.clone()).unwrap_or_else(|| match &workflow.project {
        WorkflowProject::Existing { project_path, .. } => project_path.clone(),
        WorkflowProject::Temp { .. } | WorkflowProject::Other(_) => String::new(),
    });
    let run_root = match run {
        Some(run) => json!({
            "id": run.id,
            "startedAt": run.started_at.as_ref().unwrap_or(&run.queued_at),
            "workflowId": run.workflow_id,
            "workflowName": run.workflow_name,
            "attempt": attempt,
        }),
        None => json!({
            "id": "preview",
            "startedAt": now.to_iso_string()?,
            "workflowId": workflow.id,
            "workflowName": workflow.name,
            "attempt": attempt,
        }),
    };
    let run_root = redact_values(run_root, redactor);
    let (project_name, workspace) =
        if project_path.is_empty() { (String::new(), String::new()) } else { (basename(&project_path), basename(&dirname(&project_path))) };
    let project_root = redact_values(json!({ "path": project_path, "name": project_name, "workspace": workspace }), redactor);
    let workflow_root = redact_values(json!({ "id": workflow.id, "name": workflow.name }), redactor);
    // engine.ts loopNamespace: the block's pass in the run read, and the feedback that pass got.
    let mut r#loop = loop_namespace(own_block);
    r#loop.feedback = r#loop.feedback.map(|feedback| redactor.text(&feedback));
    let context = ExpressionContext {
        nodes,
        input: block_input,
        trigger: Some(if trigger.is_object() { Value::Object(redact_values(trigger, redactor)) } else { trigger }),
        run: Some(Value::Object(run_root.clone())),
        project: Some(Value::Object(project_root.clone())),
        secrets: secrets.keys().map(|name| (name.clone(), secret_placeholder(name))).collect(),
        workflow: Some(Value::Object(workflow_root.clone())),
        r#loop: Some(r#loop.clone()),
    };

    let hidden_names: IndexSet<&str> = workflow.nodes.iter().filter(|n| hidden.contains(&n.id)).map(|n| n.name.as_str()).collect();
    let preview = |template: &String| -> WorkflowExpressionPreviewResult {
        let parsed = parse_template(template);
        let (errors, errors_omitted) = cap_messages(parsed.errors.iter().map(|error| &error.message), redactor, &IndexSet::new());
        let parse_warnings: IndexSet<String> = parsed.errors.iter().map(|error| format!("Template error: {}", error.message)).collect();
        let mut extra: Vec<String> = Vec::new();
        if let Some(node) = node {
            let own = &node.name;
            for name in node_references(&[template]).names {
                if !hidden_names.contains(name.as_str()) {
                    continue;
                }
                extra.push(if name == *own {
                    format!("nodes.{name} is {own} itself: a block cannot read its own output.")
                } else {
                    format!("nodes.{name} runs after {own}: it has no output yet when {own} renders this.")
                });
            }
        }
        let messages = |rendered: &[String], result: WorkflowExpressionPreviewResult| {
            let (warnings, warnings_omitted) = cap_messages(extra.iter().chain(rendered), redactor, &parse_warnings);
            WorkflowExpressionPreviewResult { warnings, warnings_omitted, errors, errors_omitted, ..result }
        };
        if request.mode == Some(ExpressionPreviewMode::Value) {
            let rendered = render_template_value(template, &context, RenderValueOptions { max_length: Some(MAX_RENDER_LENGTH) });
            let Some(value) = rendered.value else {
                return messages(&rendered.warnings, WorkflowExpressionPreviewResult { missing: Some(true), bytes: 0, ..Default::default() });
            };
            let value = redact_context_value(value, redactor);
            let capped = cap_text(json::stringify(&value));
            let mut result = WorkflowExpressionPreviewResult { value_type: Some(json_type(&value).into()), bytes: capped.bytes, ..Default::default() };
            if capped.truncated || rendered.truncated == Some(true) {
                (result.value_json, result.truncated) = (Some(capped.text), Some(true));
            } else {
                result.value = Some(value);
            }
            return messages(&rendered.warnings, result);
        }
        // The render stops at the cap: a template of many large expressions never builds a huge text.
        let rendered = render_template(template, &context, RenderOptions { max_length: Some(MAX_RENDER_LENGTH), ..Default::default() });
        let capped = cap_text(redactor.text(&rendered.text));
        let truncated = (capped.truncated || rendered.truncated == Some(true)).then_some(true);
        messages(
            &rendered.warnings,
            WorkflowExpressionPreviewResult { text: Some(capped.text), bytes: capped.bytes, truncated, ..Default::default() },
        )
    };
    let results = request.templates.iter().map(preview).collect();

    // What the context held, shallowly (redacted: keys can carry a value too).
    let mut outline_nodes: IndexMap<String, WorkflowExpressionNodeOutline> = IndexMap::new();
    for state in states.values() {
        let Some(entry) = context.nodes.get(&state.name) else { continue };
        let output = if state.preview_only {
            let note =
                format!("A large output the run kept apart: read by no template here. {{{{ nodes.{}.output | json }}}} previews it whole.", state.name);
            Some(WorkflowExpressionShape { r#type: "unknown".into(), note: Some(note), ..Default::default() })
        } else {
            shape_of(entry.output.as_ref())
        };
        let error = entry.error.as_ref().and_then(|error| {
            let message = json::get_str(error, &["message"])?;
            Some(format!("{}: {}", error.get("kind").map_or("undefined".into(), json::string), &message[..str16::byte_index(message, 300)]))
        });
        outline_nodes.insert(state.name.clone(), WorkflowExpressionNodeOutline { status: entry.status.clone(), output, error });
    }
    let mut secret_names: Vec<String> = secrets.keys().cloned().collect();
    rt::sort::sort(&mut secret_names);
    let text = |key: &str| workflow_root.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let available = WorkflowExpressionContextOutline {
        input: input_shape,
        trigger: shape_of(context.trigger.as_ref()),
        nodes: outline_nodes,
        run: run_root,
        project: project_root,
        workflow: WorkflowExpressionWorkflowOutline { id: text("id"), name: text("name") },
        secrets: secret_names,
        r#loop: Some(WorkflowExpressionLoopOutline { pass: r#loop.pass, feedback: shape_of(r#loop.feedback.map(Value::String).as_ref()) }),
    };

    match run {
        None if !pinned_names.is_empty() => notes.push(
            "No run on record was used: nodes hold only pinned outputs, and trigger reads as a test run's {kind:\"manual\", input:null}.".into(),
        ),
        None => notes.push(
            "No run of this workflow is on record: nodes is empty and trigger reads as a test run's {kind:\"manual\", input:null}. Run it (or pin outputs and pass usePinned) to preview real data.".into(),
        ),
        Some(run) if matches!(run.status, WorkflowRunStatus::Queued | WorkflowRunStatus::Running) => {
            notes.push(format!("Run {} is still running: blocks that have not finished are absent from nodes.", run.id));
        }
        Some(_) => {}
    }
    if let Some(note) = source.and_then(|source| json::non_empty(source.note.as_deref())) {
        notes.push(note.to_owned());
    }
    match node {
        Some(node) if root_input => {
            notes.push(format!("{} starts a workflow with no trigger: its input is the run's input (trigger.input).", node.name));
        }
        Some(node) if context.input.is_none() && !is_trigger_type(node.node_type()) && node.node_type() != WorkflowNodeType::Note => {
            notes.push(if is_forced_with_run_input(workflow, node) {
                format!("{} starts a workflow with no trigger: its input is the run's input (trigger.input), and this data has none.", node.name)
            } else {
                format!("{} received no input in this data: no block before it finished on the handle its edge takes.", node.name)
            });
        }
        _ => {}
    }
    if node.is_none() && refs.roots.contains(&ExpressionRoot::Input) {
        notes.push("input reads nothing without a point of view: pass node (the block this template belongs to).".into());
    }
    if refs.branch {
        notes.push("project.branch is not read here: a run reads the project's current branch when the block starts.".into());
    }
    if node.is_none_or(|node| node.node_type() == WorkflowNodeType::Agent) {
        notes.push("An agent prompt then replaces its {variables} ({project}, {branch}, …): this preview renders only {{ … }}.".into());
    }
    if refs.roots.contains(&ExpressionRoot::Secrets) {
        notes.push("{{ secrets.NAME }} renders as «secret:NAME» here; a run inserts the value.".into());
    }

    Ok(PreviewWorkflowExpressionResponse {
        results,
        node: node.map(|node| WorkflowExpressionPreviewNode { id: node.id.clone(), name: node.name.clone(), r#type: node.node_type() }),
        source: WorkflowExpressionPreviewSource {
            run: source.map_or(WorkflowExpressionPreviewRunSource::None, |source| source.how),
            run_id: run.map(|run| run.id.clone()),
            run_status: run.map(|run| run.status),
            run_test: run.map(|run| run.test),
            run_queued_at: run.map(|run| run.queued_at.clone()),
            pinned: pinned_names,
        },
        available,
        notes,
    })
}
