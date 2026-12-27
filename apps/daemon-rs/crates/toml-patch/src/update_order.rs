//! Port of `update-order.ts`: reorders keys, sections and table rows, with their comments, to match object-key moves.
use crate::comment_ownership::{Group, member_key, normalize_section_comments, resolve_groups_with};
use crate::cst::{Node, NodeSet};
use crate::diff::Move;
use crate::find_by_path::{PathPart, join_path, try_find_by_path};
use crate::js::warn;
use crate::location::span;
use crate::writer::{recalc_container_end, shift_node};
use rt_core::Result;

/// An orderable unit of a container: a group, or consecutive groups of one key (the entries of an array of tables,
/// `[a]` and its `[a.sub]`) moving as a block.
#[derive(Clone)]
struct Unit {
    /// `None` for a pinned block.
    key: Option<String>,
    member: bool,
    section: bool,
    /// Pinned blocks and keys with non-consecutive units stay exactly where they are.
    movable: bool,
    start_line: i64,
    end_line: i64,
    items: Vec<Node>,
}

fn build_units(groups: Vec<Group>) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    for group in groups {
        let member = group.member.is_some();
        if let Some(previous) = units.last_mut().filter(|u| u.member && group.key.is_some() && u.key == group.key) {
            previous.end_line = group.end_line;
            previous.items.extend(group.items);
            continue;
        }
        units.push(Unit {
            member,
            section: group.member.is_some_and(|m| m.is_section()),
            movable: member && group.key.is_some(),
            key: group.key,
            start_line: group.start_line,
            end_line: group.end_line,
            items: group.items,
        });
    }
    let repeated: Vec<bool> = units
        .iter()
        .map(|u| u.movable && units.iter().filter(|other| other.member && other.key == u.key).count() > 1)
        .collect();
    for (unit, repeated) in units.iter_mut().zip(repeated) {
        unit.movable &= !repeated;
    }
    units
}

/// Replays the moves on the current order.
fn compute_target_order(mut order: Vec<String>, moves: &[&Move]) -> Vec<String> {
    for (key, to) in moves.iter().filter_map(|m| m.key.as_ref().map(|key| (key, m.to))) {
        let Some(from) = order.iter().position(|k| k == key) else { continue };
        let to = to.min(order.len() - 1);
        if from != to {
            let key = order.remove(from);
            order.insert(to, key);
        }
    }
    order
}

fn describe_move_path(m: &Move) -> String {
    let mut path = join_path(&m.path);
    if !m.path.is_empty() {
        path.push('.');
    }
    path + m.key.as_deref().unwrap_or("")
}

/// The document or section a move targets; `dotted_prefix` when the moved members are dotted keys inside it.
struct Resolved {
    container: Node,
    dotted_prefix: Option<Vec<String>>,
}

fn keys_of(path: &[PathPart]) -> Option<Vec<String>> {
    path.iter().map(|p| p.as_key().map(str::to_owned)).collect()
}

/// A dotted key added by this patch, in any container, whose full path is the moved one.
fn resolve_implicit_dotted_container(
    document: &Node,
    path: &[PathPart],
    key: &str,
    eligible: &NodeSet,
) -> Option<Resolved> {
    let mut target = keys_of(path)?;
    target.push(key.to_owned());
    let mut candidates = vec![(document.clone(), Vec::new())];
    candidates.extend(document.items().into_iter().filter(Node::is_section).map(|s| (s.clone(), s.path().to_vec())));
    candidates.into_iter().find_map(|(container, prefix)| {
        let found =
            container.items().into_iter().filter(|i| i.is_kv() && !eligible.contains(&i.id)).find_map(|item| {
                let key = item.path();
                let full = key.len() > 1 && [&prefix[..], &key[..]].concat() == target;
                full.then(|| key[..key.len() - 1].to_vec())
            })?;
        Some(Resolved { container, dotted_prefix: Some(found) })
    })
}

fn resolve_container(document: &Node, path: &[PathPart], key: &str, eligible: &NodeSet) -> Option<Resolved> {
    let whole = |container: Node| Some(Resolved { container, dotted_prefix: None });
    if path.is_empty() {
        return whole(document.clone());
    }
    let mut node = try_find_by_path(document, path)?;
    if node.is_kv() {
        node = node.v();
    }
    if node.has_item() {
        node = node.it();
    }
    if node.is_document() || node.is_section() {
        return whole(node);
    }
    if let Some(implicit) = resolve_implicit_dotted_container(document, path, key, eligible) {
        return Some(implicit);
    }

    // A dotted key inside an entry of an array of tables: find the entry, then its row.
    let index = path.iter().rposition(|p| p.as_index().is_some())?;
    let prefix = keys_of(&path[index + 1..]).filter(|p| !p.is_empty())?;
    let entry = try_find_by_path(document, &path[..=index]).filter(Node::is_table_array)?;
    let mut target = prefix.clone();
    target.push(key.to_owned());
    let has_target = entry.items_ref().iter().any(|i| i.is_kv() && *i.path() == target);
    has_target.then_some(Resolved { container: entry, dotted_prefix: Some(prefix) })
}

/// Whether the move targets an inline item this patch just added.
fn is_new_move_target(document: &Node, m: &Move, key: &str, eligible: &NodeSet) -> bool {
    let mut path = m.path.clone();
    path.push(PathPart::Key(key.to_owned()));
    try_find_by_path(document, &path).is_some_and(|t| t.is_inline_item() && !eligible.contains(&t.id))
}

