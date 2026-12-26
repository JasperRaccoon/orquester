//! Port of packages/api/src/workflows/graph.ts
//!
//! Automated workflows, the graph: handles, order, reachability and the engine's readiness step (spec §3.4). Pure functions over
//! a definition; shared by the daemon's engine and the MCP.
//!
//! In this port TS's structural `NodeLike`, `EdgeLike` and `GraphLike` are traits. A [`Workflow`] is a graph as it is; any other
//! pair of node and edge lists is one through [`GraphView`]. A block outside a definition (a type and a raw config) is a [`RawNode`].
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use indexmap::{IndexMap, IndexSet};
use orq_api_workflows_2::api_pkg::workflows::types::{
    Workflow, WorkflowBlockStatus, WorkflowEdge, WorkflowNode, WorkflowNodeConfig, WorkflowNodeOf, WorkflowNodeType, is_trigger_type,
};
use orq_config_3::config_pkg::MergeMode;
use rt::json::Value;
use rt::{num, re, str16};
use serde::Serialize;

/// A block's config as the handle helpers read it.
#[derive(Clone, Copy, Debug)]
pub enum NodeConfigView<'a> {
    Typed(&'a WorkflowNodeConfig),
    /// A config no schema has read: any JSON (`null` when absent). Malformed declarations are left out, never an error.
    Raw(&'a Value),
}

/// A block as the graph helpers read it.
pub trait NodeLike {
    fn id(&self) -> &str;
    fn node_type(&self) -> WorkflowNodeType;
    fn config_view(&self) -> NodeConfigView<'_>;
}

impl NodeLike for WorkflowNode {
    fn id(&self) -> &str {
        &self.id
    }
    fn node_type(&self) -> WorkflowNodeType {
        self.config.node_type()
    }
    fn config_view(&self) -> NodeConfigView<'_> {
        match &self.config {
            WorkflowNodeConfig::Other { config, .. } => NodeConfigView::Raw(config),
            config => NodeConfigView::Typed(config),
        }
    }
}

impl<C> NodeLike for WorkflowNodeOf<'_, C> {
    fn id(&self) -> &str {
        &self.node.id
    }
    fn node_type(&self) -> WorkflowNodeType {
        self.node.config.node_type()
    }
    fn config_view(&self) -> NodeConfigView<'_> {
        self.node.config_view()
    }
}

impl<T: NodeLike + ?Sized> NodeLike for &T {
    fn id(&self) -> &str {
        (**self).id()
    }
    fn node_type(&self) -> WorkflowNodeType {
        (**self).node_type()
    }
    fn config_view(&self) -> NodeConfigView<'_> {
        (**self).config_view()
    }
}

/// `{ id, type, config }`: a block outside a definition, its config unread.
#[derive(Clone, Debug, PartialEq)]
pub struct RawNode {
    pub id: String,
    pub r#type: WorkflowNodeType,
    /// `null` when absent.
    pub config: Value,
}
impl RawNode {
    pub fn new(id: impl Into<String>, r#type: WorkflowNodeType, config: Value) -> Self {
        Self { id: id.into(), r#type, config }
    }
}
impl NodeLike for RawNode {
    fn id(&self) -> &str {
        &self.id
    }
    fn node_type(&self) -> WorkflowNodeType {
        self.r#type
    }
    fn config_view(&self) -> NodeConfigView<'_> {
        NodeConfigView::Raw(&self.config)
    }
}

/// An edge as the helpers read it; `has_loop` marks a loop edge (spec 2026-11-10 §7.1), which every order, readiness and
/// reachability helper leaves out.
pub trait EdgeLike {
    fn id(&self) -> &str;
    fn source(&self) -> &str;
    fn source_handle(&self) -> &str;
    fn target(&self) -> &str;
    /// Whether the edge carries `loop` settings.
    fn has_loop(&self) -> bool;
}

impl EdgeLike for WorkflowEdge {
    fn id(&self) -> &str {
        &self.id
    }
    fn source(&self) -> &str {
        &self.source
    }
    fn source_handle(&self) -> &str {
        &self.source_handle
    }
    fn target(&self) -> &str {
        &self.target
    }
    fn has_loop(&self) -> bool {
        self.r#loop.is_some()
    }
}

