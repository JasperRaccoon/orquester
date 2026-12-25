//! Port of graphlib/lib/alg/*.ts. A `weight_fn` of `None` weighs every edge 1; an `edge_fn` of `None` is `outEdges`.
use super::graph::{Edge, Graph};
use super::priority_queue::PriorityQueue;
use crate::js::{JsMap, Name};
use rt_core::{Error, ErrorClass, Result};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub type WeightFn<'a> = Option<&'a dyn Fn(&Edge) -> f64>;
pub type EdgeFn<'a> = Option<&'a dyn Fn(&str) -> Vec<Edge>>;

/// The end of a shortest path: its length (Infinity when unreachable) and the node before ("" for none).
#[derive(Clone, Debug, PartialEq)]
pub struct Path {
    pub distance: f64,
    pub predecessor: Name,
}

/// Thrown by `topsort` for a graph with a cycle.
#[derive(Clone, Copy, Debug)]
pub struct CycleException;
impl ErrorClass for CycleException {
    fn name(&self) -> Cow<'static, str> {
        "CycleException".into()
    }
    fn message(&self) -> String {
        String::new()
    }
}

fn unreached() -> Path {
    Path { distance: f64::INFINITY, predecessor: "".into() }
}

struct Walk<'a, G, N, E> {
    graph: &'a Graph<G, N, E>,
    weight_fn: WeightFn<'a>,
    edge_fn: EdgeFn<'a>,
}
impl<G, N, E> Walk<'_, G, N, E> {
    fn weight(&self, edge: &Edge) -> f64 {
        self.weight_fn.map_or(1.0, |f| f(edge))
    }
    fn edges(&self, v: &str) -> Vec<Edge> {
        self.edge_fn.map_or_else(|| self.graph.out_edges(v).unwrap_or_default(), |f| f(v))
    }
    fn unreached_from(&self, source: &str) -> JsMap<Path> {
        let mut results = JsMap::new();
        for v in self.graph.nodes() {
            let distance = if *v == *source { 0.0 } else { f64::INFINITY };
            results.insert(v, Path { distance, ..unreached() });
        }
        results
    }
}

/// `edge` turned to leave `v`.
fn directed_from(edge: &Edge, v: &str) -> Edge {
    let (from, to) = if *edge.v == *v { (&edge.v, &edge.w) } else { (&edge.w, &edge.v) };
    Edge { v: from.clone(), w: to.clone(), name: None }
}

/// `components(graph)`: the connected components.
pub fn components<G, N, E>(graph: &Graph<G, N, E>) -> Vec<Vec<Name>> {
    fn dfs<G, N, E>(graph: &Graph<G, N, E>, v: &Name, visited: &mut HashSet<Name>, component: &mut Vec<Name>) {
        if !visited.insert(v.clone()) {
            return;
        }
        component.push(v.clone());
        graph.successors(v).unwrap_or_default().iter().for_each(|w| dfs(graph, w, visited, component));
        graph.predecessors(v).unwrap_or_default().iter().for_each(|w| dfs(graph, w, visited, component));
    }
    let mut visited = HashSet::new();
    let mut found = Vec::new();
    for v in graph.nodes() {
        let mut component = Vec::new();
        dfs(graph, &v, &mut visited, &mut component);
        if !component.is_empty() {
            found.push(component);
        }
    }
    found
}

