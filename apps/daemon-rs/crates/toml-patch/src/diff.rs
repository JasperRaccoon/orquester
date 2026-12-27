//! Port of `diff.ts`: the changes that turn one value into another.
use crate::find_by_path::{Path, PathPart};
use crate::utils::{dates_equal, same_number, stable_stringify};
use crate::value::{TomlTable, TomlValue};
use indexmap::IndexMap;
use rt_core::Result;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Change {
    /// `before`: the existing sibling key the new member goes before.
    Add {
        path: Path,
        before: Option<String>,
    },
    Edit {
        path: Path,
    },
    /// `source`: an array remove whose index refers to the original array.
    Remove {
        path: Path,
        source: bool,
    },
    Move(Move),
    Rename {
        path: Path,
        from: String,
        to: String,
    },
}

/// `key` is present only for object-key moves (`updateOrder`): the child to place.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Move {
    pub path: Path,
    pub from: usize,
    pub to: usize,
    pub key: Option<String>,
}

impl Change {
    pub fn path(&self) -> &Path {
        match self {
            Self::Add { path, .. } | Self::Edit { path } | Self::Remove { path, .. } | Self::Rename { path, .. } => {
                path
            }
            Self::Move(m) => &m.path,
        }
    }
    pub fn is_add(&self) -> bool {
        matches!(self, Self::Add { .. })
    }
    pub fn is_edit(&self) -> bool {
        matches!(self, Self::Edit { .. })
    }
    pub fn is_remove(&self) -> bool {
        matches!(self, Self::Remove { .. })
    }
    pub fn is_move(&self) -> bool {
        matches!(self, Self::Move(_))
    }
    pub fn is_rename(&self) -> bool {
        matches!(self, Self::Rename { .. })
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct DiffOptions<'a> {
    /// Emits Moves so that keys end up in `after`'s order; without it a pure key permutation has no changes.
    pub update_order: bool,
    /// The object whose key order is the caller's requested order.
    pub order_source: Option<&'a TomlTable>,
}

/// `path.concat(part)`.
pub(crate) fn concat(path: &[PathPart], part: PathPart) -> Path {
    let mut out = path.to_vec();
    out.push(part);
    out
}

pub(crate) fn diff(
    before: &TomlValue,
    after: &TomlValue,
    path: &[PathPart],
    options: DiffOptions,
) -> Result<Vec<Change>> {
    let edit = || Ok(vec![Change::Edit { path: path.to_vec() }]);
    match (before, after) {
        // -nan and nan differ only in the sign bit, which TOML spells.
        (TomlValue::Number(a), TomlValue::Number(b))
            if same_number(*a, *b) || (a.is_nan() && b.is_nan() && a.is_sign_negative() == b.is_sign_negative()) =>
        {
            Ok(Vec::new())
        }
        (TomlValue::Date(a), TomlValue::Date(b)) => {
            if dates_equal(a, b)? {
                Ok(Vec::new())
            } else {
                edit()
            }
        }
        (TomlValue::Array(a), TomlValue::Array(b)) => compare_arrays(a, b, path, options),
        (TomlValue::Table(a), TomlValue::Table(b)) => compare_objects(a, b, path, options),
        (TomlValue::Number(_), _) | (_, TomlValue::Number(_)) => edit(),
        (a, b) if a == b => Ok(Vec::new()),
        _ => edit(),
    }
}

/// `orderSource` at `path`, when it is an object there.
fn order_object<'a>(options: DiffOptions<'a>, path: &[PathPart]) -> Option<&'a TomlTable> {
    let mut parts = path.iter();
    let root = options.order_source?;
    let Some(first) = parts.next() else { return Some(root) };
    let mut node = root.get(&first.to_string())?;
    for part in parts {
        node = match node {
            TomlValue::Table(t) => t.get(&part.to_string())?,
            TomlValue::Array(a) => a.get(part.to_string().parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    node.as_table()
}

fn group_by_value<'a>(
    keys: &[&'a String],
    stables: &'a [String],
    exclude: &HashSet<&String>,
) -> IndexMap<&'a str, Vec<&'a String>> {
    let mut groups: IndexMap<&str, Vec<&String>> = IndexMap::new();
    for (key, stable) in keys.iter().zip(stables) {
        if !exclude.contains(*key) {
            groups.entry(stable).or_default().push(key);
        }
    }
    groups
}

fn compare_objects(
    before: &TomlTable,
    after: &TomlTable,
    path: &[PathPart],
    options: DiffOptions,
) -> Result<Vec<Change>> {
    let mut changes: Vec<Change> = Vec::new();
    let before_keys: Vec<&String> = before.keys().collect();
    let before_stable = before.values().map(stable_stringify).collect::<Result<Vec<_>>>()?;
    let after_keys: Vec<&String> = after.keys().collect();
    let after_stable = after.values().map(stable_stringify).collect::<Result<Vec<_>>>()?;
    let after_index: HashMap<&String, usize> = after_keys.iter().enumerate().map(|(i, k)| (*k, i)).collect();
    let before_key_set: HashSet<&String> = before_keys.iter().copied().collect();
    let after_key_set: HashSet<&String> = after_keys.iter().copied().collect();

    // Value equality is the only signal of a rename. Keys sharing a value are paired off in order, one to one, so that
    // no two sources claim the same target; leftovers are plain removes or adds. Keys on both sides take no part.
    let disappeared = group_by_value(&before_keys, &before_stable, &after_key_set);
    let appeared = group_by_value(&after_keys, &after_stable, &before_key_set);
    let mut renamed: HashMap<&String, &String> = HashMap::new();
    let mut rename_sources: HashMap<&String, &String> = HashMap::new();
    for (value, sources) in &disappeared {
        for (source, target) in sources.iter().zip(appeared.get(value).into_iter().flatten()) {
            renamed.insert(source, target);
            rename_sources.insert(target, source);
        }
    }

    // Changes, renames and removals.
    let direct_edits_from = |index: usize, key: &String| -> Result<Vec<Change>> {
        let (a, b) = (&before[key], &after[key]);
        let non_finite = |v: &TomlValue| v.as_f64().is_some_and(|n| !n.is_finite());
        if options.update_order
            || non_finite(a)
            || non_finite(b)
            || after_index.get(key).and_then(|i| after_stable.get(*i)) != before_stable.get(index)
        {
            return diff(a, b, &concat(path, PathPart::Key(key.clone())), options);
        }
        Ok(Vec::new())
    };
    for (index, key) in before_keys.iter().copied().enumerate() {
        if after_key_set.contains(key) {
            changes.extend(direct_edits_from(index, key)?);
        } else if let Some(to) = renamed.get(key) {
            changes.push(Change::Rename { path: path.to_vec(), from: key.clone(), to: (*to).clone() });
        } else {
            changes.push(Change::Remove { path: concat(path, PathPart::Key(key.clone())), source: false });
        }
    }

    // Additions: normally appended, but anchored before the next requested member that already has a slot. A rename
    // runs in place, so its old key is the anchor.
    let requested = order_object(options, path);
    for key in &after_keys {
        if before_key_set.contains(*key) || rename_sources.contains_key(*key) {
            continue;
        }
        let anchor = requested.and_then(|order| {
            let from = order.get_index_of(*key).map_or(0, |i| i + 1);
            order.keys().skip(from).find_map(|target| {
                rename_sources.get(target).copied().or_else(|| before_key_set.get(target).copied()).cloned()
            })
        });
        changes.push(Change::Add { path: concat(path, PathPart::Key((*key).clone())), before: anchor });
    }

    // Direct adds and renames go in the requested order, so that an added dotted member can land before a renamed
    // sibling.
    if options.order_source.is_some() {
        let position = |key: &str| -> i64 {
            let found = match requested {
                Some(order) => order.keys().filter(|k| after_key_set.contains(k)).position(|k| k == key),
                None => after_keys.iter().position(|k| *k == key),
            };
            found.map_or(-1, |i| i as i64)
        };
        let mut slots = Vec::new();
        let mut direct = Vec::new();
        for (i, change) in changes.iter().enumerate() {
            let key = match change {
                Change::Add { path: p, .. } if p.len() == path.len() + 1 => p.last().map(ToString::to_string),
                Change::Rename { path: p, to, .. } if p.len() == path.len() => Some(to.clone()),
                _ => None,
            };
            if let Some(key) = key {
                slots.push(i);
                direct.push((position(&key), change.clone()));
            }
        }
        if slots.len() > 1 {
            direct.sort_by_key(|(at, _)| *at);
            for (slot, (_, change)) in slots.into_iter().zip(direct) {
                changes[slot] = change;
            }
        }
    }

    // Order: predict the key order once the changes above are applied, then emit a Move wherever it and the target
    // disagree, splicing the prediction to match.
    if options.update_order {
        let mut sim: Vec<&String> = Vec::new();
        for key in &before_keys {
            let kept = if after_key_set.contains(*key) { Some(*key) } else { renamed.get(*key).copied() };
            if let Some(kept) = kept.filter(|k| !sim.contains(k)) {
                sim.push(kept);
            }
        }
        for key in &after_keys {
            if !sim.contains(key) {
                sim.push(key);
            }
        }
        for (to, key) in after_keys.iter().enumerate() {
            if sim.get(to) == Some(key) {
                continue;
            }
            let Some(from) = sim.iter().position(|k| k == key) else { continue };
            changes.push(Change::Move(Move { path: path.to_vec(), from, to, key: Some((*key).clone()) }));
            let key = sim.remove(from);
            sim.insert(to.min(sim.len()), key);
        }
    }
    Ok(changes)
}

/// Whether a value is likely written over several lines: a nested container is itself evidence.
fn has_multiline_value(value: &TomlValue) -> bool {
    match value {
        TomlValue::String(s) => s.contains('\n'),
        TomlValue::Array(a) => !a.is_empty(),
        TomlValue::Table(t) => {
            t.values().any(|v| matches!(v, TomlValue::Table(_) | TomlValue::Array(_) | TomlValue::Date(_)))
                || t.values().any(has_multiline_value)
        }
        _ => false,
    }
}

fn has_mixed_string_and_object(values: &[TomlValue]) -> bool {
    values.len() > 4 && values.iter().any(|v| v.as_str().is_some()) && values.iter().any(TomlValue::is_table)
}

fn compare_arrays(
    before: &[TomlValue],
    after: &[TomlValue],
    path: &[PathPart],
    options: DiffOptions,
) -> Result<Vec<Change>> {
    let mut changes: Vec<Change> = Vec::new();
    let mut before_stable = before.iter().map(stable_stringify).collect::<Result<Vec<_>>>()?;
    let after_stable = after.iter().map(stable_stringify).collect::<Result<Vec<_>>>()?;

    // The writer loses multiline content when elements are relocated; for such arrays a true deletion is resolved in
    // place instead of drifting right through a chain of Moves.
    let layout_sensitive = before.iter().any(has_multiline_value)
        || after.iter().any(has_multiline_value)
        || has_mixed_string_and_object(before)
        || has_mixed_string_and_object(after);

    // The values, mutated in lockstep with `before_stable`: after a Move an index holds another element.
    let mut before_sim: Vec<&TomlValue> = before.iter().collect();
    // Elements already removed. Remove paths are indices in the original array, as same-array removes are applied in
    // descending order.
    let mut removed_before: usize = 0;
    let mut add_emitted = false;

    let at = |index: usize| concat(path, PathPart::Index(index));
    let remove = |index: usize, removed_before: usize, add_emitted: bool| Change::Remove {
        path: at(index + removed_before),
        source: !add_emitted || removed_before > 0,
    };
    // More copies of the value survive in `before`'s unmatched suffix than `after` demands: this one is gone.
    let is_surplus = |before_stable: &[String], index: usize| {
        let Some(value) = before_stable.get(index) else { return false };
        let count = |list: &[String]| list.iter().skip(index).filter(|v| *v == value).count();
        count(before_stable) > count(&after_stable)
    };

    let mut index = 0;
    while let (Some(value), Some(after_value)) = (after_stable.get(index), after.get(index)) {
        let overflow = index >= before_stable.len();
        if before_stable.get(index) == Some(value) {
            index += 1;
            continue;
        }
        let from = before_stable.iter().skip(index + 1).position(|v| v == value).map(|i| i + index + 1);
        if let Some(from) = from {
            let surplus = is_surplus(&before_stable, index);
            // Absent from `after` (or a surplus copy) while the wanted value sits later: a deletion in place.
            if (layout_sensitive && (surplus || !after_stable.contains(&before_stable[index])))
                || (removed_before > 0 && surplus)
            {
                changes.push(remove(index, removed_before, add_emitted));
                before_stable.remove(index);
                before_sim.remove(index);
                removed_before += 1;
                continue;
            }
            // After an in-place removal the wanted value is not relocated: a fresh copy is added. It shifts the later
            // elements back, cancelling one unit of the removal shift.
            if layout_sensitive && removed_before > 0 {
                changes.push(Change::Add { path: at(index), before: None });
                add_emitted = true;
                before_stable.insert(index, value.clone());
                before_sim.insert(index, after_value);
                removed_before -= 1;
                index += 1;
                continue;
            }
            changes.push(Change::Move(Move { path: path.to_vec(), from, to: index, key: None }));
            let stable = before_stable.remove(from);
            before_stable.insert(index, stable);
            let moved = before_sim.remove(from);
            before_sim.insert(index, moved);
            index += 1;
            continue;
        }

        if !overflow && is_surplus(&before_stable, index) {
            // Gone from its position: edited in place.
            changes.extend(diff(before_sim[index], after_value, &at(index), options)?);
            before_stable[index] = value.clone();
            before_sim[index] = after_value;
            index += 1;
            continue;
        }

        changes.push(Change::Add { path: at(index), before: None });
        add_emitted = true;
        before_stable.insert(index, value.clone());
        before_sim.insert(index, after_value);
        removed_before = removed_before.saturating_sub(1);
        index += 1;
    }

    for i in after_stable.len()..before_stable.len() {
        changes.push(remove(i, removed_before, add_emitted));
    }
    Ok(changes)
}
