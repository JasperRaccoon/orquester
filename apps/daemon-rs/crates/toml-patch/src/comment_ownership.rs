//! Port of `comment-ownership.ts`: which comments belong to which key, table or element, so that they are removed and
//! moved with it.
//!
//! R1: a comment on a member's last line (or inside its lines) is its own. R2: so is the block of comments directly
//! above it. R3: a blank line severs that block. R4: a trailing block with nothing below is pinned. R5: a block at the
//! end of a table that sits directly above the next header belongs to that header. R6: a commented-out entry
//! (`# key = 1`) of another key is not owned.
use crate::cst::Node;
use crate::js::{is_ws, trim_end};
use crate::location::{Location, Position, Span, pos, span};
use crate::utils::re;
use crate::writer::{
    InsertOptions, add_exit_offset, apply_writes, exit_offset, insert_at, insert_with, per_line, recalc_container_end,
    remove, shift_node, zero_exit_offset,
};
use rt_core::Result;

macro_rules! key_path {
    () => {
        r#"(?:[\w-]+|"[^"]*"|'[^']*')(?:\s*\.\s*(?:[\w-]+|"[^"]*"|'[^']*'))*"#
    };
}

/// `# key = value` with a single-token value (so not prose), `# [table]` or `# [[array]]`.
pub(crate) fn is_commented_out_entry(comment: &Node) -> bool {
    let raw = comment.raw();
    re!(concat!(
        r"^#\s*",
        key_path!(),
        r#"\s*=\s*(?:"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|"""[\s\S]*?"""|'''[\s\S]*?'''|[^\s#]+)\s*$"#
    ))
    .find(&raw)
    .is_some()
        || is_commented_out_header(&raw)
}
pub(crate) fn is_commented_out_header(raw: &str) -> bool {
    re!(concat!(r"^#\s*\[\[?\s*", key_path!(), r"\s*\]\]?\s*$")).find(raw).is_some()
}
/// The `# key =` a comment starts with.
pub(crate) fn commented_out_key_value(raw: &str) -> Option<&str> {
    re!(concat!(r"^#\s*", key_path!(), r"\s*=")).find(raw).map(|m| &raw[m.range()])
}

/// A `#` outside quotes after the `=`: `# key = val # note`.
fn has_inline_comment_after_value(raw: &str) -> bool {
    let Some((_, value)) = raw.split_once('=') else { return false };
    let (mut double, mut single) = (false, false);
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' if !single => double = !double,
            '\'' if !double => single = !single,
            '#' if !double && !single => return true,
            _ => {}
        }
    }
    false
}

/// Whether the comment reads enough like an entry to sever ownership; also with a trailing note or a short value.
fn looks_like_kv(comment: &Node) -> bool {
    let raw = comment.raw();
    if is_commented_out_entry(comment) {
        return true;
    }
    if commented_out_key_value(&raw).is_none() {
        return false;
    }
    let words = |text: &str| text.split(is_ws).filter(|w| !w.is_empty()).count();
    has_inline_comment_after_value(&raw) || raw.split_once('=').is_none_or(|(_, value)| words(value) <= 3)
}

/// The first key segment of `# key = val`.
fn commented_out_first_key(raw: &str) -> Option<String> {
    let entry = commented_out_key_value(raw)?.strip_prefix('#')?.trim_start_matches(is_ws);
    let key = trim_end(entry.split('=').next().unwrap_or(""));
    let key = key.split('.').next().unwrap_or("");
    let quoted = |q: char| key.starts_with(q) && key.ends_with(q);
    let key = if quoted('"') || quoted('\'') { if key.len() < 2 { "" } else { &key[1..key.len() - 1] } } else { key };
    (!key.is_empty()).then(|| key.to_owned())
}

/// Only a multi-line inline container can have comments hoisted out of it: for a single-line one a trailing comment of
/// the whole row would seem to be inside.
fn is_multiline_inline_container(node: &Node) -> bool {
    node.is_inline() && node.is_multiline()
}

