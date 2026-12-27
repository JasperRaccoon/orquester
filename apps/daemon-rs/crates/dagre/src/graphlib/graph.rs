//! Port of graphlib/lib/graph.ts.
use crate::js::{JsMap, Name, greater};
use indexmap::IndexMap;
use rt_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

/// The root of a compound graph's hierarchy: the parent of nodes without one.
pub const GRAPH_NODE: &str = "\0";
const DEFAULT_EDGE_NAME: &str = "\0";
const EDGE_KEY_DELIM: &str = "\x01";

/// An edge descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Edge {
    pub v: Name,
    pub w: Name,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<Name>,
}
impl Edge {
    pub fn new(v: &str, w: &str) -> Edge {
        Edge { v: v.into(), w: w.into(), name: None }
    }
    pub fn named(v: &str, w: &str, name: &str) -> Edge {
        Edge { v: v.into(), w: w.into(), name: Some(name.into()) }
    }
}

/// `new Graph(options)`. `Default` is a directed simple graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GraphOptions {
    pub directed: bool,
    pub multigraph: bool,
    pub compound: bool,
}
impl Default for GraphOptions {
    fn default() -> Self {
        Self { directed: true, multigraph: false, compound: false }
    }
}

type NodeLabelFn<N> = Rc<dyn Fn(&str) -> Option<N>>;
type EdgeLabelFn<E> = Rc<dyn Fn(&str, &str, Option<&str>) -> Option<E>>;

/// A graph with labels `G` (its own), `N` (nodes) and `E` (edges). A label may be missing (`undefined`). Labels come
/// back cloned: use `Rc` types (`dagre::Shared`) where the JS shares one object.
pub struct Graph<G, N, E> {
    options: GraphOptions,
    label: Option<G>,
    nodes: JsMap<Option<N>>,
    incoming: JsMap<IndexMap<Name, Edge>>,
    preds: JsMap<JsMap<usize>>,
    outgoing: JsMap<IndexMap<Name, Edge>>,
    sucs: JsMap<JsMap<usize>>,
    edge_objs: IndexMap<Name, Edge>,
    edge_labels: IndexMap<Name, Option<E>>,
    parents: JsMap<Name>,
    children: JsMap<JsMap<()>>,
    default_node_label: Option<NodeLabelFn<N>>,
    default_edge_label: Option<EdgeLabelFn<E>>,
    /// What a library keeps in a WeakMap under this graph (dagre: the previous layout).
    pub(crate) memo: RefCell<Option<Rc<dyn Any>>>,
}

impl<G, N, E> Default for Graph<G, N, E> {
    fn default() -> Self {
        Self::new(GraphOptions::default())
    }
}

fn edge_id(directed: bool, v: &str, w: &str, name: Option<&str>) -> Name {
    let (v, w) = if !directed && greater(v, w) { (w, v) } else { (v, w) };
    [v, EDGE_KEY_DELIM, w, EDGE_KEY_DELIM, name.unwrap_or(DEFAULT_EDGE_NAME)].concat().into()
}

impl<G, N, E> Graph<G, N, E> {
    pub fn new(options: GraphOptions) -> Self {
        let mut children = JsMap::new();
        if options.compound {
            children.insert(GRAPH_NODE.into(), JsMap::new());
        }
        Self {
            options,
            label: None,
            nodes: JsMap::new(),
            incoming: JsMap::new(),
            preds: JsMap::new(),
            outgoing: JsMap::new(),
            sucs: JsMap::new(),
            edge_objs: IndexMap::new(),
            edge_labels: IndexMap::new(),
            parents: JsMap::new(),
            children,
            default_node_label: None,
            default_edge_label: None,
            memo: RefCell::new(None),
        }
    }
    pub fn is_directed(&self) -> bool {
        self.options.directed
    }
    pub fn is_multigraph(&self) -> bool {
        self.options.multigraph
    }
    pub fn is_compound(&self) -> bool {
        self.options.compound
    }
    pub fn options(&self) -> GraphOptions {
        self.options
    }