/// `reduce(graph, vs, order, fn, acc)`: a depth-first traversal from `vs` (post-order when `postorder`).
pub fn reduce<G, N, E, T>(graph: &Graph<G, N, E>, vs: &[Name], postorder: bool, mut f: impl FnMut(T, &Name) -> T, mut acc: T) -> Result<T> {
    let next = |v: &Name| {
        let next = if graph.is_directed() { graph.successors(v) } else { graph.neighbors(v) };
        next.unwrap_or_default().into_iter()
    };
    let mut visited = HashSet::new();
    for v in vs {
        if !graph.has_node(v) {
            return Err(Error::new(format!("Graph does not have node: {v}")));
        }
        if !visited.insert(v.clone()) {
            continue;
        }
        if !postorder {
            acc = f(acc, v);
        }
        let mut stack = vec![(next(v), v.clone())];
        while let Some((rest, v)) = stack.last_mut() {
            if let Some(w) = rest.next() {
                if visited.insert(w.clone()) {
                    if !postorder {
                        acc = f(acc, &w);
                    }
                    stack.push((next(&w), w));
                }
            } else {
                if postorder {
                    acc = f(acc, v);
                }
                stack.pop();
            }
        }
    }
    Ok(acc)
}
fn traverse<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name], postorder: bool) -> Result<Vec<Name>> {
    reduce(
        graph,
        vs,
        postorder,
        |mut acc: Vec<Name>, v| {
            acc.push(v.clone());
            acc
        },
        Vec::new(),
    )
}
/// `preorder(graph, vs)`.
pub fn preorder<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name]) -> Result<Vec<Name>> {
    traverse(graph, vs, false)
}
/// `postorder(graph, vs)`.
pub fn postorder<G, N, E>(graph: &Graph<G, N, E>, vs: &[Name]) -> Result<Vec<Name>> {
    traverse(graph, vs, true)
}

/// `tarjan(graph)`: the strongly connected components.
pub fn tarjan<G, N, E>(graph: &Graph<G, N, E>) -> Vec<Vec<Name>> {
    struct Entry {
        on_stack: bool,
        lowlink: usize,
        index: usize,
    }
    struct State {
        index: usize,
        stack: Vec<Name>,
        visited: HashMap<Name, Entry>,
        results: Vec<Vec<Name>>,
    }
    fn dfs<G, N, E>(graph: &Graph<G, N, E>, v: &Name, s: &mut State) {
        let index = s.index;
        let mut lowlink = index;
        s.index += 1;
        s.visited.insert(v.clone(), Entry { on_stack: true, lowlink, index });
        s.stack.push(v.clone());
        for w in graph.successors(v).unwrap_or_default() {
            if !s.visited.contains_key(&w) {
                dfs(graph, &w, s);
                lowlink = lowlink.min(s.visited.get(&w).map_or(lowlink, |e| e.lowlink));
            } else if let Some(entry) = s.visited.get(&w).filter(|e| e.on_stack) {
                lowlink = lowlink.min(entry.index);
            }
            if let Some(entry) = s.visited.get_mut(v) {
                entry.lowlink = lowlink;
            }
        }
        if lowlink == index {
            let mut component = Vec::new();
            while let Some(w) = s.stack.pop() {
                if let Some(entry) = s.visited.get_mut(&w) {
                    entry.on_stack = false;
                }
                let last = w == *v;
                component.push(w);
                if last {
                    break;
                }
            }
            s.results.push(component);
        }
    }
    let mut state = State { index: 0, stack: Vec::new(), visited: HashMap::new(), results: Vec::new() };
    for v in graph.nodes() {
        if !state.visited.contains_key(&v) {
            dfs(graph, &v, &mut state);
        }
    }
    state.results
}
/// `findCycles(graph)`: the components that hold a cycle.
pub fn find_cycles<G, N, E>(graph: &Graph<G, N, E>) -> Vec<Vec<Name>> {
    let mut found = tarjan(graph);
    found.retain(|c| c.len() > 1 || c.first().is_some_and(|v| graph.out_edges(v).unwrap_or_default().iter().any(|e| e.v == e.w)));
    found
}