#[derive(Clone)]
pub(crate) struct Group {
    /// The key-value, section or element; `None` for a pinned block of comments.
    pub member: Option<Node>,
    /// First key segment of the member.
    pub key: Option<String>,
    /// Every node of the group, in order.
    pub items: Vec<Node>,
    pub start_line: i64,
    /// The furthest line, which is not the last item's when comments were hoisted.
    pub end_line: i64,
}

fn pinned(items: Vec<Node>) -> Option<Group> {
    let (start_line, end_line) = (items.first()?.start().line, items.last()?.end().line);
    Some(Group { member: None, key: None, items, start_line, end_line })
}

pub(crate) fn member_key(member: &Node) -> Option<String> {
    let node = if member.is_inline_item() { member.it() } else { member.clone() };
    if node.is_kv() || (member == &node && node.is_section()) { node.path().first().cloned() } else { None }
}

/// The scan both kinds of containers share; `items` in line order.
fn scan_groups(
    items: &[Node],
    header_end_line: i64,
    may_lead: &dyn Fn(&Node) -> bool,
    key_of: &dyn Fn(&Node) -> Option<String>,
) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut last_member_end = header_end_line;
    let mut current: Option<usize> = None;
    let mut run: Vec<Node> = Vec::new();

    for item in items {
        let start = item.start().line;
        if item.is_comment() {
            if start <= last_member_end {
                match current.and_then(|i| groups.get_mut(i)) {
                    Some(group) => {
                        group.items.push(item.clone());
                        group.end_line = group.end_line.max(item.end().line);
                    }
                    // The container's own header owns it: it never travels with a row.
                    None => groups.extend(pinned(vec![item.clone()])),
                }
                continue;
            }
            if run.last().is_some_and(|last| start != last.end().line + 1) {
                groups.extend(pinned(std::mem::take(&mut run)));
            }
            run.push(item.clone());
            continue;
        }

        let key = key_of(item);
        let mut leading = Vec::new();
        if run.last().is_some_and(|last| last.end().line + 1 == start) && may_lead(item) {
            // Only the comments after the last entry of another key are owned.
            let barrier = key.as_ref().and_then(|key| {
                run.iter().rposition(|c| {
                    looks_like_kv(c) && commented_out_first_key(&c.raw()).is_some_and(|other| other != *key)
                })
            });
            if let Some(barrier) = barrier {
                groups.extend(pinned(run.drain(..=barrier).collect()));
            }
            leading = std::mem::take(&mut run);
        } else {
            groups.extend(pinned(std::mem::take(&mut run)));
        }

        leading.push(item.clone());
        current = Some(groups.len());
        last_member_end = item.end().line;
        groups.push(Group {
            member: Some(item.clone()),
            key,
            start_line: leading.first().map_or(start, |f| f.start().line),
            items: leading,
            end_line: last_member_end,
        });
    }
    groups.extend(pinned(run));
    groups
}

/// The ownership groups of the document or a section, in order. Members failing `may_lead` own no comments above them.
pub(crate) fn resolve_groups_with(
    container: &Node,
    may_lead: &dyn Fn(&Node) -> bool,
    key_of: &dyn Fn(&Node) -> Option<String>,
) -> Vec<Group> {
    let header_end = if container.is_document() { 0 } else { container.k().end().line };
    scan_groups(&container.items(), header_end, may_lead, key_of)
}
pub(crate) fn resolve_groups(container: &Node) -> Vec<Group> {
    resolve_groups_with(container, &|_| true, &member_key)
}

/// The groups of a multi-line inline container, whose comments live in the items of its `host`.
pub(crate) fn resolve_inline_element_groups(container: &Node, host: &Node) -> Vec<Group> {
    let outer = container.loc();
    let at = |p: Position| (p.line, p.column);
    let mut merged = container.items();
    merged.extend(
        host.items()
            .into_iter()
            .filter(|item| item.is_comment() && at(item.start()) >= at(outer.start) && at(item.end()) <= at(outer.end)),
    );
    merged.sort_by_key(|item| at(item.start()));
    scan_groups(&merged, outer.start.line, &|_| true, &member_key)
}

