//! Port of dagre/lib/acyclic.ts.
use crate::graphlib::Edge;
use crate::greedy_fas::greedy_fas;
use crate::js::{Name, num};
use crate::types::{Graph, edge, label};
use crate::util::unique_id;
use rt_core::Result;
use std::collections::HashSet;

/// Reverses the edges of a feedback arc set, which makes the graph acyclic.
pub fn run(graph: &mut Graph, old: Option<&Graph>) -> Result<()> {
    let greedy = label(graph).get().acyclicer.as_deref() == Some("greedy");
    let fas = if greedy { greedy_fas(graph, |e| num(edge(graph, e).get().weight))? } else { dfs_fas(graph, old) };
    for e in fas {
        let label = edge(graph, &e);
        graph.remove_edge_obj(&e);
        {
            let mut label = label.get_mut();
            label.forward_name = e.name;
            label.reversed = true;
        }
        graph.put_edge(&e.w, &e.v, Some(&unique_id("rev")), Some(Some(label)))?;
    }
    Ok(())
}

struct Search<'a> {
    graph: &'a Graph,
    old: Option<&'a Graph>,
    fas: Vec<Edge>,
    stack: HashSet<Name>,
    visited: HashSet<Name>,
}
impl Search<'_> {
    fn dfs(&mut self, v: &Name) {
        if !self.visited.insert(v.clone()) {
            return;
        }
        self.stack.insert(v.clone());
        for e in self.graph.out_edges(v).unwrap_or_default() {
            if self.stack.contains(&e.w) || self.was_reversed(v, &e) {
                self.fas.push(e);
            } else {
                self.dfs(&e.w);
            }
        }
        self.stack.remove(v);
    }
    /// The previous layout drew this edge backwards, and its target is reached without it.
    fn was_reversed(&self, v: &Name, e: &Edge) -> bool {
        let Some(old) = self.old else { return false };
        let rank = |v: &str| old.node(v).map_or(f64::NAN, |n| num(n.get().rank));
        rank(v) > rank(&e.w) && is_reached_from_start_without_edge(self.graph, &e.w, e)
    }
}

fn dfs_fas(graph: &Graph, old: Option<&Graph>) -> Vec<Edge> {
    let mut search = Search { graph, old, fas: Vec::new(), stack: HashSet::new(), visited: HashSet::new() };
    for v in graph.sources().iter().chain(&graph.nodes()) {
        search.dfs(v);
    }
    search.fas
}

/// Puts the reversed edges back.
pub fn undo(graph: &mut Graph) -> Result<()> {
    for e in graph.edges() {
        let label = edge(graph, &e);
        if !label.get().reversed {
            continue;
        }
        graph.remove_edge_obj(&e);
        let forward_name = {
            let mut label = label.get_mut();
            label.reversed = false;
            label.forward_name.take()
        };
        graph.put_edge(&e.w, &e.v, forward_name.as_deref(), Some(Some(label)))?;
    }
    Ok(())
}

fn is_reached_from_start_without_edge(graph: &Graph, start: &Name, ignored: &Edge) -> bool {
    fn reverse_dfs(graph: &Graph, sources: &HashSet<Name>, v: &Name, ignored: &Edge, visited: &mut HashSet<Name>) -> bool {
        if sources.contains(v) {
            return true;
        }
        visited.insert(v.clone());
        graph
            .in_edges(v)
            .unwrap_or_default()
            .iter()
            .any(|e| !(e.v == ignored.v && e.w == ignored.w) && !visited.contains(&e.v) && reverse_dfs(graph, sources, &e.v, ignored, visited))
    }
    reverse_dfs(graph, &graph.sources().into_iter().collect(), start, ignored, &mut HashSet::new())
}
