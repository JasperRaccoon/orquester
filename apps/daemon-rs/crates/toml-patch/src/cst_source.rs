//! Port of `cst-source.ts`: which source text a node came from, its parent, and whether it was edited.
use crate::cst::{Node, Source};
use crate::location::Position;
use std::cell::RefCell;

thread_local!(static PARENT_LINKS: RefCell<Vec<Node>> = const { RefCell::new(Vec::new()) });

/// Parent links are strong, as the `WeakMap` kept a detached parent alive for its children; the resulting cycles are
/// cut when the operation (or the document) that made them ends.
pub(crate) struct ParentLinks {
    outer: Vec<Node>,
    done: bool,
}
impl ParentLinks {
    pub(crate) fn start() -> Self {
        Self { outer: PARENT_LINKS.take(), done: false }
    }
    /// Ends the scope, handing over the links instead of cutting them.
    pub(crate) fn keep(mut self) -> Vec<Node> {
        self.done = true;
        PARENT_LINKS.replace(std::mem::take(&mut self.outer))
    }
}
impl Drop for ParentLinks {
    fn drop(&mut self) {
        if !self.done {
            cut_parent_links(PARENT_LINKS.replace(std::mem::take(&mut self.outer)));
        }
    }
}
pub(crate) fn cut_parent_links(nodes: Vec<Node>) {
    for node in &nodes {
        node.parent.replace(None);
    }
}

fn set_parent(child: &Node, parent: &Node) {
    if child.parent.replace(Some(parent.clone())).is_none() {
        PARENT_LINKS.with_borrow_mut(|links| links.push(child.clone()));
    }
}

fn position_to_offset(line_starts: &[usize], position: Position) -> usize {
    let line = usize::try_from(position.line - 1).ok().and_then(|l| line_starts.get(l)).or(line_starts.last());
    (line.copied().unwrap_or(0) as i64 + position.column).max(0) as usize
}

/// Attaches source positions to every node reachable from the given roots, for the `range` and node-source lookups
/// of the writer and stringifier.
pub(crate) fn attach_sources(roots: &[Node], source: &Source) {
    let mut line_starts = vec![0];
    line_starts.extend(source.iter().enumerate().filter(|(_, u)| **u == 0x0a).map(|(i, _)| i + 1));
    let mut stack: Vec<Node> = roots.iter().rev().cloned().collect();
    while let Some(current) = stack.pop() {
        let loc = current.loc();
        current
            .range
            .set(Some((position_to_offset(&line_starts, loc.start), position_to_offset(&line_starts, loc.end))));
        *current.source.borrow_mut() = Some(source.clone());
        let children = children_of(&current);
        stack.extend(children.iter().rev().cloned());
        *current.original_children.borrow_mut() = Some(children);
    }
}

pub(crate) fn attach_source(node: &Node, source: &Source) {
    attach_sources(std::slice::from_ref(node), source);
}

pub(crate) fn get_node_source(node: &Node) -> Option<Source> {
    node.source.borrow().clone()
}

pub(crate) fn source_structure_unchanged(node: &Node) -> bool {
    node.original_children.borrow().as_ref().is_some_and(|original| *original == children_of(node))
}

/// The children the source stack visits: a table key is a leaf here (its `item` is not listed).
fn children_of(node: &Node) -> Vec<Node> {
    if node.is_kv() {
        vec![node.k(), node.v()]
    } else if node.is_inline_item() {
        vec![node.it()]
    } else if node.is_section() {
        let mut out = vec![node.k()];
        out.extend(node.items());
        out
    } else if node.has_items() {
        node.items()
    } else {
        Vec::new()
    }
}

pub(crate) fn link_parents(root: &Node) {
    if root.linked_root.get() {
        return;
    }
    let mut stack = vec![root.clone()];
    while let Some(parent) = stack.pop() {
        for child in children_of(&parent) {
            set_parent(&child, &parent);
            stack.push(child);
        }
    }
    root.linked_root.set(true);
}

pub(crate) fn mark_tree_dirty(node: &Node) {
    let mut stack = vec![node.clone()];
    while let Some(current) = stack.pop() {
        current.dirty.set(true);
        stack.extend(children_of(&current));
    }
}

pub(crate) fn mark_mutation(root: &Node, parent: &Node, changed: Option<&Node>) {
    link_parents(root);
    if let Some(changed) = changed {
        set_parent(changed, parent);
        mark_tree_dirty(changed);
    }
    let mut current = Some(parent.clone());
    while let Some(node) = current {
        node.dirty.set(true);
        current = node.parent.borrow().clone();
    }
}

pub(crate) fn original_first_child_started_after_opener(node: &Node) -> bool {
    node.original_children
        .borrow()
        .as_ref()
        .and_then(|c| c.first())
        .is_some_and(|first| first.start().line > node.start().line)
}