/// The inline item wrapping `target` in its own container.
fn find_wrapper_item(node: &Node, target: &Node) -> Option<Node> {
    if node.is_kv() {
        return find_wrapper_item(&node.v(), target);
    }
    if !node.has_items() {
        return None;
    }
    let items = node.items();
    items.iter().find(|item| item.is_inline_item() && item.it() == *target).cloned().or_else(|| {
        items.iter().find_map(|i| find_wrapper_item(&if i.is_inline_item() { i.it() } else { i.clone() }, target))
    })
}

/// The document or section whose items hold the comments hoisted out of `target`, however deep it is nested.
pub(crate) fn find_host_container(root: &Node, target: &Node) -> Option<Node> {
    fn in_value(value: &Node, target: &Node) -> bool {
        value == target
            || (value.is_kv() && in_value(&value.v(), target))
            || (value.is_inline()
                && value.items_ref().iter().any(|item| item == target || in_value(&item.it(), target)))
    }
    for item in root.items() {
        if item == *target || (item.is_kv() && in_value(&item.v(), target)) {
            return Some(root.clone());
        }
        if item.is_section()
            && let Some(found) = find_host_container(&item, target)
        {
            return Some(found);
        }
    }
    None
}

/// R5 made structural: moves the comments that introduce a section out of the previous section into the document. The
/// text stays the same, but no longer matches what parsing it would give, so only a reorder may start with this.
pub(crate) fn normalize_section_comments(document: &Node) {
    let mut i = 0;
    while let Some(block) = document.at(i) {
        i += 1;
        let Some(next) = document.at(i).filter(|_| block.is_section()) else { continue };
        let Some(run) = trailing_owned_run(&block, &next) else { continue };
        {
            let mut items = block.items_mut();
            let keep = items.len() - run.len();
            items.truncate(keep);
        }
        recalc_container_end(&block);
        let count = run.len();
        document.items_mut().splice(i..i, run);
        i += count;
    }
}

/// R5: the comments at the end of `container` that belong to `next_block`.
fn trailing_owned_run(container: &Node, next_block: &Node) -> Option<Vec<Node>> {
    let last = resolve_groups(container).pop().filter(|g| g.member.is_none())?;
    let adjacent = last.end_line + 1 == next_block.start().line;
    (adjacent && !last.items.iter().all(is_commented_out_entry)).then_some(last.items)
}

fn detach(container: &Node, item: &Node) {
    if let Some(index) = container.index_of(item) {
        container.items_mut().remove(index);
    }
}

/// Removes `member` from `parent` with every comment it owns.
pub(crate) fn remove_member(root: &Node, parent: &Node, member: &Node) -> Result<()> {
    if parent.is_document() && member.is_section() {
        let previous = parent.index_of(member).and_then(|i| i.checked_sub(1)).and_then(|i| parent.at(i));
        if let Some(previous) = previous.filter(Node::is_section) {
            for item in trailing_owned_run(&previous, member).unwrap_or_default() {
                remove(root, &previous, &item, None)?;
            }
        }
    }

    if parent.is_document() || parent.is_section() {
        let group = resolve_groups(parent).into_iter().find(|g| g.member.as_ref() == Some(member));
        if let Some(group) = group {
            let member_index = group.items.iter().position(|i| i == member).unwrap_or(0);
            for (i, item) in group.items.iter().enumerate() {
                if i > member_index {
                    // Inside the member's own lines, already accounted for: no further offset.
                    detach(parent, item);
                } else if parent.index_of(item).is_some() {
                    remove(root, parent, item, None)?;
                }
            }
            return Ok(());
        }
    }

    if is_multiline_inline_container(parent)
        && root.is_document()
        && let Some(host) = find_host_container(root, parent)
    {
        let group =
            resolve_inline_element_groups(parent, &host).into_iter().find(|g| g.member.as_ref() == Some(member));
        if let Some(group) = group {
            // The comments sit in the host, whose offsets do not reach the rows left in `parent`: detach them and
            // stretch the member over their lines, so that one removal accounts for the whole height.
            for comment in group.items.iter().filter(|i| *i != member) {
                detach(&host, comment);
            }
            if let (true, Some(first), Some(last)) = (group.items.len() > 1, group.items.first(), group.items.last()) {
                member.set_loc(Location { start: first.start(), end: last.end() });
            }
            remove(root, parent, member, Some(&host))?;
            // `remove` pre-compensates surviving comments for an offset only applied here; the next change must
            // not read them in between.
            apply_writes(root);
            return Ok(());
        }
    }
    remove(root, parent, member, None)
}