impl<T: EdgeLike + ?Sized> EdgeLike for &T {
    fn id(&self) -> &str {
        (**self).id()
    }
    fn source(&self) -> &str {
        (**self).source()
    }
    fn source_handle(&self) -> &str {
        (**self).source_handle()
    }
    fn target(&self) -> &str {
        (**self).target()
    }
    fn has_loop(&self) -> bool {
        (**self).has_loop()
    }
}

/// `{ nodes, edges }`, in definition order.
pub trait GraphLike {
    type Node: NodeLike;
    type Edge: EdgeLike + Clone;
    fn nodes(&self) -> &[Self::Node];
    fn edges(&self) -> &[Self::Edge];
}

impl GraphLike for Workflow {
    type Node = WorkflowNode;
    type Edge = WorkflowEdge;
    fn nodes(&self) -> &[WorkflowNode] {
        &self.nodes
    }
    fn edges(&self) -> &[WorkflowEdge] {
        &self.edges
    }
}

/// A graph over lists held elsewhere; `N` and `E` may themselves be references (`&WorkflowNode`, `&WorkflowEdge`).
#[derive(Clone, Debug)]
pub struct GraphView<'a, N, E: Clone> {
    pub nodes: &'a [N],
    /// Borrowed, unless [`without_loop_edges`] had to drop some.
    pub edges: Cow<'a, [E]>,
}
impl<'a, N, E: Clone> GraphView<'a, N, E> {
    pub fn new(nodes: &'a [N], edges: &'a [E]) -> Self {
        Self { nodes, edges: Cow::Borrowed(edges) }
    }
}
impl<N: NodeLike, E: EdgeLike + Clone> GraphLike for GraphView<'_, N, E> {
    type Node = N;
    type Edge = E;
    fn nodes(&self) -> &[N] {
        self.nodes
    }
    fn edges(&self) -> &[E] {
        &self.edges
    }
}

/// The ids of a raw config list's entries (`outcomes`, `choices`) that are strings, in order; malformed ones are left out.
fn declared_ids(list: Option<&Value>) -> Vec<String> {
    let entries = list.and_then(Value::as_array).into_iter().flatten();
    entries.filter_map(|entry| entry.get("id")?.as_str()).filter(|id| !id.is_empty()).map(str::to_owned).collect()
}

/// An agent block's declared outcome ids (`config.outcomes`), in order; empty when none are declared.
pub fn agent_outcome_ids(node: &(impl NodeLike + ?Sized)) -> Vec<String> {
    if node.node_type() != WorkflowNodeType::Agent {
        return Vec::new();
    }
    match node.config_view() {
        NodeConfigView::Typed(WorkflowNodeConfig::Agent(config)) => {
            config.outcomes.iter().flatten().filter(|outcome| !outcome.id.is_empty()).map(|outcome| outcome.id.clone()).collect()
        }
        NodeConfigView::Typed(_) => Vec::new(),
        NodeConfigView::Raw(config) => declared_ids(config.get("outcomes")),
    }
}

/// A gate's choice ids (`config.choices`), in order.
pub fn gate_choice_ids(node: &(impl NodeLike + ?Sized)) -> Vec<String> {
    if node.node_type() != WorkflowNodeType::Gate {
        return Vec::new();
    }
    match node.config_view() {
        NodeConfigView::Typed(WorkflowNodeConfig::Gate(config)) => {
            config.choices.iter().filter(|choice| !choice.id.is_empty()).map(|choice| choice.id.clone()).collect()
        }
        NodeConfigView::Typed(_) => Vec::new(),
        NodeConfigView::Raw(config) => declared_ids(config.get("choices")),
    }
}

/// `outcome:<id>`.
pub fn outcome_handle(id: &str) -> String {
    format!("outcome:{id}")
}

/// `choice:<id>`.
pub fn choice_handle(id: &str) -> String {
    format!("choice:{id}")
}