/// `topsort(graph)`; a `CycleException` error for a graph with a cycle.
pub fn topsort<G, N, E>(graph: &Graph<G, N, E>) -> Result<Vec<Name>> {
    fn visit<G, N, E>(graph: &Graph<G, N, E>, v: &Name, visited: &mut HashSet<Name>, stack: &mut HashSet<Name>, results: &mut Vec<Name>) -> Result<()> {
        if stack.contains(v) {
            return Err(CycleException.into());
        }
        if visited.insert(v.clone()) {
            stack.insert(v.clone());
            for u in graph.predecessors(v).unwrap_or_default() {
                visit(graph, &u, visited, stack, results)?;
            }
            stack.remove(v);
            results.push(v.clone());
        }
        Ok(())
    }
    let (mut visited, mut stack, mut results) = (HashSet::new(), HashSet::new(), Vec::new());
    for v in graph.sinks() {
        visit(graph, &v, &mut visited, &mut stack, &mut results)?;
    }
    if visited.len() != graph.node_count() {
        return Err(CycleException.into());
    }
    Ok(results)
}
/// `isAcyclic(graph)`.
pub fn is_acyclic<G, N, E>(graph: &Graph<G, N, E>) -> bool {
    topsort(graph).is_ok()
}

/// `dijkstra(graph, source, weightFn, edgeFn)`; a negative weight is an error.
pub fn dijkstra<G, N, E>(graph: &Graph<G, N, E>, source: &str, weight_fn: WeightFn, edge_fn: EdgeFn) -> Result<JsMap<Path>> {
    let walk = Walk { graph, weight_fn, edge_fn };
    let mut results = walk.unreached_from(source);
    let mut queue = PriorityQueue::new();
    for (v, path) in results.iter() {
        queue.add(v, path.distance);
    }
    while queue.size() > 0 {
        let v = queue.remove_min()?;
        let Some(from) = results.get(&v).map(|p| p.distance).filter(|d| *d != f64::INFINITY) else { break };
        for edge in walk.edges(&v) {
            let w = if edge.v != v { &edge.v } else { &edge.w };
            let Some(entry) = results.get_mut(w) else { continue };
            let weight = walk.weight(&edge);
            if weight < 0.0 {
                return Err(Error::new(format!(
                    "dijkstra does not allow negative edge weights. Bad edge: [object Object] Weight: {}",
                    ryu_js::Buffer::new().format(weight)
                )));
            }
            if from + weight < entry.distance {
                *entry = Path { distance: from + weight, predecessor: v.clone() };
                queue.decrease(w, from + weight)?;
            }
        }
    }
    Ok(results)
}
/// `dijkstraAll(graph, weightFn, edgeFn)`: source → target → path.
pub fn dijkstra_all<G, N, E>(graph: &Graph<G, N, E>, weight_fn: WeightFn, edge_fn: EdgeFn) -> Result<JsMap<JsMap<Path>>> {
    let mut all = JsMap::new();
    for v in graph.nodes() {
        let paths = dijkstra(graph, &v, weight_fn, edge_fn)?;
        all.insert(v, paths);
    }
    Ok(all)
}

/// `bellmanFord(graph, source, weightFn, edgeFn)`; a negative cycle is an error.
pub fn bellman_ford<G, N, E>(graph: &Graph<G, N, E>, source: &str, weight_fn: WeightFn, edge_fn: EdgeFn) -> Result<JsMap<Path>> {
    let walk = Walk { graph, weight_fn, edge_fn };
    let nodes = graph.nodes();
    let mut results = walk.unreached_from(source);
    let mut relax_all = || {
        let mut upgraded = false;
        for vertex in &nodes {
            for edge in walk.edges(vertex) {
                let edge = directed_from(&edge, vertex);
                let (Some(from), Some(to)) = (results.get(&edge.v).map(|p| p.distance), results.get(&edge.w).map(|p| p.distance)) else { continue };
                let distance = from + walk.weight(&edge);
                if distance < to {
                    results.insert(edge.w, Path { distance, predecessor: edge.v });
                    upgraded = true;
                }
            }
        }
        upgraded
    };
    let mut iterations = 0;
    for _ in 1..nodes.len() {
        iterations += 1;
        if !relax_all() {
            break;
        }
    }
    if iterations + 1 == nodes.len() && relax_all() {
        return Err(Error::new("The graph contains a negative weight cycle"));
    }
    Ok(results)
}

