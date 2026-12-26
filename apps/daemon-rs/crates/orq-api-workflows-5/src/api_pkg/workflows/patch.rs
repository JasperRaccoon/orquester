//! Port of packages/api/src/workflows/patch.ts
//!
//! Automated workflows: patch operations (spec §8.2) and the create request's materialisation.
//!
//! [`apply_workflow_patch`] applies ops IN ORDER to a copy and fails with a [`WorkflowPatchError`] naming the first op that cannot
//! apply; the caller then keeps the original (the batch is atomic). It checks what one op can break (references, handles, schemas of
//! touched blocks) but not the whole workflow: the daemon runs `validate_workflow` on the result before saving.
//!
//! In this port the ops and the create request are the JSON the client sent, not `WorkflowPatchOp` / `CreateWorkflowRequest`:
//! a malformed op is refused here with a message naming what is wrong with it. A caller holding the typed form passes
//! `rt::json::to_value(&request)`.
use std::borrow::Cow;
use std::rc::Rc;

use indexmap::{IndexMap, IndexSet};
use orq_api_workflows_1::api_pkg::workflows::expressions::rewrite_node_references;
use orq_api_workflows_2::api_pkg::workflows::fields::map_node_template_fields;
use orq_api_workflows_2::api_pkg::workflows::types::{
    WORKFLOW_LIMITS, WORKFLOW_NODE_NAME_PATTERN, Workflow, WorkflowEdge, WorkflowEdgeLoop, WorkflowNode, WorkflowNodeConfig,
    WorkflowNodeType, WorkflowProject, WorkflowSettings,
};
use orq_api_workflows_3::api_pkg::workflows::block_types::{default_node_config, default_node_name};
use orq_api_workflows_3::api_pkg::workflows::graph::{accepts_input, output_handles};
use orq_config_3::config_pkg::workflows::{
    AgentSessionMode, WORKFLOW_EDGE_LOOP_SCHEMA, WORKFLOW_NODE_SCHEMA, WORKFLOW_NODE_TYPES, WORKFLOW_PROJECT_SCHEMA, WORKFLOW_RECORD_SCHEMA,
    WORKFLOW_SETTINGS_SCHEMA,
};
use rt::date::Date;
use rt::json::{self, Map, Value};
use rt::{ErrorClass, str16};
use serde_json::json;
use zod::{PathSegment, ZodError};

use super::layout::{AutoLayoutOptions, LayoutPoint, auto_layout, place_new_nodes};

/// An op (or an item of a create request) that cannot apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowPatchError {
    /// 0-based index of the op that failed (for a create: nodes first, then edges).
    pub op_index: usize,
    pub message: String,
}
impl WorkflowPatchError {
    /// `new WorkflowPatchError(opIndex, message)`.
    pub fn new(op_index: usize, message: impl Into<String>) -> Self {
        Self { op_index, message: message.into() }
    }
}
impl ErrorClass for WorkflowPatchError {
    fn name(&self) -> Cow<'static, str> {
        "WorkflowPatchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        [("opIndex".to_owned(), Value::from(self.op_index))].into_iter().collect()
    }
}

/// What a patch takes from outside.
#[derive(Clone)]
pub struct PatchEnvironment {
    pub mint_id: Rc<dyn Fn() -> String>,
    /// The clock `updated_at` / `created_at` read.
    pub now: Rc<dyn Fn() -> Date>,
}
impl PatchEnvironment {
    /// `{ mintId, now: () => … }`.
    pub fn new(mint_id: impl Fn() -> String + 'static, now: impl Fn() -> Date + 'static) -> Self {
        Self { mint_id: Rc::new(mint_id), now: Rc::new(now) }
    }
    /// `{ mintId, now: <a fixed date> }`.
    pub fn at(mint_id: impl Fn() -> String + 'static, now: Date) -> Self {
        Self::new(mint_id, move || now)
    }
}

fn now_iso(env: &PatchEnvironment) -> rt::Result<String> {
    (env.now)().to_iso_string()
}

fn first_issue(error: &ZodError) -> String {
    match error.first() {
        None => "invalid".into(),
        Some(issue) if issue.path.is_empty() => issue.message.clone(),
        Some(issue) => format!("{}: {}", issue.path_join("."), issue.message),
    }
}

/// `String(value)` of a field that may be absent.
fn text_of(value: Option<&Value>) -> String {
    value.map_or_else(|| "undefined".into(), json::string)
}