/// The output handles a block exposes, in the order the editor draws them.
pub fn output_handles(node: &(impl NodeLike + ?Sized)) -> Vec<String> {
    let handles = |list: &[&str]| list.iter().map(|&handle| handle.to_owned()).collect::<Vec<_>>();
    match node.node_type() {
        WorkflowNodeType::TriggerManual | WorkflowNodeType::TriggerSchedule | WorkflowNodeType::TriggerGit => handles(&["success"]),
        WorkflowNodeType::Agent => {
            // Declared outcomes replace `success` (spec 2026-11-10 §5.1).
            let outcomes = agent_outcome_ids(node);
            if outcomes.is_empty() {
                return handles(&["success", "error"]);
            }
            outcomes.iter().map(|id| outcome_handle(id)).chain(["error".to_owned()]).collect()
        }
        WorkflowNodeType::Gate => gate_choice_ids(node).iter().map(|id| choice_handle(id)).chain(["error".to_owned()]).collect(),
        WorkflowNodeType::Code
        | WorkflowNodeType::Shell
        | WorkflowNodeType::Http
        | WorkflowNodeType::Merge
        | WorkflowNodeType::Wait
        | WorkflowNodeType::Workflow => handles(&["success", "error"]),
        WorkflowNodeType::If => handles(&["true", "false", "error"]),
        WorkflowNodeType::Switch => {
            let (cases, fallback) = match node.config_view() {
                NodeConfigView::Typed(WorkflowNodeConfig::Switch(config)) => (config.cases.len(), config.fallback),
                NodeConfigView::Typed(_) => (0, true),
                NodeConfigView::Raw(config) => (
                    config.get("cases").and_then(Value::as_array).map_or(0, Vec::len),
                    config.get("fallback") != Some(&Value::Bool(false)),
                ),
            };
            let mut handles: Vec<String> = (0..cases).map(|index| format!("case:{index}")).collect();
            if fallback {
                handles.push("default".into());
            }
            handles.push("error".into());
            handles
        }
        WorkflowNodeType::Stop | WorkflowNodeType::Note | WorkflowNodeType::Unknown(_) => Vec::new(),
    }
}

/// The `label` of the config list entry (`outcomes`, `choices`) with this id, trimmed, when it has one.
fn declared_label(list: Option<&Value>, id: &str) -> Option<String> {
    let entry = list?.as_array()?.iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
    trimmed_label(entry.get("label"))
}

fn trimmed_label(label: Option<&Value>) -> Option<String> {
    label.and_then(Value::as_str).map(str16::trim).filter(|label| !label.is_empty()).map(str::to_owned)
}

/// Human label of a handle: "success", "failure", "true", "case 1 · Label", "default", an outcome's or a choice's label (else its id).
pub fn workflow_handle_label(node: &(impl NodeLike + ?Sized), handle: &str) -> String {
    if handle == "error" {
        return "failure".into();
    }
    let config = || match node.config_view() {
        NodeConfigView::Typed(config) => Cow::Owned(config.config_value()),
        NodeConfigView::Raw(config) => Cow::Borrowed(config),
    };
    if let Some(declared) = re!(r"^(outcome|choice):(.+)$").exec(handle) {
        let id = declared.str(2);
        let list = if declared.str(1) == "outcome" { "outcomes" } else { "choices" };
        return declared_label(config().get(list), id).unwrap_or_else(|| id.to_owned());
    }
    if let Some(case) = re!(r"^case:(\d+)$").exec(handle) {
        let index = num::number(case.str(1));
        let config = config();
        let entry = config.get("cases").and_then(Value::as_array).and_then(|cases| cases.get(index as usize));
        return trimmed_label(entry.and_then(|entry| entry.get("label"))).unwrap_or_else(|| format!("case {}", num::to_string(index + 1.0)));
    }
    handle.to_owned()
}

/// A loop edge (spec 2026-11-10 §7.1): it carries `loop` settings and points back to an ancestor.
pub fn is_loop_edge(edge: &(impl EdgeLike + ?Sized)) -> bool {
    edge.has_loop()
}

/// The graph without its loop edges: the forward graph (§7.1). The edges stay borrowed when none is a loop edge. Every order,
/// readiness and reachability helper here already reads only it; this is for callers that walk `edges` themselves.
pub fn without_loop_edges<G: GraphLike + ?Sized>(graph: &G) -> GraphView<'_, G::Node, G::Edge> {
    let edges = graph.edges();
    if !edges.iter().any(is_loop_edge) {
        return GraphView::new(graph.nodes(), edges);
    }
    GraphView { nodes: graph.nodes(), edges: edges.iter().filter(|edge| !is_loop_edge(*edge)).cloned().collect() }
}

/// The loop edges of a graph, in definition order.
pub fn loop_edges<G: GraphLike + ?Sized>(graph: &G) -> Vec<&G::Edge> {
    graph.edges().iter().filter(|edge| is_loop_edge(*edge)).collect()
}

/// Triggers start runs and notes never run: neither takes an input edge.
pub fn accepts_input(node: &(impl NodeLike + ?Sized)) -> bool {
    !is_trigger_type(node.node_type()) && node.node_type() != WorkflowNodeType::Note
}

