//! Port of dagre/lib/order/sort.ts: by barycenter; entries without one keep their place.
use super::resolve_conflicts::Entry;
use crate::js::{JsMap, Name, num, sort_by, truthy};
use crate::types::{Graph, OldNodes};
use crate::util::compare_by_old_order;

#[derive(Clone, Debug, Default)]
pub struct Sorted {
    pub vs: Vec<Name>,
    /// Barycenter and weight.
    pub center: Option<(f64, f64)>,
}

pub fn sort(entries: Vec<Entry>, reversed_pairs: &JsMap<Entry>, old: Option<&OldNodes>, graph: &Graph, bias_right: bool) -> Sorted {
    let (mut sortable, mut unsortable): (Vec<Entry>, Vec<Entry>) = entries.into_iter().partition(|entry| entry.center.is_some());
    unsortable.sort_by(|a, b| b.i.cmp(&a.i));
    let label = |entry: &Entry| entry.vs.first().and_then(|v| graph.node(v));
    sort_by(&mut sortable, |a, b| {
        let (center_a, center_b) = (num(a.center.map(|c| c.0)), num(b.center.map(|c| c.0)));
        if center_a < center_b {
            return -1.0;
        }
        if center_a > center_b {
            return 1.0;
        }
        let by_old_order = compare_by_old_order(old, label(a).as_ref(), label(b).as_ref());
        if by_old_order != 0.0 {
            return by_old_order;
        }
        let by_index = a.i as f64 - b.i as f64;
        if bias_right { -by_index } else { by_index }
    });

    // The edges taken out as the reverse of another go back in next to it.
    for (key, entry) in reversed_pairs.iter() {
        let at = sortable.iter().position(|entry| entry.vs.first() == Some(key)).map_or(0, |i| i + 1);
        sortable.insert(at, entry.clone());
    }

    let mut sorted = Sorted::default();
    let (mut sum, mut weight, mut index) = (0.0, 0.0, 0);
    consume_unsortable(&mut sorted.vs, &mut unsortable, &mut index);
    for entry in sortable {
        index += entry.vs.len();
        sorted.vs.extend(entry.vs);
        let (center, own_weight) = entry.center.unwrap_or((f64::NAN, f64::NAN));
        sum += center * own_weight;
        weight += own_weight;
        consume_unsortable(&mut sorted.vs, &mut unsortable, &mut index);
    }
    if truthy(Some(weight)) {
        sorted.center = Some((sum / weight, weight));
    }
    sorted
}

fn consume_unsortable(vs: &mut Vec<Name>, unsortable: &mut Vec<Entry>, index: &mut usize) {
    while let Some(entry) = unsortable.pop_if(|entry| entry.i <= *index) {
        vs.extend(entry.vs);
        *index += 1;
    }
}