/// A descendant whose columns a rigid move must not change.
struct Anchored {
    node: Node,
    loc: Location,
    end_only: bool,
    equals: Option<i64>,
}

/// The descendants that start below the first line of a moved node: they are indented from the line start.
fn collect_anchored(container: &Node, first_line: i64, out: &mut Vec<Anchored>) {
    if !container.has_items() {
        return;
    }
    let anchor = |node: &Node, end_only: bool, equals: Option<i64>| Anchored {
        node: node.clone(),
        loc: node.loc(),
        end_only,
        equals,
    };
    let end_is_anchored = |node: &Node| node.end().line > first_line && node.is_multiline();
    for item in container.items() {
        let below = item.start().line > first_line;
        if below {
            out.push(anchor(&item, false, None));
        }
        // The wrapper's end, where its comma goes, follows the element's own end.
        if end_is_anchored(&item) {
            out.push(anchor(&item, true, None));
        }
        if item.is_inline_item() {
            let inner = item.it();
            if below {
                let kv = inner.is_kv();
                out.push(anchor(&inner, false, kv.then(|| inner.equals.get())));
                if kv {
                    out.push(anchor(&inner.k(), false, None));
                    out.push(anchor(&inner.v(), false, None));
                }
            }
            if end_is_anchored(&inner) {
                out.push(anchor(&inner, true, None));
            }
            collect_anchored(&inner, first_line, out);
        } else if item.has_items() {
            collect_anchored(&item, first_line, out);
        }
    }
}

/// Whether three or more adjacent items start on one line. A pair is not enough: it also comes from an item following a
/// multi-line one, or from an insert whose offset is pending.
fn shares_lines(root: &Node, items: &[Node]) -> bool {
    let mut run = 1;
    for pair in items.windows(2) {
        let [previous, item] = pair else { continue };
        if item.start().line != previous.start().line {
            run = 1;
        } else if exit_offset(root, previous).is_none() && exit_offset(root, item).is_none() {
            run += 1;
            if run >= 3 {
                return true;
            }
        }
    }
    false
}

/// The container a row holds directly or as its key's value, when it spans lines.
fn multiline_interior(row: &Node) -> Option<Node> {
    let inner = if row.is_inline_item() { row.it() } else { row.clone() };
    let inner = if row.is_inline_item() && inner.is_kv() { inner.v() } else { inner };
    is_multiline_inline_container(&inner).then_some(inner)
}

/// Lays the rows of a multi-line container one after the other again: a rigid shift moved their starts, but not the
/// ends of rows anchored to a multi-line value.
fn realign_interior(inner: &Node, wrapper: Option<&Node>) -> Result<()> {
    let mut anchor: Option<Position> = None;
    for row in inner.items() {
        if let Some(anchor) = anchor {
            let by = span(anchor.line - row.start().line, anchor.column - row.start().column);
            if by.lines != 0 || by.columns != 0 {
                shift_node(&row, by)?;
                if row.is_multiline() {
                    row.lm().end.column -= by.columns;
                    if row.is_inline_item() && row.it().is_multiline() {
                        row.it().lm().end.column -= by.columns;
                    }
                }
                if let Some(interior) = multiline_interior(&row) {
                    realign_interior(&interior, Some(&row))?;
                }
            }
        }
        anchor = Some(pos(row.end().line, row.end().column + 2));
    }
    if let Some(anchor) = anchor {
        inner.set_end(pos(anchor.line, anchor.column - 1));
        if let Some(wrapper) = wrapper.filter(|w| w.end().line == inner.end().line) {
            wrapper.lm().end.column = inner.end().column;
        }
    }
    Ok(())
}