/// The non-empty text `value` is.
fn non_empty_text(value: Option<&Value>) -> Option<&str> {
    json::non_empty(value.and_then(Value::as_str))
}

/// A workflow name: 1 to `max_name_length` UTF-16 units once trimmed, else the message refusing it.
fn workflow_name(value: Option<&Value>) -> Result<String, String> {
    let name = value.and_then(Value::as_str).map_or("", str16::trim);
    if name.is_empty() || str16::len(name) > WORKFLOW_LIMITS.max_name_length {
        return Err(format!("A workflow name is 1–{} characters", WORKFLOW_LIMITS.max_name_length));
    }
    Ok(name.to_owned())
}

/// Resolve a node reference: an id first, then a name.
pub fn find_workflow_node<'a>(workflow: &'a Workflow, node_ref: &str) -> Option<&'a WorkflowNode> {
    let nodes = &workflow.nodes;
    nodes.iter().find(|node| node.id == node_ref).or_else(|| nodes.iter().find(|node| node.name == node_ref))
}

/// `throw new WorkflowPatchError(index, message)`.
fn fail<T>(index: usize, message: impl Into<String>) -> rt::Result<T> {
    Err(WorkflowPatchError::new(index, message).into())
}

struct Patcher<'a> {
    workflow: Workflow,
    env: &'a PatchEnvironment,
    /// Nodes added without a position, placed once every op has applied.
    unplaced: IndexSet<String>,
}
impl<'a> Patcher<'a> {
    fn new(workflow: Workflow, env: &'a PatchEnvironment) -> Self {
        Self { workflow, env, unplaced: IndexSet::new() }
    }

    /// The block `node_ref` names; `role` is what the message calls it.
    fn node(&self, index: usize, node_ref: Option<&Value>, role: &str) -> rt::Result<&WorkflowNode> {
        let Some(node_ref) = non_empty_text(node_ref) else {
            return fail(index, format!("Name the {role} (its id or name)"));
        };
        match find_workflow_node(&self.workflow, node_ref) {
            Some(node) => Ok(node),
            None => fail(index, format!("There is no block \"{node_ref}\"")),
        }
    }

    fn check_name(&self, index: usize, name: Option<&Value>, except_id: Option<&str>) -> rt::Result<String> {
        let Some(valid) = name.and_then(Value::as_str).filter(|name| WORKFLOW_NODE_NAME_PATTERN.test(name)) else {
            let name = text_of(name);
            let name = str16::slice(&name, 0, 60);
            return fail(index, format!("\"{name}\" is not a valid block name: a letter, then letters, digits or _ (at most 40)"));
        };
        if self.workflow.nodes.iter().any(|node| node.name == valid && Some(node.id.as_str()) != except_id) {
            return fail(index, format!("A block named \"{valid}\" already exists"));
        }
        Ok(valid.to_owned())
    }

    fn parse_node(&self, index: usize, candidate: Map<String, Value>) -> rt::Result<WorkflowNode> {
        let candidate = Value::Object(candidate);
        WORKFLOW_NODE_SCHEMA.safe_parse_as(&candidate).or_else(|error| {
            let name = candidate.get("name").and_then(Value::as_str).unwrap_or("the block");
            fail(index, format!("{name}: {}", first_issue(&error)))
        })
    }

