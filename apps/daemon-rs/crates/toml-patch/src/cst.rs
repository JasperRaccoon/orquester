//! Port of `cst.ts`: the concrete syntax tree. JavaScript nodes are mutable objects compared by identity and
//! decorated through `WeakMap`s, so one node type holds every field and the decorations of the other modules.
use crate::date_format::TomlDate;
use crate::location::{Location, Position, Span, zero};
use crate::value::BigInt;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

/// `node.type`; `as_str` answers the package's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeType {
    Document,
    Table,
    TableKey,
    TableArray,
    TableArrayKey,
    KeyValue,
    Key,
    String,
    Integer,
    Float,
    Boolean,
    DateTime,
    InlineArray,
    InlineItem,
    InlineTable,
    Comment,
}

impl NodeType {
    /// The string the TypeScript enum holds.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Document => "Document",
            Self::Table => "Table",
            Self::TableKey => "TableKey",
            Self::TableArray => "TableArray",
            Self::TableArrayKey => "TableArrayKey",
            Self::KeyValue => "KeyValue",
            Self::Key => "Key",
            Self::String => "String",
            Self::Integer => "Integer",
            Self::Float => "Float",
            Self::Boolean => "Boolean",
            Self::DateTime => "DateTime",
            Self::InlineArray => "InlineArray",
            Self::InlineItem => "InlineItem",
            Self::InlineTable => "InlineTable",
            Self::Comment => "Comment",
        }
    }
}

/// The decoded `value` of a leaf node.
#[derive(Clone, Debug)]
pub(crate) enum Leaf {
    None,
    Str(Rc<str>),
    Num(f64),
    Big(BigInt),
    Bool(bool),
    Date(TomlDate),
}

pub(crate) type Offsets = HashMap<u64, Span>;
/// Nodes by id.
pub(crate) type NodeSet = std::collections::HashSet<u64>;

/// The source text nodes were parsed from; compared by identity.
pub(crate) type Source = Rc<Vec<u16>>;

/// A node of the syntax tree. Cloning shares it; `==` is identity.
#[derive(Clone)]
pub struct Node(Rc<NodeData>);

pub struct NodeData {
    /// Unique per node for the life of the thread, so offsets never meet a reused address.
    pub(crate) id: u64,
    ty: Cell<NodeType>,
    loc: RefCell<Location>,
    raw: RefCell<Rc<str>>,
    /// The parts of a `Key`.
    parts: RefCell<Rc<Vec<String>>>,
    leaf: RefCell<Leaf>,
    key: RefCell<Option<Node>>,
    value: RefCell<Option<Node>>,
    item: RefCell<Option<Node>>,
    items: RefCell<Vec<Node>>,
    pub(crate) comma: Cell<bool>,
    pub(crate) equals: Cell<i64>,
    pub(crate) nan_sign: Cell<Option<char>>,
    // cst-source.ts
    pub(crate) range: Cell<Option<(usize, usize)>>,
    pub(crate) dirty: Cell<bool>,
    pub(crate) source: RefCell<Option<Source>>,
    /// Strong: see `cst_source::ParentLinks` for how the cycles are cut.
    pub(crate) parent: RefCell<Option<Node>>,
    pub(crate) linked_root: Cell<bool>,
    pub(crate) original_children: RefCell<Option<Vec<Node>>>,
    // inline-comma-space.ts
    pub(crate) comma_space: Cell<Option<i64>>,
    // inline-format.ts
    pub(crate) layout: Cell<Option<bool>>,
    pub(crate) positioned: Cell<bool>,
    pub(crate) generated_nested_table: Cell<bool>,
    pub(crate) generated_nested_table_host: Cell<bool>,
    pub(crate) preserved_multiline_empty: Cell<bool>,
    // writer.ts
    pub(crate) dirty_root: Cell<bool>,
    pub(crate) stringify_root: Cell<bool>,
    pub(crate) root_indent_width: Cell<Option<i64>>,
    pub(crate) inline_indent_column: Cell<Option<i64>>,
    pub(crate) emptied_by_remove: Cell<bool>,
    pub(crate) had_non_last_removal: Cell<bool>,
    pub(crate) needs_tighten: Cell<bool>,
    pub(crate) enter_offsets: RefCell<Offsets>,
    pub(crate) exit_offsets: RefCell<Offsets>,
    // comment-alignment.ts
    pub(crate) reserved_comment_spacing: Cell<Option<i64>>,
    pub(crate) original_comment_column: Cell<Option<i64>>,
}

thread_local!(static NEXT_ID: Cell<u64> = const { Cell::new(1) });

impl std::ops::Deref for Node {
    type Target = NodeData;
    fn deref(&self) -> &NodeData {
        &self.0
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for Node {}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let l = self.loc();
        write!(f, "{}[{}:{}-{}:{}]", self.ty().as_str(), l.start.line, l.start.column, l.end.line, l.end.column)?;
        let raw = self.raw();
        if !raw.is_empty() {
            write!(f, " {raw:?}")?;
        }
        let mut children = Vec::new();
        children.extend(self.key.borrow().iter().cloned());
        children.extend(self.value.borrow().iter().cloned());
        children.extend(self.item.borrow().iter().cloned());
        children.extend(self.items());
        if !children.is_empty() {
            f.write_str(" ")?;
            f.debug_list().entries(children).finish()?;
        }
        Ok(())
    }
}

