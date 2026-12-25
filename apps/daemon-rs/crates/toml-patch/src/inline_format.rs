//! Port of `inline-format.ts`: the layout decisions attached to inline arrays and tables.
use crate::cst::Node;
use crate::toml_format::{MultilineContainerMode, TomlFormat};

pub(crate) fn resolve_inline_container_layout(
    is_array: bool,
    depth: i64,
    parent_is_multiline: bool,
    format: &TomlFormat,
) -> bool {
    match if is_array { format.multiline_array } else { format.multiline_table } {
        MultilineContainerMode::Always(multiline) => multiline,
        MultilineContainerMode::FromDepth(from) => depth >= i64::from(from),
        MultilineContainerMode::Parent => parent_is_multiline,
        MultilineContainerMode::Auto => false,
    }
}

pub(crate) fn set_inline_container_layout(container: &Node, multiline: bool) {
    container.layout.set(Some(multiline));
    if multiline && container.len() == 0 {
        let mut loc = container.lm();
        loc.end.line = loc.start.line + 1;
        loc.end.column = loc.start.column + 1;
    }
}

pub(crate) fn has_structural_multiline_rows(container: &Node) -> bool {
    if container.len() == 0 {
        return container.is_multiline();
    }
    let mut previous_end = container.start().line;
    for item in container.items_ref().iter() {
        if item.start().line > previous_end {
            return true;
        }
        previous_end = item.end().line;
    }
    false
}

pub(crate) fn find_inline_container_depth(root: &Node, target: &Node) -> Option<i64> {
    fn visit(node: &Node, target: &Node, depth: i64) -> Option<i64> {
        if node == target {
            return Some(depth);
        }
        if node.is_kv() {
            return visit(&node.v(), target, depth);
        }
        if node.is_inline_item() {
            return visit(&node.it(), target, depth);
        }
        let depth = if node.is_inline() { depth + 1 } else { depth };
        node.items_ref().iter().find_map(|item| visit(item, target, depth))
    }
    visit(root, target, 0)
}

pub(crate) fn find_inline_container_parent(root: &Node, target: &Node) -> Option<Node> {
    fn visit(node: &Node, target: &Node, parent: Option<&Node>) -> Option<Node> {
        if node == target {
            return parent.cloned();
        }
        if node.is_kv() {
            return visit(&node.v(), target, parent);
        }
        if node.is_inline_item() {
            return visit(&node.it(), target, parent);
        }
        let parent = if node.is_inline() { Some(node) } else { parent };
        node.items_ref().iter().find_map(|item| visit(item, target, parent))
    }
    visit(root, target, None)
}