/// Every node but sticky notes.
pub fn executable_nodes<G: GraphLike + ?Sized>(workflow: &G) -> Vec<&G::Node> {
    workflow.nodes().iter().filter(|node| node.node_type() != WorkflowNodeType::Note).collect()
}

type Neighbours<'a> = HashMap<&'a str, Vec<&'a str>>;

struct Adjacency<'a> {
    ids: Vec<&'a str>,
    index: HashMap<&'a str, usize>,
    out: Neighbours<'a>,
    inc: Neighbours<'a>,
}

/// Adjacency over executable nodes, forward edges only: edges naming a missing or note node are ignored, and so are loop edges; a
/// loop edge is followed only by the engine's loop mechanism, never by an order, a readiness step or a reachability walk (§7.1).
fn adjacency<G: GraphLike + ?Sized>(workflow: &G) -> Adjacency<'_> {
    let ids: Vec<&str> = executable_nodes(workflow).into_iter().map(NodeLike::id).collect();
    let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(position, &id)| (id, position)).collect();
    let mut out: Neighbours<'_> = ids.iter().map(|&id| (id, Vec::new())).collect();
    let mut inc = out.clone();
    for edge in workflow.edges() {
        let (source, target) = (edge.source(), edge.target());
        if is_loop_edge(edge) || !index.contains_key(source) || !index.contains_key(target) {
            continue;
        }
        out.entry(source).or_default().push(target);
        inc.entry(target).or_default().push(source);
    }
    Adjacency { ids, index, out, inc }
}

/// The ids `map` leads to from `id`, in edge order.
fn neighbours<'m, 'a>(map: &'m Neighbours<'a>, id: &str) -> &'m [&'a str] {
    map.get(id).map_or(&[], Vec::as_slice)
}

/// Executable node ids in a topological order (ties in definition order), or `None` when the graph has a cycle. Notes and loop
/// edges are left out.
pub fn topological_order<G: GraphLike + ?Sized>(workflow: &G) -> Option<Vec<String>> {
    let Adjacency { ids, index, out, inc } = adjacency(workflow);
    let mut remaining: HashMap<&str, i64> = ids.iter().map(|&id| (id, neighbours(&inc, id).len() as i64)).collect();
    let mut ready: Vec<&str> = ids.iter().copied().filter(|id| remaining.get(id) == Some(&0)).collect();
    let mut order: Vec<String> = Vec::new();
    // Smallest definition index first: deterministic and stable under edits elsewhere.
    while let Some(best) = (0..ready.len()).min_by_key(|&i| index.get(ready[i])) {
        let id = ready.remove(best);
        order.push(id.to_owned());
        for &target in neighbours(&out, id) {
            let left = remaining.entry(target).or_default();
            *left -= 1;
            if *left == 0 {
                ready.push(target);
            }
        }
    }
    (order.len() == ids.len()).then_some(order)
}

/// The node sets of every cycle of the forward graph (strongly connected components of size > 1, and self-loops); loop edges
/// never form one.
pub fn find_cycles<G: GraphLike + ?Sized>(workflow: &G) -> Vec<Vec<String>> {
    /// What Tarjan's algorithm has seen so far.
    #[derive(Default)]
    struct Visit<'a> {
        index_of: HashMap<&'a str, usize>,
        low: HashMap<&'a str, usize>,
        on_stack: HashSet<&'a str>,
        stack: Vec<&'a str>,
        /// Iterative: no recursion depth limit on hostile input. `(id, next)`.
        work: Vec<(&'a str, usize)>,
        counter: usize,
    }
    impl<'a> Visit<'a> {
        fn enter(&mut self, id: &'a str) {
            self.index_of.insert(id, self.counter);
            self.low.insert(id, self.counter);
            self.counter += 1;
            self.stack.push(id);
            self.on_stack.insert(id);
            self.work.push((id, 0));
        }
        fn lower(&mut self, id: &'a str, to: Option<usize>) {
            if let (Some(low), Some(to)) = (self.low.get_mut(id), to) {
                *low = (*low).min(to);
            }
        }
    }

    let Adjacency { ids, out, .. } = adjacency(workflow);
    let mut visit = Visit::default();
    let mut cycles: Vec<Vec<String>> = Vec::new();
    for root in ids {
        if visit.index_of.contains_key(root) {
            continue;
        }
        visit.enter(root);
        while let Some((id, next)) = visit.work.last_mut() {
            let id = *id;
            if let Some(&target) = neighbours(&out, id).get(*next) {
                *next += 1;
                if !visit.index_of.contains_key(target) {
                    visit.enter(target);
                } else if visit.on_stack.contains(target) {
                    let to = visit.index_of.get(target).copied();
                    visit.lower(id, to);
                }
                continue;
            }
            visit.work.pop();
            if let Some(&(parent, _)) = visit.work.last() {
                let to = visit.low.get(id).copied();
                visit.lower(parent, to);
            }
            if visit.low.get(id) == visit.index_of.get(id) {
                let mut component: Vec<&str> = Vec::new();
                while let Some(member) = visit.stack.pop() {
                    visit.on_stack.remove(member);
                    component.push(member);
                    if member == id {
                        break;
                    }
                }
                let self_loop = component.len() == 1 && neighbours(&out, id).contains(&id);
                if component.len() > 1 || self_loop {
                    cycles.push(component.into_iter().rev().map(str::to_owned).collect());
                }
            }
        }
    }
    cycles
}