/// What a caller of `parseDocument(..).cst` reads.
impl Node {
    /// `node.type`.
    pub fn node_type(&self) -> NodeType {
        self.ty.get()
    }
    /// `node.loc`.
    pub fn loc(&self) -> Location {
        *self.loc.borrow()
    }
    /// `node.range`: UTF-16 offsets into the source, set once the document was patched.
    pub fn range(&self) -> Option<(usize, usize)> {
        self.range.get()
    }
    /// `node.raw`: the source text of a key, comment or scalar (empty for a boolean and for containers).
    pub fn raw(&self) -> Rc<str> {
        self.raw.borrow().clone()
    }
    /// `node.items` (empty for a node without them).
    pub fn items(&self) -> Vec<Node> {
        self.items.borrow().clone()
    }
    /// `node.key`: a `TableKey`/`TableArrayKey` under a table, a `Key` under a key-value.
    pub fn key(&self) -> Option<Node> {
        self.key.borrow().clone()
    }
    /// `node.value` of a `KeyValue`.
    pub fn value(&self) -> Option<Node> {
        self.value.borrow().clone()
    }
    /// `node.item` of a `TableKey`, `TableArrayKey` or `InlineItem`.
    pub fn item(&self) -> Option<Node> {
        self.item.borrow().clone()
    }
    /// The key's segments: `block.key.item.value` of a table or array of tables, `block.key.value` of a
    /// key-value, `key.value` of a key. `None` for every other node.
    pub fn key_path(&self) -> Option<Rc<Vec<String>>> {
        match self.ty() {
            NodeType::Key => Some(self.parts()),
            NodeType::KeyValue | NodeType::Table | NodeType::TableArray => self.key().and_then(|k| k.key_path()),
            NodeType::TableKey | NodeType::TableArrayKey => self.item().and_then(|k| k.key_path()),
            _ => None,
        }
    }
}

impl Node {
    pub(crate) fn new(ty: NodeType, loc: Location) -> Self {
        let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
        Self(Rc::new(NodeData {
            id,
            ty: Cell::new(ty),
            loc: RefCell::new(loc),
            raw: RefCell::new(Rc::from("")),
            parts: RefCell::new(Rc::new(Vec::new())),
            leaf: RefCell::new(Leaf::None),
            key: RefCell::new(None),
            value: RefCell::new(None),
            item: RefCell::new(None),
            items: RefCell::new(Vec::new()),
            comma: Cell::new(false),
            equals: Cell::new(0),
            nan_sign: Cell::new(None),
            range: Cell::new(None),
            dirty: Cell::new(false),
            source: RefCell::new(None),
            parent: RefCell::new(None),
            linked_root: Cell::new(false),
            original_children: RefCell::new(None),
            comma_space: Cell::new(None),
            layout: Cell::new(None),
            positioned: Cell::new(false),
            generated_nested_table: Cell::new(false),
            generated_nested_table_host: Cell::new(false),
            preserved_multiline_empty: Cell::new(false),
            dirty_root: Cell::new(false),
            stringify_root: Cell::new(false),
            root_indent_width: Cell::new(None),
            inline_indent_column: Cell::new(None),
            emptied_by_remove: Cell::new(false),
            had_non_last_removal: Cell::new(false),
            needs_tighten: Cell::new(false),
            enter_offsets: RefCell::new(HashMap::new()),
            exit_offsets: RefCell::new(HashMap::new()),
            reserved_comment_spacing: Cell::new(None),
            original_comment_column: Cell::new(None),
        }))
    }
    pub(crate) fn leaf_node(ty: NodeType, loc: Location, raw: &str, leaf: Leaf) -> Self {
        let n = Self::new(ty, loc);
        n.set_raw(raw);
        n.set_leaf(leaf);
        n
    }
    pub(crate) fn key_node(loc: Location, raw: &str, parts: Vec<String>) -> Self {
        let n = Self::new(NodeType::Key, loc);
        n.set_raw(raw);
        n.set_parts(parts);
        n
    }
    pub(crate) fn document(loc: Location, items: Vec<Node>) -> Self {
        let n = Self::new(NodeType::Document, loc);
        *n.items_mut() = items;
        n
    }
    pub(crate) fn empty_document() -> Self {
        Self::new(NodeType::Document, Location { start: zero(), end: zero() })
    }