    /// `setGraph(label)`.
    pub fn set_graph(&mut self, label: impl Into<G>) -> &mut Self {
        self.label = Some(label.into());
        self
    }
    /// `setDefaultNodeLabel(fn)`: the label of nodes created without one.
    pub fn set_default_node_label(&mut self, f: impl Fn(&str) -> N + 'static) -> &mut Self {
        self.default_node_label = Some(Rc::new(move |v| Some(f(v))));
        self
    }
    /// `setDefaultEdgeLabel(fn)`: the label of edges created without one; the arguments are v, w and the name.
    pub fn set_default_edge_label(&mut self, f: impl Fn(&str, &str, Option<&str>) -> E + 'static) -> &mut Self {
        self.default_edge_label = Some(Rc::new(move |v, w, name| Some(f(v, w, name))));
        self
    }

    /// `nodeCount()`.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    /// `nodes()`: every node id, in JS key order (array-index ids first).
    pub fn nodes(&self) -> Vec<Name> {
        self.nodes.keys().cloned().collect()
    }
    /// `sources()`: nodes without in-edges.
    pub fn sources(&self) -> Vec<Name> {
        self.nodes.keys().filter(|v| self.incoming.get(v).is_none_or(IndexMap::is_empty)).cloned().collect()
    }
    /// `sinks()`: nodes without out-edges.
    pub fn sinks(&self) -> Vec<Name> {
        self.nodes.keys().filter(|v| self.outgoing.get(v).is_none_or(IndexMap::is_empty)).cloned().collect()
    }
    /// `setNode(name, label)`: creates the node or replaces its label.
    pub fn set_node(&mut self, name: &str, label: impl Into<N>) -> &mut Self {
        self.put_node(name, Some(Some(label.into())))
    }
    /// `setNode(name)`: creates the node with the default label; an existing node is left alone.
    pub fn ensure_node(&mut self, name: &str) -> &mut Self {
        self.put_node(name, None)
    }
    /// `label`: `None` = argument not given, `Some(None)` = `undefined` given.
    pub(crate) fn put_node(&mut self, name: &str, label: Option<Option<N>>) -> &mut Self {
        if let Some(slot) = self.nodes.get_mut(name) {
            if let Some(label) = label {
                *slot = label;
            }
            return self;
        }
        let label = label.unwrap_or_else(|| self.default_node_label.as_ref().and_then(|f| f(name)));
        let name: Name = name.into();
        self.nodes.insert(name.clone(), label);
        if self.options.compound {
            self.parents.insert(name.clone(), GRAPH_NODE.into());
            self.children.insert(name.clone(), JsMap::new());
            if let Some(top) = self.children.get_mut(GRAPH_NODE) {
                top.insert(name.clone(), ());
            }
        }
        self.incoming.insert(name.clone(), IndexMap::new());
        self.preds.insert(name.clone(), JsMap::new());
        self.outgoing.insert(name.clone(), IndexMap::new());
        self.sucs.insert(name, JsMap::new());
        self
    }
    /// `hasNode(name)`.
    pub fn has_node(&self, name: &str) -> bool {
        self.nodes.contains_key(name)
    }
    /// `removeNode(name)`: with its edges; its children move to the top level.
    pub fn remove_node(&mut self, name: &str) -> &mut Self {
        if self.nodes.remove(name).is_none() {
            return self;
        }
        if self.options.compound {
            self.leave_parent(name);
            self.parents.remove(name);
            for child in self.children(name) {
                self.move_to(&child, GRAPH_NODE.into());
            }
            self.children.remove(name);
        }
        let incoming = self.incoming.get(name).cloned().unwrap_or_default();
        incoming.keys().for_each(|id| self.remove_edge_id(id));
        let outgoing = self.outgoing.get(name).cloned().unwrap_or_default();
        outgoing.keys().for_each(|id| self.remove_edge_id(id));
        self.incoming.remove(name);
        self.preds.remove(name);
        self.outgoing.remove(name);
        self.sucs.remove(name);
        self
    }
    fn leave_parent(&mut self, v: &str) {
        if let Some(parent) = self.parents.get(v).cloned() {
            if let Some(children) = self.children.get_mut(&parent) {
                children.remove(v);
            }
        }
    }
    fn move_to(&mut self, v: &str, parent: Name) {
        self.leave_parent(v);
        if let Some(children) = self.children.get_mut(&parent) {
            children.insert(v.into(), ());
        }
        self.parents.insert(v.into(), parent);
    }
    /// `setParent(v, parent)`; `None` makes `v` a top-level node. An error in a non-compound graph or for a cycle.
    pub fn set_parent(&mut self, v: &str, parent: Option<&str>) -> Result<&mut Self> {
        if !self.options.compound {
            return Err(Error::new("Cannot set parent in a non-compound graph"));
        }
        if let Some(parent) = parent {
            let mut ancestor: Option<Name> = Some(parent.into());
            while let Some(a) = ancestor {
                if *a == *v {
                    return Err(Error::new(format!("Setting {parent} as parent of {v} would create a cycle")));
                }
                ancestor = self.parent(&a);
            }
            self.ensure_node(parent);
        }
        self.ensure_node(v);
        self.move_to(v, parent.unwrap_or(GRAPH_NODE).into());
        Ok(self)
    }
    /// `parent(v)`.
    pub fn parent(&self, v: &str) -> Option<Name> {
        self.parents.get(v).filter(|parent| ***parent != *GRAPH_NODE).cloned()
    }
    /// `children(v)`; `GRAPH_NODE` is the root (`children()`).
    pub fn children(&self, v: &str) -> Vec<Name> {
        if self.options.compound {
            return self.children.get(v).map(|children| children.keys().cloned().collect()).unwrap_or_default();
        }
        if v == GRAPH_NODE { self.nodes() } else { Vec::new() }
    }
    /// `predecessors(v)`; `None` when `v` is not in the graph.
    pub fn predecessors(&self, v: &str) -> Option<Vec<Name>> {
        self.preds.get(v).map(|preds| preds.keys().cloned().collect())
    }
    /// `successors(v)`; `None` when `v` is not in the graph.
    pub fn successors(&self, v: &str) -> Option<Vec<Name>> {
        self.sucs.get(v).map(|sucs| sucs.keys().cloned().collect())
    }
    /// `neighbors(v)`: predecessors, then the other successors.
    pub fn neighbors(&self, v: &str) -> Option<Vec<Name>> {
        let mut union: indexmap::IndexSet<Name> = self.predecessors(v)?.into_iter().collect();
        union.extend(self.successors(v).unwrap_or_default());
        Some(union.into_iter().collect())
    }
    /// `isLeaf(v)`.
    pub fn is_leaf(&self, v: &str) -> bool {
        let neighbors = if self.options.directed { self.successors(v) } else { self.neighbors(v) };
        neighbors.is_none_or(|n| n.is_empty())
    }

