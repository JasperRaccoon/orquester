//! Port of packages/api/src/workflows/graph.ts
//!
//! Automated workflows, the graph: handles, order, reachability and the engine's readiness step (spec §3.4). Pure functions over
//! a definition; shared by the daemon's engine and the MCP.
//!
//! In this port TS's structural `NodeLike`, `EdgeLike` and `GraphLike` are traits. A [`Workflow`] is a graph as it is; any other
//! pair of node and edge lists is one through [`GraphView`]. A block outside a definition (a type and a raw config) is a [`RawNode`].
use std::borrow::Cow;

use indexmap::{IndexMap, IndexSet};
use orq_api_workflows_2::api_pkg::workflows::types::{
    Workflow, WorkflowBlockStatus, WorkflowEdge, WorkflowNode, WorkflowNodeConfig, WorkflowNodeOf, WorkflowNodeType, is_trigger_type,
};
use rt::json::Value;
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
        NodeConfigView::Typed(&self.config)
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
        NodeConfigView::Typed(&self.node.config)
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

/// An agent block's declared outcome ids (`config.outcomes`), in order; empty when none are declared.
pub fn agent_outcome_ids(node: &(impl NodeLike + ?Sized)) -> Vec<String> {
    todo!()
}

/// A gate's choice ids (`config.choices`), in order.
pub fn gate_choice_ids(node: &(impl NodeLike + ?Sized)) -> Vec<String> {
    todo!()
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
    todo!()
}

/// Human label of a handle: "success", "failure", "true", "case 1 · Label", "default", an outcome's or a choice's label (else its id).
pub fn workflow_handle_label(node: &(impl NodeLike + ?Sized), handle: &str) -> String {
    todo!()
}

/// A loop edge (spec 2026-11-10 §7.1): it carries `loop` settings and points back to an ancestor.
pub fn is_loop_edge(edge: &(impl EdgeLike + ?Sized)) -> bool {
    edge.has_loop()
}

/// The graph without its loop edges: the forward graph (§7.1). The edges stay borrowed when none is a loop edge. Every order,
/// readiness and reachability helper here already reads only it; this is for callers that walk `edges` themselves.
pub fn without_loop_edges<G: GraphLike + ?Sized>(graph: &G) -> GraphView<'_, G::Node, G::Edge> {
    todo!()
}

/// The loop edges of a graph, in definition order.
pub fn loop_edges<G: GraphLike + ?Sized>(graph: &G) -> Vec<&G::Edge> {
    todo!()
}

/// Triggers start runs and notes never run: neither takes an input edge.
pub fn accepts_input(node: &(impl NodeLike + ?Sized)) -> bool {
    !is_trigger_type(node.node_type()) && node.node_type() != WorkflowNodeType::Note
}

/// Every node but sticky notes.
pub fn executable_nodes<G: GraphLike + ?Sized>(workflow: &G) -> Vec<&G::Node> {
    todo!()
}

/// Executable node ids in a topological order (ties in definition order), or `None` when the graph has a cycle. Notes and loop
/// edges are left out.
pub fn topological_order<G: GraphLike + ?Sized>(workflow: &G) -> Option<Vec<String>> {
    todo!()
}

/// The node sets of every cycle of the forward graph (strongly connected components of size > 1, and self-loops); loop edges
/// never form one.
pub fn find_cycles<G: GraphLike + ?Sized>(workflow: &G) -> Vec<Vec<String>> {
    todo!()
}

/// Every node that can reach `node_id` through forward edges (its transitive inputs), excluding itself.
pub fn upstream_of<G: GraphLike + ?Sized>(workflow: &G, node_id: &str) -> IndexSet<String> {
    todo!()
}

/// Every node `node_id` can reach through forward edges, excluding itself (a loop's reset set is its target plus these).
pub fn downstream_of<G: GraphLike + ?Sized>(workflow: &G, node_id: &str) -> IndexSet<String> {
    todo!()
}

/// The loop edge leaving `node_id` on `handle`, when there is one (a handle with a loop edge carries exactly that edge, §7.1; the
/// first one is returned if a definition breaks that rule).
pub fn loop_edge_from<'a, G: GraphLike + ?Sized>(workflow: &'a G, node_id: &str, handle: &str) -> Option<&'a G::Edge> {
    todo!()
}

/// The reset set (§3, §7.2) of a loop edge pointing at `target`: the blocks taking it runs again, its target and every block
/// downstream of the target through forward edges (the loop's source among them). Notes never are.
pub fn loop_reset_set<G: GraphLike + ?Sized>(workflow: &G, target: &str) -> IndexSet<String> {
    todo!()
}

/// Nodes reachable from any trigger through forward edges (triggers included).
pub fn reachable_from_triggers<G: GraphLike + ?Sized>(workflow: &G) -> IndexSet<String> {
    todo!()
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

/// The engine's step: which pending blocks can start and which are dead. A block runs once every incoming edge is settled, live
/// (its source finished and took that handle) or dead (its source was skipped or cancelled, or finished on another handle), and
/// at least one is live; all dead → skipped, and its own edges die with it (the propagation happens here, in one call). A Merge
/// in `first` mode runs on its first live input without waiting for the rest. A block with no input edge at all never runs
/// (skipped). Triggers and notes are never in either list: the engine sets the trigger that fired and skips the others. A loop
/// edge is never an incoming edge here (its target waits only for its forward inputs); its own state is still in `edge_states`.
pub fn compute_readiness<G: GraphLike + ?Sized>(workflow: &G, state: &ReadinessState) -> Readiness {
    todo!()
}