    fn add_node(&mut self, index: usize, input: Option<&Value>) -> rt::Result<()> {
        let Some(input) = json::record(input) else { return fail(index, "add_node needs a node") };
        if self.workflow.nodes.len() >= WORKFLOW_LIMITS.max_nodes {
            return fail(index, format!("At most {} blocks per workflow", WORKFLOW_LIMITS.max_nodes));
        }
        let Some(r#type) = input.get("type").and_then(Value::as_str).and_then(WorkflowNodeType::from_name) else {
            let types = WORKFLOW_NODE_TYPES.iter().map(|r#type| r#type.as_str()).collect::<Vec<_>>().join(", ");
            return fail(index, format!("Unknown block type \"{}\" (types: {types})", text_of(input.get("type"))));
        };
        let mut config = default_node_config(r#type).config_value();
        if input.get("config").is_some_and(|config| !json::is_record(config)) {
            return fail(index, "config must be an object");
        }
        let id = match input.get("id") {
            None | Some(Value::Null) => Value::String((self.env.mint_id)()),
            Some(id) => id.clone(),
        };
        let Some(id) = non_empty_text(Some(&id)) else { return fail(index, "A block id must be a non-empty text") };
        if self.workflow.nodes.iter().any(|node| node.id == id) {
            return fail(index, format!("A block with the id \"{id}\" already exists"));
        }
        let name = match input.get("name") {
            None => default_node_name(r#type, self.workflow.nodes.iter().map(|node| &node.name)),
            name => self.check_name(index, name, None)?,
        };
        if let (Some(config), Some(given)) = (config.as_object_mut(), input.get("config")) {
            json::spread(config, given);
        }
        let position = input.get("position").filter(|position| !position.is_null()).cloned();
        let mut candidate = Map::new();
        candidate.insert("id".into(), id.into());
        candidate.insert("type".into(), r#type.as_str().into());
        candidate.insert("name".into(), name.into());
        candidate.insert("position".into(), position.unwrap_or_else(|| json!({ "x": 0, "y": 0 })));
        candidate.insert("config".into(), config);
        for key in ["disabled", "notes", "retry", "timeoutMinutes", "projectOverride"] {
            if let Some(value) = input.get(key) {
                candidate.insert(key.into(), value.clone());
            }
        }
        let node = self.parse_node(index, candidate)?;
        if !input.contains_key("position") {
            self.unplaced.insert(node.id.clone());
        }
        self.workflow.nodes.push(node);
        Ok(())
    }

    fn update_node(&mut self, index: usize, node_ref: Option<&Value>, set: Option<&Value>) -> rt::Result<()> {
        let node = self.node(index, node_ref, "block")?;
        let id = node.id.clone();
        let Some(set) = json::record(set) else { return fail(index, "update_node needs `set`") };
        // A rename first: it may rewrite references inside this very block's config.
        if let Some(name) = set.get("name")
            && name.as_str() != Some(node.name.as_str())
        {
            self.rename_node(index, Some(&Value::String(id.clone())), Some(name))?;
        }
        let Some(position) = self.workflow.nodes.iter().position(|node| node.id == id) else { return Ok(()) };
        let mut next = match self.workflow.nodes.get(position).map(json::to_value) {
            Some(Value::Object(node)) => node,
            _ => Map::new(),
        };
        for (key, value) in set {
            match key.as_str() {
                "id" | "type" => return fail(index, format!("A block's {key} cannot change (remove it and add a new one)")),
                "name" => {}
                "position" => {
                    next.insert("position".into(), value.clone());
                    self.unplaced.shift_remove(&id);
                }
                "config" => {
                    let Some(value) = value.as_object() else { return fail(index, "config must be an object") };
                    let Some(current) = next.get_mut("config").and_then(Value::as_object_mut) else { continue };
                    for (config_key, config_value) in value {
                        if config_value.is_null() {
                            json::delete(current, config_key);
                        } else {
                            current.insert(config_key.clone(), config_value.clone());
                        }
                    }
                }
                "disabled" | "notes" | "retry" | "timeoutMinutes" | "projectOverride" => {
                    if value.is_null() {
                        json::delete(&mut next, key);
                    } else {
                        next.insert(key.clone(), value.clone());
                    }
                }
                _ => {
                    return fail(
                        index,
                        format!(
                            "Unknown block field \"{key}\" (settable: name, position, config, disabled, notes, retry, timeoutMinutes, projectOverride)"
                        ),
                    );
                }
            }
        }
        let parsed = self.parse_node(index, next)?;
        if let Some(node) = self.workflow.nodes.get_mut(position) {
            *node = parsed;
        }
        Ok(())
    }

    fn remove_node(&mut self, index: usize, node_ref: Option<&Value>) -> rt::Result<()> {
        let id = self.node(index, node_ref, "block")?.id.clone();
        self.workflow.nodes.retain(|node| node.id != id);
        self.workflow.edges.retain(|edge| edge.source != id && edge.target != id);
        if let Some(pinned) = &mut self.workflow.pinned
            && json::delete(pinned, &id).is_some()
            && pinned.is_empty()
        {
            self.workflow.pinned = None;
        }
        self.unplaced.shift_remove(&id);
        Ok(())
    }

    fn rename_node(&mut self, index: usize, node_ref: Option<&Value>, to: Option<&Value>) -> rt::Result<()> {
        let node = self.node(index, node_ref, "block")?;
        if to.and_then(Value::as_str) == Some(node.name.as_str()) {
            return Ok(());
        }
        let (id, from) = (node.id.clone(), node.name.clone());
        let name = self.check_name(index, to, Some(&id))?;
        for node in &mut self.workflow.nodes {
            let mut updated = map_node_template_fields(node, |value, _| rewrite_node_references(value, &from, &name));
            if let WorkflowNodeConfig::Agent(config) = &mut updated.config
                && let AgentSessionMode::Continue { from_node, .. } = &mut config.session
                && *from_node == from
            {
                *from_node = name.clone();
            }
            if updated.id == id {
                updated.name = name.clone();
            }
            *node = updated;
        }
        Ok(())
    }

    /// The new connection, last in `edges`.
    fn connect(&mut self, index: usize, op: &Map<String, Value>) -> rt::Result<()> {
        let source = self.node(index, op.get("source"), "source block")?;
        let target = self.node(index, op.get("target"), "target block")?;
        let handle = op.get("sourceHandle").filter(|handle| !handle.is_null()).cloned().unwrap_or_else(|| "success".into());
        let handles = output_handles(source);
        let Some(handle) = handle.as_str().filter(|handle| handles.iter().any(|known| known == handle)) else {
            return fail(
                index,
                if handles.is_empty() {
                    format!("{} has no outputs", source.name)
                } else {
                    format!("{} has no \"{}\" output (it has {})", source.name, json::string(&handle), handles.join(", "))
                },
            );
        };
        if !accepts_input(target) {
            return fail(index, format!("{} takes no input", target.name));
        }
        if source.id == target.id {
            return fail(index, format!("{} cannot connect to itself", source.name));
        }
        let same = |edge: &WorkflowEdge| edge.source == source.id && edge.target == target.id && edge.source_handle == handle;
        if self.workflow.edges.iter().any(same) {
            return fail(index, format!("{} → {} ({handle}) is already connected", source.name, target.name));
        }
        if self.workflow.edges.len() >= WORKFLOW_LIMITS.max_edges {
            return fail(index, format!("At most {} connections per workflow", WORKFLOW_LIMITS.max_edges));
        }
        let r#loop = match op.get("loop") {
            None | Some(Value::Null) => None,
            Some(settings) => Some(self.loop_settings(index, settings)?),
        };
        let edge = WorkflowEdge {
            id: (self.env.mint_id)(),
            source: source.id.clone(),
            source_handle: handle.to_owned(),
            target: target.id.clone(),
            r#loop,
            extra: Map::new(),
        };
        self.workflow.edges.push(edge);
        Ok(())
    }

    /// A loop edge's settings as sent (`session` defaults to "continue"). Whether the edge may loop (back to an ancestor, not from
    /// `error`, alone on its handle) is the whole graph's question: `validate_workflow` answers it before the daemon saves.
    fn loop_settings(&self, index: usize, value: &Value) -> rt::Result<WorkflowEdgeLoop> {
        let (min, max) = (WORKFLOW_LIMITS.loops.min, WORKFLOW_LIMITS.loops.max);
        if !json::is_record(value) {
            return fail(index, format!("loop must be {{ maxLoops: {min}–{max}, session?: \"continue\" | \"new\" }}"));
        }
        WORKFLOW_EDGE_LOOP_SCHEMA.safe_parse_as(value).or_else(|error| {
            let field = error.first().and_then(|issue| issue.path.first()).and_then(PathSegment::as_key);
            fail(
                index,
                match field {
                    Some("maxLoops") => format!("loop.maxLoops must be a whole number from {min} to {max}"),
                    Some("session") => "loop.session must be \"continue\" or \"new\"".into(),
                    _ => format!("loop: {}", first_issue(&error)),
                },
            )
        })
    }

    fn set_loop(&mut self, index: usize, op: &Map<String, Value>) -> rt::Result<()> {
        let Some(edge_id) = non_empty_text(op.get("edgeId")) else { return fail(index, "set_loop needs `edgeId`") };
        let Some(position) = self.workflow.edges.iter().position(|edge| edge.id == edge_id) else {
            return fail(index, format!("There is no connection \"{edge_id}\""));
        };
        let r#loop = match op.get("loop") {
            None => return fail(index, "set_loop needs `loop` (settings, or null for an ordinary connection)"),
            Some(Value::Null) => None,
            Some(settings) => Some(self.loop_settings(index, settings)?),
        };
        if let Some(edge) = self.workflow.edges.get_mut(position) {
            edge.r#loop = r#loop;
        }
        Ok(())
    }

    fn disconnect(&mut self, index: usize, op: &Map<String, Value>) -> rt::Result<()> {
        let before = self.workflow.edges.len();
        if let Some(edge_id) = op.get("edgeId") {
            self.workflow.edges.retain(|edge| edge_id.as_str() != Some(edge.id.as_str()));
            if self.workflow.edges.len() == before {
                return fail(index, format!("There is no connection \"{}\"", json::string(edge_id)));
            }
            return Ok(());
        }
        let source = self.node(index, op.get("source"), "source block")?;
        let target = self.node(index, op.get("target"), "target block")?;
        let handle = op.get("sourceHandle");
        let dropped = |edge: &WorkflowEdge| {
            edge.source == source.id
                && edge.target == target.id
                && handle.is_none_or(|handle| handle.as_str() == Some(edge.source_handle.as_str()))
        };
        let kept: Vec<WorkflowEdge> = self.workflow.edges.iter().filter(|edge| !dropped(edge)).cloned().collect();
        if kept.len() == before {
            let handle = handle.filter(|handle| json::truthy(handle)).map(|handle| format!(" ({})", json::string(handle)));
            return fail(index, format!("{} is not connected to {}{}", source.name, target.name, handle.unwrap_or_default()));
        }
        self.workflow.edges = kept;
        Ok(())
    }

    fn set_settings(&mut self, index: usize, settings: Option<&Value>) -> rt::Result<()> {
        let Some(settings) = json::record(settings) else { return fail(index, "set_settings needs `settings`") };
        let mut merged = json::to_value(&self.workflow.settings);
        if let Some(merged) = merged.as_object_mut() {
            for (key, value) in settings {
                if value.is_null() {
                    json::delete(merged, key);
                } else if key == "notify" && json::is_record(value) {
                    let mut notify = Map::new();
                    json::spread(&mut notify, &json::to_value(&self.workflow.settings.notify));
                    json::spread(&mut notify, value);
                    merged.insert(key.clone(), Value::Object(notify));
                } else {
                    merged.insert(key.clone(), value.clone());
                }
            }
        }
        match WORKFLOW_SETTINGS_SCHEMA.safe_parse_as::<WorkflowSettings>(&merged) {
            Ok(settings) => self.workflow.settings = settings,
            Err(error) => return fail(index, format!("settings: {}", first_issue(&error))),
        }
        Ok(())
    }

    fn apply(&mut self, index: usize, op: &Value) -> rt::Result<()> {
        let Some(op) = op.as_object() else { return fail(index, "An op must be an object") };
        match op.get("op").and_then(Value::as_str) {
            Some("add_node") => self.add_node(index, op.get("node")),
            Some("update_node") => self.update_node(index, op.get("node"), op.get("set")),
            Some("remove_node") => self.remove_node(index, op.get("node")),
            Some("rename_node") => self.rename_node(index, op.get("node"), op.get("to")),
            Some("connect") => self.connect(index, op),
            Some("disconnect") => self.disconnect(index, op),
            Some("set_settings") => self.set_settings(index, op.get("settings")),
            Some("set_project") => {
                match WORKFLOW_PROJECT_SCHEMA.safe_parse_as::<WorkflowProject>(op.get("project")) {
                    Ok(project) => self.workflow.project = project,
                    Err(error) => return fail(index, format!("project: {}", first_issue(&error))),
                }
                Ok(())
            }
            Some("set_enabled") => {
                let Some(enabled) = op.get("enabled").and_then(Value::as_bool) else {
                    return fail(index, "set_enabled needs `enabled`: true or false");
                };
                self.workflow.enabled = enabled;
                Ok(())
            }
            Some("set_name") => {
                self.workflow.name = workflow_name(op.get("name")).or_else(|message| fail(index, message))?;
                match op.get("description") {
                    Some(Value::Null) => self.workflow.description = None,
                    Some(Value::String(description)) => self.workflow.description = Some(description.clone()),
                    _ => {}
                }
                Ok(())
            }
            Some("set_loop") => self.set_loop(index, op),
            Some("set_pinned") => {
                let id = self.node(index, op.get("node"), "block")?.id.clone();
                let mut pinned = self.workflow.pinned.take().unwrap_or_default();
                match op.get("output") {
                    None | Some(Value::Null) => {
                        json::delete(&mut pinned, &id);
                    }
                    Some(output) => {
                        pinned.insert(id, output.clone());
                    }
                }
                self.workflow.pinned = (!pinned.is_empty()).then_some(pinned);
                Ok(())
            }
            _ => fail(index, format!("Unknown op \"{}\"", text_of(op.get("op")))),
        }
    }

    fn move_nodes(&mut self, positions: &IndexMap<String, LayoutPoint>) {
        for node in &mut self.workflow.nodes {
            if let Some(&point) = positions.get(&node.id) {
                node.position = point.into();
            }
        }
    }

    fn place_unplaced(&mut self) -> rt::Result<()> {
        if self.unplaced.is_empty() {
            return Ok(());
        }
        let positions = place_new_nodes(&self.workflow, &self.unplaced)?;
        self.move_nodes(&positions);
        self.unplaced.clear();
        Ok(())
    }
}

/// Apply `ops` (a list of `WorkflowPatchOp`, as sent) in order to a copy of `workflow` and return it with `updated_at` stamped (the
/// revision is the daemon's). Fails with a [`WorkflowPatchError`] naming the first op that cannot apply.
pub fn apply_workflow_patch(workflow: &Workflow, ops: &Value, env: &PatchEnvironment) -> rt::Result<Workflow> {
    let Some(ops) = ops.as_array() else { return fail(0, "ops must be a list") };
    let mut patcher = Patcher::new(workflow.clone(), env);
    for (index, op) in ops.iter().enumerate() {
        patcher.apply(index, op)?;
    }
    patcher.place_unplaced()?;
    patcher.workflow.updated_at = now_iso(env)?;
    Ok(patcher.workflow)
}

/// The workflow a `POST /api/workflows` creates from `request` (a `CreateWorkflowRequest`, as sent): a fresh id, revision 0,
/// timestamps, settings and block defaults, minted names, and positions for blocks that lack them (all of them when `autoLayout`).
/// Edges name blocks by id or name. Fails with a [`WorkflowPatchError`] (its `op_index` counts the request's nodes, then its
/// edges).
pub fn create_workflow_from_request(request: &Value, env: &PatchEnvironment) -> rt::Result<Workflow> {
    let Some(request) = request.as_object() else { return fail(0, "The request must be an object") };
    let name = workflow_name(request.get("name")).or_else(|message| fail(0, message))?;
    let stamp = now_iso(env)?;
    let mut record = Map::new();
    record.insert("id".into(), (env.mint_id)().into());
    record.insert("name".into(), name.into());
    if let Some(description) = non_empty_text(request.get("description")) {
        record.insert("description".into(), description.into());
    }
    let given = |key: &str| request.get(key).filter(|value| !value.is_null()).cloned();
    record.insert("enabled".into(), given("enabled").unwrap_or(Value::Bool(false)));
    record.insert("revision".into(), 0.into());
    if let Some(project) = request.get("project") {
        record.insert("project".into(), project.clone());
    }
    record.insert("settings".into(), given("settings").unwrap_or_else(|| json!({})));
    record.insert("nodes".into(), json!([]));
    record.insert("edges".into(), json!([]));
    record.insert("createdAt".into(), stamp.clone().into());
    record.insert("updatedAt".into(), stamp.into());
    let base = WORKFLOW_RECORD_SCHEMA.safe_parse_as(&Value::Object(record)).or_else(|error| fail(0, first_issue(&error)))?;
    let mut patcher = Patcher::new(base, env);
    let list = |key: &str| request.get(key).and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let nodes = list("nodes");
    for (index, node) in nodes.iter().enumerate() {
        patcher.add_node(index, Some(node))?;
    }
    for (offset, edge) in list("edges").iter().enumerate() {
        let index = nodes.len() + offset;
        let Some(edge) = edge.as_object() else { return fail(index, "An edge must be an object") };
        patcher.connect(index, edge)?;
        if let Some(id) = edge.get("id") {
            let Some(id) = non_empty_text(Some(id)) else { return fail(index, "An edge id must be a non-empty text") };
            let Some((created, others)) = patcher.workflow.edges.split_last_mut() else { continue };
            if others.iter().any(|other| other.id == id) {
                return fail(index, format!("Two connections share the id \"{id}\""));
            }
            created.id = id.to_owned();
        }
    }
    if json::truthy_opt(request.get("autoLayout")) {
        let positions = auto_layout(&patcher.workflow, &AutoLayoutOptions::default())?;
        patcher.move_nodes(&positions);
        // Notes are never laid out: place the unpositioned ones below.
        let notes = patcher.workflow.nodes.iter().filter(|node| node.node_type() == WorkflowNodeType::Note);
        patcher.unplaced = notes.filter(|node| patcher.unplaced.contains(&node.id)).map(|node| node.id.clone()).collect();
    }
    patcher.place_unplaced()?;
    Ok(patcher.workflow)
}

#[cfg(test)]
#[path = "patch_test.rs"]
mod patch_test;