    /// `edgeCount()`.
    pub fn edge_count(&self) -> usize {
        self.edge_objs.len()
    }
    /// `edges()`, in insertion order.
    pub fn edges(&self) -> Vec<Edge> {
        self.edge_objs.values().cloned().collect()
    }
    /// `setEdge(v, w, label)`: creates the edge (and its nodes) or replaces its label.
    pub fn set_edge(&mut self, v: &str, w: &str, label: impl Into<E>) -> &mut Self {
        self.insert_edge(v, w, None, Some(Some(label.into())));
        self
    }
    /// `setEdge(v, w)`: creates the edge with the default label; an existing edge is left alone.
    pub fn ensure_edge(&mut self, v: &str, w: &str) -> &mut Self {
        self.insert_edge(v, w, None, None);
        self
    }
    /// `setEdge(edge, label)`, or `setEdge(v, w, label, name)`: a new named edge is an error unless `multigraph`.
    pub fn set_edge_obj(&mut self, edge: &Edge, label: impl Into<E>) -> Result<&mut Self> {
        self.put_edge(&edge.v, &edge.w, edge.name.as_deref(), Some(Some(label.into())))
    }
    /// `setEdge(edge)`: with the default label; an existing edge is left alone.
    pub fn ensure_edge_obj(&mut self, edge: &Edge) -> Result<&mut Self> {
        self.put_edge(&edge.v, &edge.w, edge.name.as_deref(), None)
    }
    pub(crate) fn put_edge(&mut self, v: &str, w: &str, name: Option<&str>, label: Option<Option<E>>) -> Result<&mut Self> {
        if name.is_some() && !self.options.multigraph && !self.edge_labels.contains_key(&edge_id(self.options.directed, v, w, name)) {
            return Err(Error::new("Cannot set a named edge when isMultigraph = false"));
        }
        self.insert_edge(v, w, name, label);
        Ok(self)
    }
    fn insert_edge(&mut self, v: &str, w: &str, name: Option<&str>, label: Option<Option<E>>) {
        let id = edge_id(self.options.directed, v, w, name);
        if let Some(slot) = self.edge_labels.get_mut(&id) {
            if let Some(label) = label {
                *slot = label;
            }
            return;
        }
        self.ensure_node(v);
        self.ensure_node(w);
        let label = label.unwrap_or_else(|| self.default_edge_label.as_ref().and_then(|f| f(v, w, name)));
        self.edge_labels.insert(id.clone(), label);
        // An undirected edge is stored smaller id first.
        let (v, w) = if !self.options.directed && greater(v, w) { (w, v) } else { (v, w) };
        let edge = Edge { v: v.into(), w: w.into(), name: name.filter(|name| !name.is_empty()).map(Name::from) };
        self.edge_objs.insert(id.clone(), edge.clone());
        count_up(self.preds.get_mut(w), &edge.v);
        count_up(self.sucs.get_mut(v), &edge.w);
        if let Some(edges) = self.incoming.get_mut(w) {
            edges.insert(id.clone(), edge.clone());
        }
        if let Some(edges) = self.outgoing.get_mut(v) {
            edges.insert(id, edge);
        }
    }
    /// `setPath(nodes)`: an edge between each two neighbours.
    pub fn set_path(&mut self, nodes: &[&str]) -> &mut Self {
        for pair in nodes.windows(2) {
            self.insert_edge(pair[0], pair[1], None, None);
        }
        self
    }
    /// `setPath(nodes, label)`.
    pub fn set_path_with(&mut self, nodes: &[&str], label: E) -> &mut Self
    where
        E: Clone,
    {
        for pair in nodes.windows(2) {
            self.insert_edge(pair[0], pair[1], None, Some(Some(label.clone())));
        }
        self
    }
    /// `setNodes(names, label)`.
    pub fn set_nodes(&mut self, names: &[&str], label: Option<N>) -> &mut Self
    where
        N: Clone,
    {
        for name in names {
            self.put_node(name, label.clone().map(Some));
        }
        self
    }
    /// `hasEdge(v, w)`.
    pub fn has_edge(&self, v: &str, w: &str) -> bool {
        self.edge_labels.contains_key(&edge_id(self.options.directed, v, w, None))
    }
    /// `hasEdge(edge)`.
    pub fn has_edge_obj(&self, edge: &Edge) -> bool {
        self.edge_labels.contains_key(&edge_id(self.options.directed, &edge.v, &edge.w, edge.name.as_deref()))
    }
    /// `removeEdge(v, w)`.
    pub fn remove_edge(&mut self, v: &str, w: &str) -> &mut Self {
        self.remove_edge_id(&edge_id(self.options.directed, v, w, None));
        self
    }
    /// `removeEdge(edge)`.
    pub fn remove_edge_obj(&mut self, edge: &Edge) -> &mut Self {
        self.remove_edge_id(&edge_id(self.options.directed, &edge.v, &edge.w, edge.name.as_deref()));
        self
    }
    fn remove_edge_id(&mut self, id: &str) {
        let Some(edge) = self.edge_objs.shift_remove(id) else { return };
        self.edge_labels.shift_remove(id);
        count_down(self.preds.get_mut(&edge.w), &edge.v);
        count_down(self.sucs.get_mut(&edge.v), &edge.w);
        if let Some(edges) = self.incoming.get_mut(&edge.w) {
            edges.shift_remove(id);
        }
        if let Some(edges) = self.outgoing.get_mut(&edge.v) {
            edges.shift_remove(id);
        }
    }
    /// `inEdges(v)`; `None` when `v` is not in the graph. Undirected: every edge of `v`.
    pub fn in_edges(&self, v: &str) -> Option<Vec<Edge>> {
        if self.options.directed { self.incoming.get(v).map(|edges| edges.values().cloned().collect()) } else { self.node_edges(v) }
    }
    /// `outEdges(v)`; `None` when `v` is not in the graph. Undirected: every edge of `v`.
    pub fn out_edges(&self, v: &str) -> Option<Vec<Edge>> {
        if self.options.directed { self.outgoing.get(v).map(|edges| edges.values().cloned().collect()) } else { self.node_edges(v) }
    }
    /// `nodeEdges(v)`: in-edges, then the other out-edges.
    pub fn node_edges(&self, v: &str) -> Option<Vec<Edge>> {
        let mut edges = self.incoming.get(v)?.clone();
        edges.extend(self.outgoing.get(v)?.iter().map(|(id, edge)| (id.clone(), edge.clone())));
        Some(edges.into_values().collect())
    }
    /// The second argument of `inEdges`, `outEdges` and `nodeEdges`: only the edges between `v` and `w`.
    pub fn edges_between(edges: Option<Vec<Edge>>, v: &str, w: &str) -> Option<Vec<Edge>> {
        edges.map(|edges| edges.into_iter().filter(|e| (*e.v == *v && *e.w == *w) || (*e.v == *w && *e.w == *v)).collect())
    }
}