/// `floydWarshall(graph, weightFn, edgeFn)`: source → target → path.
pub fn floyd_warshall<G, N, E>(graph: &Graph<G, N, E>, weight_fn: WeightFn, edge_fn: EdgeFn) -> JsMap<JsMap<Path>> {
    let walk = Walk { graph, weight_fn, edge_fn };
    let nodes = graph.nodes();
    let mut results: JsMap<JsMap<Path>> = JsMap::new();
    for v in &nodes {
        let mut row = JsMap::new();
        row.insert(v.clone(), Path { distance: 0.0, ..unreached() });
        for w in nodes.iter().filter(|w| *w != v) {
            row.insert(w.clone(), unreached());
        }
        for edge in walk.edges(v) {
            let w = if edge.v == *v { &edge.w } else { &edge.v };
            row.insert(w.clone(), Path { distance: walk.weight(&edge), predecessor: v.clone() });
        }
        results.insert(v.clone(), row);
    }
    for k in &nodes {
        for i in &nodes {
            for j in &nodes {
                let Some(ik) = results.get(i).and_then(|row| row.get(k)).map(|p| p.distance) else { continue };
                let Some(kj) = results.get(k).and_then(|row| row.get(j)).cloned() else { continue };
                if let Some(ij) = results.get_mut(i).and_then(|row| row.get_mut(j)) {
                    if ik + kj.distance < ij.distance {
                        *ij = Path { distance: ik + kj.distance, predecessor: kj.predecessor };
                    }
                }
            }
        }
    }
    results
}

/// `shortestPaths(graph, source, weightFn, edgeFn)`: dijkstra, or bellmanFord when a weight is negative.
pub fn shortest_paths<G, N, E>(graph: &Graph<G, N, E>, source: &str, weight_fn: WeightFn, edge_fn: EdgeFn) -> Result<JsMap<Path>> {
    let walk = Walk { graph, weight_fn, edge_fn };
    let negative = weight_fn.is_some() && graph.nodes().iter().any(|v| walk.edges(v).iter().any(|e| walk.weight(&directed_from(e, v)) < 0.0));
    if negative { bellman_ford(graph, source, weight_fn, edge_fn) } else { dijkstra(graph, source, weight_fn, edge_fn) }
}

/// `prim(graph, weightFn)`: the minimum spanning tree; a disconnected graph is an error.
pub fn prim<G, N, E>(graph: &Graph<G, N, E>, weight_fn: &dyn Fn(&Edge) -> f64) -> Result<Graph<(), (), ()>> {
    let mut result = Graph::default();
    let mut parents: HashMap<Name, Name> = HashMap::new();
    let mut queue = PriorityQueue::new();
    let nodes = graph.nodes();
    for v in &nodes {
        queue.add(v, f64::INFINITY);
        result.ensure_node(v);
    }
    if let Some(first) = nodes.first() {
        queue.decrease(first, 0.0)?;
    }
    let mut init = false;
    while queue.size() > 0 {
        let v = queue.remove_min()?;
        if let Some(parent) = parents.get(&v) {
            result.ensure_edge(&v, parent);
        } else if init {
            return Err(Error::new("Input graph is not connected: [object Object]"));
        } else {
            init = true;
        }
        for edge in graph.node_edges(&v).unwrap_or_default() {
            let w = if edge.v == v { &edge.w } else { &edge.v };
            if let Some(priority) = queue.priority(w) {
                let weight = weight_fn(&edge);
                if weight < priority {
                    parents.insert(w.clone(), v.clone());
                    queue.decrease(w, weight)?;
                }
            }
        }
    }
    Ok(result)
}