fn walk<'a>(start: &str, next: &Neighbours<'a>) -> IndexSet<&'a str> {
    let mut seen: IndexSet<&str> = IndexSet::new();
    let mut queue = neighbours(next, start).to_vec();
    while let Some(id) = queue.pop() {
        if seen.insert(id) {
            queue.extend(neighbours(next, id));
        }
    }
    seen.shift_remove(start);
    seen
}

/// Every node that can reach `node_id` through forward edges (its transitive inputs), excluding itself.
pub fn upstream_of<G: GraphLike + ?Sized>(workflow: &G, node_id: &str) -> IndexSet<String> {
    walk(node_id, &adjacency(workflow).inc).into_iter().map(str::to_owned).collect()
}

/// Every node `node_id` can reach through forward edges, excluding itself (a loop's reset set is its target plus these).
pub fn downstream_of<G: GraphLike + ?Sized>(workflow: &G, node_id: &str) -> IndexSet<String> {
    walk(node_id, &adjacency(workflow).out).into_iter().map(str::to_owned).collect()
}

/// The loop edge leaving `node_id` on `handle`, when there is one (a handle with a loop edge carries exactly that edge, §7.1; the
/// first one is returned if a definition breaks that rule).
pub fn loop_edge_from<'a, G: GraphLike + ?Sized>(workflow: &'a G, node_id: &str, handle: &str) -> Option<&'a G::Edge> {
    workflow.edges().iter().find(|edge| edge.source() == node_id && edge.source_handle() == handle && is_loop_edge(*edge))
}

/// The reset set (§3, §7.2) of a loop edge pointing at `target`: the blocks taking it runs again, its target and every block
/// downstream of the target through forward edges (the loop's source among them). Notes never are.
pub fn loop_reset_set<G: GraphLike + ?Sized>(workflow: &G, target: &str) -> IndexSet<String> {
    let mut set = downstream_of(workflow, target);
    if executable_nodes(workflow).iter().any(|node| node.id() == target) {
        set.insert(target.to_owned());
    }
    set
}

/// Nodes reachable from any trigger through forward edges (triggers included).
pub fn reachable_from_triggers<G: GraphLike + ?Sized>(workflow: &G) -> IndexSet<String> {
    let out = adjacency(workflow).out;
    let mut seen = IndexSet::new();
    for node in workflow.nodes() {
        if !is_trigger_type(node.node_type()) {
            continue;
        }
        seen.insert(node.id().to_owned());
        seen.extend(walk(node.id(), &out).into_iter().map(str::to_owned));
    }
    seen
}

// Readiness (dead-path elimination, §3.4)

rt::string_enum! {
    /// How an edge stands in a run.
    pub enum EdgeState {
        Live = "live",
        Dead = "dead",
        Pending = "pending",
    }
}

/// Where a run's blocks are, by block id.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadinessState {
    /// An absent block is pending.
    pub status: IndexMap<String, WorkflowBlockStatus>,
    /// The handle each finished block took. Absent for a finished block: `success` when it succeeded, `error` when it failed.
    pub handle: IndexMap<String, String>,
}

/// The engine's next step.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Readiness {
    /// Pending blocks that may start now, in topological order.
    pub ready: Vec<String>,
    /// Pending blocks that will never run (every input dead), in topological order, transitively.
    pub skip: Vec<String>,
    /// Every edge's state, as it stands once the `skip` blocks are skipped.
    pub edge_states: IndexMap<String, EdgeState>,
}