impl<G: Clone, N: Clone, E: Clone> Graph<G, N, E> {
    /// `graph()`: the graph's label.
    pub fn graph(&self) -> Option<G> {
        self.label.clone()
    }
    /// `node(name)`: its label; `None` for an unknown node too.
    pub fn node(&self, name: &str) -> Option<N> {
        self.nodes.get(name).cloned().flatten()
    }
    /// `edge(v, w)`: its label; `None` for an unknown edge too.
    pub fn edge(&self, v: &str, w: &str) -> Option<E> {
        self.edge_labels.get(&edge_id(self.options.directed, v, w, None)).cloned().flatten()
    }
    /// `edge(edge)`.
    pub fn edge_obj(&self, edge: &Edge) -> Option<E> {
        self.edge_labels.get(&edge_id(self.options.directed, &edge.v, &edge.w, edge.name.as_deref())).cloned().flatten()
    }
    /// `filterNodes(fn)`: a graph of the nodes kept, their edges, and their nearest kept ancestors.
    pub fn filter_nodes(&self, filter: impl Fn(&str) -> bool) -> Result<Self> {
        let mut copy = Self::new(self.options);
        copy.label = self.label.clone();
        for (v, label) in self.nodes.iter() {
            if filter(v) {
                copy.put_node(v, Some(label.clone()));
            }
        }
        for edge in self.edge_objs.values() {
            if copy.has_node(&edge.v) && copy.has_node(&edge.w) {
                copy.put_edge(&edge.v, &edge.w, edge.name.as_deref(), Some(self.edge_obj(edge)))?;
            }
        }
        if self.options.compound {
            for v in copy.nodes() {
                let mut parent = self.parent(&v);
                while let Some(p) = parent.as_ref().filter(|p| !copy.has_node(p)) {
                    parent = self.parent(p);
                }
                copy.set_parent(&v, parent.as_deref())?;
            }
        }
        Ok(copy)
    }
}

fn count_up(map: Option<&mut JsMap<usize>>, key: &Name) {
    if let Some(map) = map {
        match map.get_mut(key) {
            Some(count) => *count += 1,
            None => map.insert(key.clone(), 1),
        }
    }
}
fn count_down(map: Option<&mut JsMap<usize>>, key: &str) {
    if let Some(map) = map {
        if let Some(count) = map.get_mut(key) {
            *count -= 1;
            if *count == 0 {
                map.remove(key);
            }
        }
    }
}