fn apply_container_moves(
    target: &Resolved,
    moves: &[Move],
    eligible: &NodeSet,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let container = &target.container;
    let may_lead = |node: &Node| eligible.contains(&node.id);
    let groups = match &target.dotted_prefix {
        Some(prefix) => resolve_groups_with(container, &may_lead, &|member| {
            let key = member.is_kv().then(|| member.path())?;
            (key.len() == prefix.len() + 1 && key.starts_with(prefix)).then(|| key[prefix.len()].clone())
        }),
        None => resolve_groups_with(container, &may_lead, &member_key),
    };
    let units = build_units(groups);
    let movable = |key: &str| units.iter().rfind(|u| u.movable && u.key.as_deref() == Some(key));

    for m in moves {
        let Some(key) = &m.key else { continue };
        if movable(key).is_none() && units.iter().any(|u| u.member && u.key.as_ref() == Some(key)) {
            warnings.push(format!(
                "\"{}\" -- its entries are not contiguous in the document (e.g. the TOML spec's own \"valid but \
                 discouraged\" out-of-order table pattern), so reordering was skipped for it",
                describe_move_path(m)
            ));
        }
    }

    // The indices of a scoped move count only the members under its prefix; every other member takes a slot.
    let current: Vec<String> = units
        .iter()
        .filter(|u| u.member && (u.movable || target.dotted_prefix.is_none()))
        .enumerate()
        .map(|(i, u)| u.key.clone().filter(|_| u.movable).unwrap_or_else(|| format!("\0anchor:{i}")))
        .collect();
    let relevant: Vec<&Move> =
        moves.iter().filter(|m| m.key.as_deref().is_some_and(|k| movable(k).is_some())).collect();
    if relevant.is_empty() {
        return Ok(());
    }
    let order = compute_target_order(current, &relevant);
    let order: Vec<&Unit> = order.iter().filter_map(|k| movable(k)).collect();

    // A root key can never follow a section header: which positions hold which kind is fixed, only the key filling each
    // is chosen.
    let first_section = order.iter().position(|u| u.section).unwrap_or(order.len());
    if order.iter().skip(first_section).any(|u| !u.section) {
        warnings.push(
            "the requested order asked for a root key-value to be positioned after a section header, which TOML \
             cannot represent -- each group (root key-values, section blocks) was reordered to match its own requested \
             relative order instead"
                .into(),
        );
    }
    let mut rows = order.iter().filter(|u| !u.section);
    let mut sections = order.iter().filter(|u| u.section);
    let arranged: Vec<&Unit> = units
        .iter()
        .map(|unit| {
            let next = if !unit.movable {
                None
            } else if unit.section {
                sections.next()
            } else {
                rows.next()
            };
            next.copied().unwrap_or(unit)
        })
        .collect();
    if arranged.iter().zip(&units).all(|(a, b)| std::ptr::eq(*a, b)) {
        return Ok(());
    }

    // The blank lines before a unit belong to the position, not to the unit that ends up there.
    let first_line = if container.is_document() { 1 } else { container.k().end().line };
    let mut cursor = first_line;
    let mut previous_end = first_line - 1;
    for (i, (unit, position)) in arranged.iter().zip(&units).enumerate() {
        let gap = position.start_line - previous_end - 1;
        previous_end = position.end_line;
        let by = if i == 0 { cursor } else { cursor + 1 } + gap - unit.start_line;
        for item in unit.items.iter().filter(|_| by != 0) {
            shift_node(item, span(by, 0))?;
        }
        cursor = unit.end_line + by;
    }
    let items = arranged.iter().flat_map(|u| u.items.iter().cloned()).collect();
    *container.items_mut() = items;
    recalc_container_end(container);
    Ok(())
}

/// Applies the object-key moves; must run after every other change, as it only rearranges what is there.
pub(crate) fn apply_key_order_moves(document: &Node, moves: &[Move], eligible: &NodeSet) -> Result<()> {
    if moves.is_empty() {
        return Ok(());
    }
    // Comments introducing a section must travel with it.
    normalize_section_comments(document);

    // Every requested position that could not be honoured; "did nothing" is the safe failure.
    let mut warnings: Vec<String> = Vec::new();
    let mut targets: Vec<(Resolved, Vec<Move>)> = Vec::new();
    for m in moves {
        let Some(key) = &m.key else { continue };
        let Some(resolved) = resolve_container(document, &m.path, key, eligible) else {
            if !is_new_move_target(document, m, key, eligible) {
                warnings.push(format!(
                    "\"{}\" -- unsupported location for reordering (e.g. a dotted-key implicit table, or an interior \
                     of an inline table/array-of-tables entry)",
                    describe_move_path(m)
                ));
            }
            continue;
        };
        let scope = |r: &Resolved| r.dotted_prefix.as_ref().map_or(String::new(), |p| p.join("\0"));
        let same =
            |(r, _): &&mut (Resolved, Vec<Move>)| r.container == resolved.container && scope(r) == scope(&resolved);
        match targets.iter_mut().find(same) {
            Some((_, bucket)) => bucket.push(m.clone()),
            None => {
                // Grouped by container, in first-seen order.
                let at = targets.iter().rposition(|(r, _)| r.container == resolved.container);
                targets.insert(at.map_or(targets.len(), |i| i + 1), (resolved, vec![m.clone()]));
            }
        }
    }
    for (target, moves) in &targets {
        apply_container_moves(target, moves, eligible, &mut warnings)?;
    }

    if !warnings.is_empty() {
        let mut unique: Vec<String> = Vec::new();
        for warning in warnings {
            if !unique.contains(&warning) {
                unique.push(warning);
            }
        }
        let count = if unique.len() == 1 { "1 entry".to_owned() } else { format!("{} entries", unique.len()) };
        let list: Vec<String> = unique.iter().map(|w| format!("  - {w}")).collect();
        warn(&format!(
            "toml-patch: updateOrder could not honor the requested position for {count}, left unchanged:\n{}",
            list.join("\n")
        ));
    }
    recalc_container_end(document);
    Ok(())
}