/// Moves `node`, an element of an inline container, to `to_index`; every commented element keeps its comments, which
/// are detached first and follow however far that element shifted.
pub(crate) fn move_inline_element(root: &Node, parent: &Node, node: &Node, to_index: usize) -> Result<()> {
    if is_multiline_inline_container(parent)
        && root.is_document()
        && let Some(host) = find_host_container(root, parent)
    {
        return move_multiline_element(root, parent, node, to_index, &host);
    }

    // The offsets of `remove` and `insert` do not quite cancel over consecutive moves: restore the gaps inside the
    // brackets.
    let gaps = || {
        let (first, last) = (parent.at(0)?, parent.last_item()?);
        let outer = parent.loc();
        Some((first.start().column - outer.start.column - 1, outer.end.column - 1 - last.end().column))
    };
    let before = gaps();
    remove(root, parent, node, None)?;
    insert_at(root, parent, node, to_index)?;
    apply_writes(root);
    if let (Some((leading, trailing)), Some((new_leading, _))) = (before, gaps()) {
        if let Some(first) = parent.at(0).filter(|_| new_leading != leading) {
            shift_node(&first, span(0, leading - new_leading))?;
        }
        if let (Some((_, new_trailing)), Some(last)) = (gaps(), parent.last_item())
            && new_trailing != trailing
        {
            parent.lm().end.column = last.end().column + 1 + trailing;
        }
    }
    Ok(())
}