    pub(crate) fn ty(&self) -> NodeType {
        self.ty.get()
    }
    pub(crate) fn set_ty(&self, ty: NodeType) {
        self.ty.set(ty);
    }
    pub(crate) fn lm(&self) -> RefMut<'_, Location> {
        self.loc.borrow_mut()
    }
    pub(crate) fn start(&self) -> Position {
        self.loc.borrow().start
    }
    pub(crate) fn end(&self) -> Position {
        self.loc.borrow().end
    }
    pub(crate) fn set_loc(&self, loc: Location) {
        *self.loc.borrow_mut() = loc;
    }
    pub(crate) fn set_start(&self, p: Position) {
        self.loc.borrow_mut().start = p;
    }
    pub(crate) fn set_end(&self, p: Position) {
        self.loc.borrow_mut().end = p;
    }
    pub(crate) fn is_multiline(&self) -> bool {
        let l = self.loc();
        l.end.line > l.start.line
    }
    pub(crate) fn set_raw(&self, raw: &str) {
        *self.raw.borrow_mut() = Rc::from(raw);
    }
    pub(crate) fn parts(&self) -> Rc<Vec<String>> {
        self.parts.borrow().clone()
    }
    pub(crate) fn set_parts(&self, parts: Vec<String>) {
        *self.parts.borrow_mut() = Rc::new(parts);
    }
    /// The path of a node known to have one.
    pub(crate) fn path(&self) -> Rc<Vec<String>> {
        self.key_path().unwrap_or_default()
    }
    pub(crate) fn leaf(&self) -> Leaf {
        self.leaf.borrow().clone()
    }
    pub(crate) fn set_leaf(&self, leaf: Leaf) {
        *self.leaf.borrow_mut() = leaf;
    }

    // Structural invariants of the node kinds: a key-value has a key and a value, a table a key, a wrapper an item.
    pub(crate) fn k(&self) -> Node {
        self.key().expect("node without a key")
    }
    pub(crate) fn v(&self) -> Node {
        self.value().expect("node without a value")
    }
    pub(crate) fn it(&self) -> Node {
        self.item().expect("node without an item")
    }
    pub(crate) fn set_key(&self, n: Node) {
        *self.key.borrow_mut() = Some(n);
    }
    pub(crate) fn set_value(&self, n: Node) {
        *self.value.borrow_mut() = Some(n);
    }
    pub(crate) fn set_item(&self, n: Node) {
        *self.item.borrow_mut() = Some(n);
    }

    pub(crate) fn items_ref(&self) -> Ref<'_, Vec<Node>> {
        self.items.borrow()
    }
    pub(crate) fn items_mut(&self) -> RefMut<'_, Vec<Node>> {
        self.items.borrow_mut()
    }
    pub(crate) fn len(&self) -> usize {
        self.items.borrow().len()
    }
    pub(crate) fn at(&self, index: usize) -> Option<Node> {
        self.items.borrow().get(index).cloned()
    }
    pub(crate) fn last_item(&self) -> Option<Node> {
        self.items.borrow().last().cloned()
    }
    pub(crate) fn index_of(&self, node: &Node) -> Option<usize> {
        self.items.borrow().iter().position(|n| n == node)
    }

    pub(crate) fn is_document(&self) -> bool {
        self.ty() == NodeType::Document
    }
    pub(crate) fn is_table(&self) -> bool {
        self.ty() == NodeType::Table
    }
    pub(crate) fn is_table_array(&self) -> bool {
        self.ty() == NodeType::TableArray
    }
    /// `isTable(node) || isTableArray(node)`.
    pub(crate) fn is_section(&self) -> bool {
        self.is_table() || self.is_table_array()
    }
    pub(crate) fn is_kv(&self) -> bool {
        self.ty() == NodeType::KeyValue
    }
    pub(crate) fn is_comment(&self) -> bool {
        self.ty() == NodeType::Comment
    }
    pub(crate) fn is_inline_array(&self) -> bool {
        self.ty() == NodeType::InlineArray
    }
    pub(crate) fn is_inline_table(&self) -> bool {
        self.ty() == NodeType::InlineTable
    }
    /// `isInlineArray(node) || isInlineTable(node)`.
    pub(crate) fn is_inline(&self) -> bool {
        self.is_inline_array() || self.is_inline_table()
    }
    pub(crate) fn is_inline_item(&self) -> bool {
        self.ty() == NodeType::InlineItem
    }
    pub(crate) fn is_string(&self) -> bool {
        self.ty() == NodeType::String
    }
    pub(crate) fn has_items(&self) -> bool {
        self.is_document() || self.is_section() || self.is_inline()
    }
    pub(crate) fn has_item(&self) -> bool {
        matches!(self.ty(), NodeType::TableKey | NodeType::TableArrayKey | NodeType::InlineItem)
    }
    pub(crate) fn is_block(&self) -> bool {
        self.is_kv() || self.is_section() || self.is_comment()
    }
}

// Deeply nested trees would otherwise be dropped recursively and overflow the stack.
impl Drop for NodeData {
    fn drop(&mut self) {
        let mut pending: Vec<Node> = Vec::new();
        fn take(data: &mut NodeData, into: &mut Vec<Node>) {
            into.append(data.items.get_mut());
            into.extend(data.item.get_mut().take());
            into.extend(data.value.get_mut().take());
            into.extend(data.key.get_mut().take());
            into.extend(data.original_children.get_mut().take().into_iter().flatten());
            into.extend(data.parent.get_mut().take());
        }
        take(self, &mut pending);
        while let Some(node) = pending.pop() {
            if let Ok(mut data) = Rc::try_unwrap(node.0) {
                take(&mut data, &mut pending);
            }
        }
    }
}