fn is_pending_status(status: Option<WorkflowBlockStatus>) -> bool {
    matches!(status, None | Some(WorkflowBlockStatus::Pending))
}

/// Whether a merge goes on with its first live input.
fn is_first_merge(node: &(impl NodeLike + ?Sized)) -> bool {
    node.node_type() == WorkflowNodeType::Merge
        && match node.config_view() {
            NodeConfigView::Typed(WorkflowNodeConfig::Merge(config)) => config.mode == MergeMode::First,
            NodeConfigView::Typed(_) => false,
            NodeConfigView::Raw(config) => config.get("mode").and_then(Value::as_str) == Some("first"),
        }
}

/// The engine's step: which pending blocks can start and which are dead. A block runs once every incoming edge is settled, live
/// (its source finished and took that handle) or dead (its source was skipped or cancelled, or finished on another handle), and
/// at least one is live; all dead → skipped, and its own edges die with it (the propagation happens here, in one call). A Merge
/// in `first` mode runs on its first live input without waiting for the rest. A block with no input edge at all never runs
/// (skipped). Triggers and notes are never in either list: the engine sets the trigger that fired and skips the others. A loop
/// edge is never an incoming edge here (its target waits only for its forward inputs); its own state is still in `edge_states`.
pub fn compute_readiness<G: GraphLike + ?Sized>(workflow: &G, state: &ReadinessState) -> Readiness {
    let nodes: HashMap<&str, &G::Node> = workflow.nodes().iter().map(|node| (node.id(), node)).collect();
    let order =
        topological_order(workflow).unwrap_or_else(|| executable_nodes(workflow).into_iter().map(|node| node.id().to_owned()).collect());
    let mut status: HashMap<&str, Option<WorkflowBlockStatus>> =
        workflow.nodes().iter().map(|node| (node.id(), state.status.get(node.id()).copied())).collect();
    let mut incoming: HashMap<&str, Vec<&G::Edge>> = HashMap::new();
    for edge in workflow.edges() {
        if is_loop_edge(edge) || !nodes.contains_key(edge.source()) || !nodes.contains_key(edge.target()) {
            continue;
        }
        incoming.entry(edge.target()).or_default().push(edge);
    }

    let edge_state = |status: &HashMap<&str, Option<WorkflowBlockStatus>>, edge: &G::Edge| -> EdgeState {
        let source_status = status.get(edge.source()).copied().flatten();
        let default_handle = match source_status {
            Some(WorkflowBlockStatus::Skipped | WorkflowBlockStatus::Cancelled) => return EdgeState::Dead,
            Some(WorkflowBlockStatus::Succeeded) => "success",
            Some(WorkflowBlockStatus::Failed) => "error",
            _ => {
                let runs = nodes.get(edge.source()).is_some_and(|node| node.node_type() != WorkflowNodeType::Note);
                return if runs { EdgeState::Pending } else { EdgeState::Dead };
            }
        };
        let taken = state.handle.get(edge.source()).map_or(default_handle, String::as_str);
        if taken == edge.source_handle() { EdgeState::Live } else { EdgeState::Dead }
    };

    let mut ready = Vec::new();
    let mut skip = Vec::new();
    for id in order {
        let Some((&key, &node)) = nodes.get_key_value(id.as_str()) else { continue };
        if !accepts_input(node) || !is_pending_status(status.get(key).copied().flatten()) {
            continue;
        }
        let states: Vec<EdgeState> = incoming.get(key).into_iter().flatten().map(|edge| edge_state(&status, edge)).collect();
        let live = states.contains(&EdgeState::Live);
        let pending = states.contains(&EdgeState::Pending);
        if live && (!pending || is_first_merge(node)) {
            ready.push(id);
        } else if !live && !pending {
            skip.push(id);
            // Later nodes in the order see this one as skipped.
            status.insert(key, Some(WorkflowBlockStatus::Skipped));
        }
    }

    let mut edge_states = IndexMap::new();
    for edge in workflow.edges() {
        let value = if nodes.contains_key(edge.target()) { edge_state(&status, edge) } else { EdgeState::Dead };
        edge_states.insert(edge.id().to_owned(), value);
    }
    Readiness { ready, skip, edge_states }
}

#[cfg(test)]
#[path = "graph_test.rs"]
mod graph_test;