fn move_multiline_element(root: &Node, parent: &Node, node: &Node, to_index: usize, host: &Node) -> Result<()> {
    struct Detached {
        owner: Node,
        start: Position,
        comments: Vec<Node>,
    }
    // Judged before the move, which leaves the tail's lines inflated for a while.
    let shared_lines = shares_lines(root, &parent.items());
    let mut detached: Vec<Detached> = Vec::new();
    let mut own: Option<Location> = None;
    let mut inner_end: Option<Position> = None;
    let mut anchored: Vec<Anchored> = Vec::new();

    for group in resolve_inline_element_groups(parent, host) {
        let Some(member) = group.member else { continue };
        let comments: Vec<Node> = group.items.iter().filter(|i| **i != member).cloned().collect();
        if member == *node {
            let loc = node.loc();
            own = Some(loc);
            inner_end = node.is_inline_item().then(|| node.it().end());
            let content = if node.is_inline_item() { node.it() } else { node.clone() };
            collect_anchored(&content, loc.start.line, &mut anchored);
            // Stretched over its comments, so that the removal accounts for their lines.
            if let (false, Some(first), Some(last)) = (comments.is_empty(), group.items.first(), group.items.last()) {
                node.set_loc(Location { start: first.start(), end: last.end() });
            }
        }
        if comments.is_empty() {
            continue;
        }
        for comment in &comments {
            detach(host, comment);
        }
        detached.push(Detached { start: member.start(), owner: member, comments });
    }

    let index = parent.index_of(node);
    let removed_was_last = index.is_some_and(|i| i + 1 == parent.len());
    let previous = index.and_then(|i| i.checked_sub(1)).and_then(|i| parent.at(i));
    // Moved to the front from the line of the item that now follows it: that one's columns go stale too.
    let multiline_to_front =
        to_index == 0 && node.is_multiline() && previous.as_ref().is_some_and(|p| p.start().line == node.start().line);

    remove(root, parent, node, Some(host))?;

    // Removing a multi-line item from the end of a shared-line container mixes its last line with the previous item's:
    // neither that offset nor the one of the insert may survive; the realignment below replaces them.
    let mut cancel_offsets = false;
    if let Some(previous) = previous.filter(|_| removed_was_last && node.is_multiline() && !per_line(parent, None)) {
        cancel_offsets = root.exit_offsets.borrow_mut().remove(&previous.id).is_some();
    }
    // `insert` measures against final positions.
    apply_writes(root);
    insert_with(root, parent, node, InsertOptions { index: Some(to_index), host: Some(host), ..Default::default() })?;
    if cancel_offsets {
        zero_exit_offset(root, node);
    }
    apply_writes(root);

    // The insert moved the node rigidly; below its first line the content's columns are part of the raw text.
    if let Some(own) = own.filter(|_| node.is_multiline()) {
        node.lm().end.column = own.end.column;
        if let Some(end) = inner_end.filter(|_| node.it().is_multiline()) {
            node.it().lm().end.column = end.column;
        }
    }
    for Anchored { node: descendant, loc, end_only, equals } in anchored {
        let mut current = descendant.lm();
        if end_only {
            current.end.column = loc.end.column;
            continue;
        }
        current.start.column = loc.start.column;
        if current.end.line == current.start.line {
            current.end.column = loc.end.column;
        }
        if let Some(equals) = equals {
            descendant.equals.set(equals);
        }
    }

    for Detached { owner, start, comments } in detached {
        let by = span(owner.start().line - start.line, owner.start().column - start.column);
        if let Some(own) = own.filter(|_| owner == *node) {
            let moved = |p: Position| pos(p.line + by.lines, p.column + by.columns);
            node.set_loc(Location { start: moved(own.start), end: moved(own.end) });
        }
        for comment in comments {
            shift_node(&comment, by)?;
            let line = comment.start().line;
            let mut items = host.items_mut();
            let at = items.iter().position(|item| item.start().line > line).unwrap_or(items.len());
            items.insert(at, comment);
        }
    }

    if shared_lines || multiline_to_front {
        realign_tail(root, parent, node)?;
    }
    Ok(())
}

/// Lays every item after the moved `node` right behind the previous one: the offsets assume that the next sibling sits
/// at the column of the node's first line.
fn realign_tail(root: &Node, container: &Node, node: &Node) -> Result<()> {
    let mut anchor: Option<Position> = None;
    for item in container.items() {
        if item == *node {
            anchor = Some(pos(node.end().line, node.end().column + 2));
            continue;
        }
        let Some(at) = anchor else { continue };
        let by: Span = span(at.line - item.start().line, at.column - item.start().column);
        if by.lines != 0 || by.columns != 0 {
            shift_node(&item, by)?;
            if let Some(interior) = multiline_interior(&item) {
                realign_interior(&interior, item.is_inline_item().then_some(&item))?;
            }
        }
        // The move may have inflated a multi-line string's end line: its text has the real one.
        let mut end_line = item.end().line;
        let inner = if item.is_inline_item() { item.it() } else { item.clone() };
        if inner.is_string() && inner.is_multiline() {
            end_line = inner.start().line + inner.raw().matches('\n').count() as i64;
            inner.lm().end.line = end_line;
            item.lm().end.line = end_line;
        }
        anchor = Some(pos(end_line, item.end().column + 2));
    }
    let Some(anchor) = anchor else { return Ok(()) };
    let before = container.end();
    let end = pos(anchor.line, anchor.column - 1);
    container.set_end(end);
    let wrapper = find_wrapper_item(root, container);
    if let Some(wrapper) = &wrapper {
        wrapper.set_end(end);
    }
    // What follows the container was placed by the offsets just replaced: it follows the new end.
    let by = span(end.line - before.line, end.column - before.column);
    if by.lines != 0 || by.columns != 0 {
        add_exit_offset(root, wrapper.as_ref().unwrap_or(container), by);
    }
    Ok(())
}
