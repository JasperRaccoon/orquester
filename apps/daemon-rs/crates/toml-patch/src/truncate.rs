//! Port of `truncate.ts`: the leading blocks an edit left untouched.
use crate::cst::Node;
use crate::location::Position;

/// The blocks that end before `limit`, and where the last of them ends. A table that contains the limit is left out
/// whole, so it is parsed again.
pub(crate) fn truncate_cst(items: &[Node], limit: Position) -> (Vec<Node>, Option<Position>) {
    let nodes: Vec<Node> = items
        .iter()
        .take_while(|node| (node.end().line, node.end().column) < (limit.line, limit.column))
        .cloned()
        .collect();
    let end = nodes.last().map(Node::end);
    (nodes, end)
}
