//! Port of dagre/lib/order/resolve-conflicts.ts (Forster, "A Fast and Simple Heuristic for Constrained Two-Level
//! Crossing Reduction"): entries whose barycenters break a constraint become one entry.
use super::ConstraintGraph;
use super::barycenter::Barycenter;
use crate::js::{JsMap, Name, truthy};

/// Nodes that stay together; `i` is the lowest original index among them.
#[derive(Clone, Debug)]
pub struct Entry {
    pub vs: Vec<Name>,
    pub i: usize,
    pub center: Option<(f64, f64)>,
}

struct Mapped {
    entry: Entry,
    indegree: usize,
    incoming: Vec<usize>,
    outgoing: Vec<usize>,
    merged: bool,
}

pub fn resolve_conflicts(barycenters: &[Barycenter], constraints: &ConstraintGraph) -> Vec<Entry> {
    let mut mapped: Vec<Mapped> = Vec::with_capacity(barycenters.len());
    let mut by_node: JsMap<usize> = JsMap::new();
    for (i, b) in barycenters.iter().enumerate() {
        let entry = Entry { vs: vec![b.v.clone()], i, center: b.center };
        mapped.push(Mapped { entry, indegree: 0, incoming: Vec::new(), outgoing: Vec::new(), merged: false });
        by_node.insert(b.v.clone(), i);
    }
    for e in constraints.edges() {
        if let (Some(v), Some(w)) = (by_node.get(&e.v), by_node.get(&e.w)) {
            mapped[*w].indegree += 1;
            mapped[*v].outgoing.push(*w);
        }
    }
    let mut sources: Vec<usize> = by_node.values().copied().filter(|i| mapped[*i].indegree == 0).collect();
    let mut entries = Vec::new();
    while let Some(v) = sources.pop() {
        entries.push(v);
        for u in mapped[v].incoming.clone().into_iter().rev() {
            if mapped[u].merged {
                continue;
            }
            if let (Some((u, _)), Some((v, _))) = (mapped[u].entry.center, mapped[v].entry.center) {
                if !(u >= v) {
                    continue;
                }
            }
            merge_entries(&mut mapped, v, u);
        }
        for w in mapped[v].outgoing.clone() {
            mapped[w].incoming.push(v);
            mapped[w].indegree -= 1;
            if mapped[w].indegree == 0 {
                sources.push(w);
            }
        }
    }
    entries.into_iter().filter(|i| !mapped[*i].merged).map(|i| mapped[i].entry.clone()).collect()
}

fn merge_entries(mapped: &mut [Mapped], target: usize, source: usize) {
    let (mut sum, mut total) = (0.0, 0.0);
    for i in [target, source] {
        if let Some((center, weight)) = mapped[i].entry.center.filter(|(_, weight)| truthy(Some(*weight))) {
            sum += center * weight;
            total += weight;
        }
    }
    mapped[source].merged = true;
    let mut vs = mapped[source].entry.vs.clone();
    let source_index = mapped[source].entry.i;
    let target = &mut mapped[target].entry;
    vs.append(&mut target.vs);
    target.vs = vs;
    target.center = Some((sum / total, total));
    target.i = target.i.min(source_index);
}
