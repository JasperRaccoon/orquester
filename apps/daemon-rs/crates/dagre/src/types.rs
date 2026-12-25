//! Port of dagre/lib/types.ts.
use crate::graphlib::{self, Edge};
use crate::js::Name;
use rt_core::Result;
use std::cell::{Ref, RefCell, RefMut};
use std::collections::BTreeMap;
use std::rc::Rc;

/// The graph `layout` takes: `new dagre.graphlib.Graph()` with dagre's labels.
pub type Graph = graphlib::Graph<Shared<GraphLabel>, Shared<NodeLabel>, Shared<EdgeLabel>>;

/// A label object. As in JS it is shared, not copied: `layout` writes the positions into the labels it was given.
#[derive(Debug, Default)]
pub struct Shared<T>(Rc<RefCell<T>>);
impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<T> From<T> for Shared<T> {
    fn from(label: T) -> Self {
        Self(Rc::new(RefCell::new(label)))
    }
}
impl<T> Shared<T> {
    pub fn get(&self) -> Ref<'_, T> {
        self.0.borrow()
    }
    pub fn get_mut(&self) -> RefMut<'_, T> {
        self.0.borrow_mut()
    }
    /// `a === b`.
    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

/// What a node dagre added itself stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dummy {
    Root,
    Edge,
    Border,
    EdgeLabel,
    EdgeProxy,
    SelfEdge,
}

/// How ranks are assigned.
#[derive(Clone)]
pub enum Ranker {
    /// "network-simplex" (also any unknown name), "tight-tree", "longest-path", "none".
    Named(String),
    With(Rc<dyn Fn(&mut Graph) -> Result<()>>),
}

/// The graph's label: options in, `width` and `height` out. Absent options take dagre's defaults. (The hidden fields
/// of the three labels are dagre's own working state, as in the JS; they are public for `..Default::default()`.)
#[derive(Clone, Default)]
pub struct GraphLabel {
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// "TB" (default), "BT", "LR" or "RL".
    pub rankdir: Option<String>,
    /// "UL", "UR", "DL" or "DR"; absent balances the four.
    pub align: Option<String>,
    /// Default 50.
    pub nodesep: Option<f64>,
    /// Default 20.
    pub edgesep: Option<f64>,
    /// Default 50.
    pub ranksep: Option<f64>,
    pub marginx: Option<f64>,
    pub marginy: Option<f64>,
    /// "greedy", or absent for a depth-first search.
    pub acyclicer: Option<String>,
    pub ranker: Option<Ranker>,
    /// "top", "center" (default) or "bottom".
    pub rankalign: Option<String>,
    #[doc(hidden)]
    pub nesting_root: Option<Name>,
    #[doc(hidden)]
    pub node_rank_factor: Option<f64>,
    #[doc(hidden)]
    pub dummy_chains: Option<Vec<Name>>,
    /// The root of a layer graph.
    #[doc(hidden)]
    pub root: Option<Name>,
}

/// A node's label: `width` and `height` in; `x`, `y` (the centre), `rank` and `order` out.
#[derive(Clone, Debug, Default)]
pub struct NodeLabel {
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub rank: Option<f64>,
    pub order: Option<f64>,
    /// Its own direction, for a cluster (a node with children).
    pub rankdir: Option<String>,
    #[doc(hidden)]
    pub dummy: Option<Dummy>,
    #[doc(hidden)]
    pub border_type: Option<BorderSide>,
    #[doc(hidden)]
    pub border_top: Option<Name>,
    #[doc(hidden)]
    pub border_bottom: Option<Name>,
    /// Border nodes by rank.
    #[doc(hidden)]
    pub border_left: Option<BTreeMap<i64, Name>>,
    #[doc(hidden)]
    pub border_right: Option<BTreeMap<i64, Name>>,
    /// In a layer graph: the cluster's border nodes of that layer.
    #[doc(hidden)]
    pub layer_border: Option<(Option<Name>, Option<Name>)>,
    #[doc(hidden)]
    pub min_rank: Option<f64>,
    #[doc(hidden)]
    pub max_rank: Option<f64>,
    #[doc(hidden)]
    pub labelpos: Option<String>,
    #[doc(hidden)]
    pub e: Option<Edge>,
    #[doc(hidden)]
    pub edge_label: Option<Shared<EdgeLabel>>,
    #[doc(hidden)]
    pub edge_obj: Option<Edge>,
    #[doc(hidden)]
    pub self_edges: Option<Vec<(Edge, Shared<EdgeLabel>)>>,
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BorderSide {
    Left,
    Right,
}

/// An edge's label: size and constraints in; `points` (and `x`, `y` of a label with a size) out.
#[derive(Clone, Debug, Default)]
pub struct EdgeLabel {
    pub points: Option<Vec<Point>>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// Ranks the edge spans at least; default 1.
    pub minlen: Option<f64>,
    /// Default 1.
    pub weight: Option<f64>,
    /// "l", "c" or "r" (default).
    pub labelpos: Option<String>,
    /// Default 10.
    pub labeloffset: Option<f64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    #[doc(hidden)]
    pub label_rank: Option<f64>,
    #[doc(hidden)]
    pub reversed: bool,
    #[doc(hidden)]
    pub forward_name: Option<Name>,
    #[doc(hidden)]
    pub nesting_edge: bool,
}

/// Keeps `left` before `right` within their rank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderConstraint {
    pub left: String,
    pub right: String,
}

/// What a graph keeps of its layout, for the next one.
pub(crate) struct PreviousLayout {
    pub graph: Graph,
    pub nodes: OldNodes,
}

/// The second argument of `layout`.
#[derive(Clone, Default)]
pub struct LayoutOptions {
    /// `false`: do not follow the order of this graph's previous layout.
    pub use_dynamic: Option<bool>,
    /// Nodes to keep on one line.
    pub core_path: Option<Vec<String>>,
    pub disable_optimal_order_heuristic: bool,
    pub constraints: Vec<OrderConstraint>,
    /// Orders the nodes within their ranks instead of dagre; it gets dagre's own `order`.
    pub custom_order: Option<CustomOrder>,
}
pub type CustomOrder = Rc<dyn Fn(&mut Graph, &dyn Fn(&mut Graph, &LayoutOptions) -> Result<()>) -> Result<()>>;

/// A node of the previous layout, by its id.
#[derive(Clone, Debug)]
pub(crate) struct OldNode {
    pub rank: Option<f64>,
    pub order: Option<f64>,
    pub edge_obj: Option<Edge>,
}
pub(crate) type OldNodes = crate::js::JsMap<OldNode>;

/// `graph.node(v)`, where dagre goes on as if the label is there.
pub(crate) fn node(graph: &Graph, v: &str) -> Shared<NodeLabel> {
    graph.node(v).unwrap_or_default()
}
pub(crate) fn edge(graph: &Graph, e: &Edge) -> Shared<EdgeLabel> {
    graph.edge_obj(e).unwrap_or_default()
}
pub(crate) fn label(graph: &Graph) -> Shared<GraphLabel> {
    graph.graph().unwrap_or_default()
}
