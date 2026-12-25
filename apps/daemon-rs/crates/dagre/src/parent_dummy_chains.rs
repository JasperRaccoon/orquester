//! Port of dagre/lib/parent-dummy-chains.ts: each dummy of a chain goes into the cluster its rank passes through.
use crate::graphlib::GRAPH_NODE;
use crate::js::{Name, num};
use crate::types::{Graph, label, node};
use rt_core::Result;
use std::collections::HashMap;

/// The low and lim numbers of a postorder walk of the hierarchy.
type Postorder = HashMap<Name, (usize, usize)>;

pub fn parent_dummy_chains(graph: &mut Graph) -> Result<()> {
    let numbers = postorder(graph);
    let chains = label(graph).get().dummy_chains.clone().unwrap_or_default();
    for mut v in chains {
        let Some(edge) = node(graph, &v).get().edge_obj.clone() else { continue };
        let (path, lca) = find_path(graph, &numbers, &edge.v, &edge.w);
        let mut at = 0;
        let mut ascending = true;
        while v != edge.w {
            let rank = num(node(graph, &v).get().rank);
            let bound = |cluster: &Option<Name>, max: bool| {
                let label = node(graph, cluster.as_deref().unwrap_or(GRAPH_NODE));
                num(if max { label.get().max_rank } else { label.get().min_rank })
            };
            if ascending {
                while path.get(at).is_some_and(|p| *p != lca && bound(p, true) < rank) {
                    at += 1;
                }
                if path.get(at).is_none_or(|p| *p == lca) {
                    ascending = false;
                }
            }
            if !ascending {
                while path.get(at + 1).is_some_and(|p| bound(p, false) <= rank) {
                    at += 1;
                }
            }
            if let Some(Some(parent)) = path.get(at) {
                graph.set_parent(&v, Some(parent))?;
            }
            let Some(next) = graph.successors(&v).and_then(|s| s.first().cloned()) else { break };
            v = next;
        }
    }
    Ok(())
}

/// The clusters from `v` up to the lowest common ancestor and down to `w`, and that ancestor (`None`: the root).
fn find_path(graph: &Graph, numbers: &Postorder, v: &Name, w: &Name) -> (Vec<Option<Name>>, Option<Name>) {
    let of = |v: &Name| numbers.get(v).copied().unwrap_or_default();
    let low = of(v).0.min(of(w).0);
    let lim = of(v).1.max(of(w).1);
    let mut path = Vec::new();
    let mut parent = Some(v.clone());
    loop {
        parent = parent.and_then(|p| graph.parent(&p));
        path.push(parent.clone());
        match &parent {
            Some(p) if of(p).0 > low || lim > of(p).1 => {}
            _ => break,
        }
    }
    let lca = parent;
    let mut down = Vec::new();
    let mut parent = graph.parent(w);
    while parent != lca && parent.is_some() {
        let next = parent.as_ref().and_then(|p| graph.parent(p));
        down.push(parent);
        parent = next;
    }
    path.extend(down.into_iter().rev());
    (path, lca)
}

fn postorder(graph: &Graph) -> Postorder {
    fn dfs(graph: &Graph, v: &Name, lim: &mut usize, result: &mut Postorder) {
        let low = *lim;
        graph.children(v).iter().for_each(|child| dfs(graph, child, lim, result));
        result.insert(v.clone(), (low, *lim));
        *lim += 1;
    }
    let (mut lim, mut result) = (0, HashMap::new());
    graph.children(GRAPH_NODE).iter().for_each(|v| dfs(graph, v, &mut lim, &mut result));
    result
}
