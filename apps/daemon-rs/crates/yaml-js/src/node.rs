//! The document's nodes. The tree is owned: a node placed in two spots is two nodes.
use crate::js;
use crate::tags::{MAP_TAG, OMAP_TAG, SEQ_TAG, SET_TAG};
use crate::value::Value;

/// What every node can carry.
#[derive(Clone, Debug, Default)]
pub struct NodeBase {
    /// A comment before the node, without its `#`.
    pub comment_before: Option<String>,
    /// A comment on the node's line, or at a collection's end.
    pub comment: Option<String>,
    /// A blank line before the node and its `comment_before`.
    pub space_before: bool,
    /// `[start, value end, node end]` offsets of a parsed node, in UTF-16 units.
    pub range: Option<[i64; 3]>,
    /// The name of its `&anchor`.
    pub anchor: Option<String>,
    /// The full URI of its explicit tag.
    pub tag: Option<String>,
    /// The object a created node stands for, while `create_node` runs.
    #[doc(hidden)]
    pub source_id: Option<usize>,
}
impl NodeBase {
    pub(crate) fn comment(&self) -> Option<&str> {
        truthy(&self.comment)
    }
    pub(crate) fn comment_before(&self) -> Option<&str> {
        truthy(&self.comment_before)
    }
    pub(crate) fn anchor(&self) -> Option<&str> {
        truthy(&self.anchor)
    }
}
pub(crate) fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}
/// `a = a ? a + "\n" + b : b`
pub(crate) fn append_line(a: &mut Option<String>, b: &str) {
    match a {
        Some(a) if !a.is_empty() => {
            a.push('\n');
            a.push_str(b);
        }
        _ => *a = Some(b.to_owned()),
    }
}

/// `Scalar.type`: how a scalar is written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScalarType {
    BlockFolded,
    BlockLiteral,
    #[default]
    Plain,
    QuoteDouble,
    QuoteSingle,
}

/// `new Scalar(value)`.
#[derive(Clone, Debug, Default)]
pub struct Scalar {
    pub value: Value,
    pub base: NodeBase,
    /// `BIN`, `EXP`, `HEX`, `OCT` or `TIME`.
    pub format: Option<&'static str>,
    /// Trailing zeros to keep when a float is written.
    pub min_fraction_digits: usize,
    /// The source of a parsed scalar.
    pub source: Option<String>,
    /// The style; `None` picks one.
    pub r#type: Option<ScalarType>,
    /// A resolved `<<`.
    #[doc(hidden)]
    pub merge_key: bool,
}
impl Scalar {
    pub fn new(value: impl Into<Value>) -> Self {
        Scalar { value: value.into(), ..Scalar::default() }
    }
}

/// `new Alias(source)`: `*source`.
#[derive(Clone, Debug, Default)]
pub struct Alias {
    pub source: String,
    pub base: NodeBase,
}

/// The class of a collection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollectionKind {
    /// `YAMLMap`
    Map,
    /// `YAMLSeq`
    Seq,
    /// `YAMLSet`, a map whose values are all null.
    Set,
    /// `YAMLOMap`, a sequence of pairs.
    OMap,
}

/// `YAMLMap`, `YAMLSeq`, `YAMLSet` or `YAMLOMap`. The items of all but a sequence are [`Node::Pair`]s.
#[derive(Clone, Debug)]
pub struct Collection {
    pub kind: CollectionKind,
    pub items: Vec<Node>,
    /// `Some(true)` for flow style (`{ a: 1 }`).
    pub flow: Option<bool>,
    pub base: NodeBase,
}
impl Collection {
    pub fn new(kind: CollectionKind) -> Self {
        let tag = match kind {
            CollectionKind::Set => Some(SET_TAG.into()),
            CollectionKind::OMap => Some(OMAP_TAG.into()),
            _ => None,
        };
        Collection { kind, items: Vec::new(), flow: None, base: NodeBase { tag, ..NodeBase::default() } }
    }
    /// `isMap`
    pub fn is_map(&self) -> bool {
        matches!(self.kind, CollectionKind::Map | CollectionKind::Set)
    }
    /// `isSeq`
    pub fn is_seq(&self) -> bool {
        !self.is_map()
    }
    pub(crate) fn tag_name(&self) -> &'static str {
        if self.is_map() { MAP_TAG } else { SEQ_TAG }
    }
    pub(crate) fn has_all_null_values(&self, allow_scalar: bool) -> bool {
        self.items.iter().all(|node| {
            let Node::Pair(p) = node else { return false };
            match &p.value {
                Node::Value(v) => v.is_nullish(),
                Node::Scalar(s) => {
                    allow_scalar && s.value.is_nullish() && s.base.comment_before().is_none() && s.base.comment().is_none() && truthy(&s.base.tag).is_none()
                }
                _ => false,
            }
        })
    }
}

/// `new Pair(key, value)`.
#[derive(Clone, Debug)]
pub struct Pair {
    pub key: Node,
    pub value: Node,
}
impl Pair {
    /// An `undefined` value becomes null.
    pub fn new(key: impl Into<Node>, value: impl Into<Node>) -> Self {
        let value = match value.into() {
            Node::Value(Value::Undefined) => Node::default(),
            value => value,
        };
        Pair { key: key.into(), value }
    }
}

/// A node, or a plain JS value standing in a node's place (it is wrapped when the document is written).
#[derive(Debug)]
pub enum Node {
    Value(Value),
    Scalar(Scalar),
    Alias(Alias),
    Collection(Collection),
    Pair(Box<Pair>),
}
impl Clone for Node {
    fn clone(&self) -> Self {
        js::grow(|| match self {
            Node::Value(v) => Node::Value(v.clone()),
            Node::Scalar(s) => Node::Scalar(s.clone()),
            Node::Alias(a) => Node::Alias(a.clone()),
            Node::Collection(c) => Node::Collection(c.clone()),
            Node::Pair(p) => Node::Pair(p.clone()),
        })
    }
}
impl Default for Node {
    fn default() -> Self {
        Node::Value(Value::Null)
    }
}

/// What a visitor returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visit {
    /// `undefined`: go on.
    Continue,
    /// `visit.SKIP`: not its children.
    Skip,
    /// `visit.BREAK`: stop.
    Break,
}

impl Node {
    /// `null`, or no node.
    pub fn is_nullish(&self) -> bool {
        matches!(self, Node::Value(v) if v.is_nullish())
    }
    pub fn as_scalar(&self) -> Option<&Scalar> {
        if let Node::Scalar(s) = self { Some(s) } else { None }
    }
    pub fn as_collection(&self) -> Option<&Collection> {
        if let Node::Collection(c) = self { Some(c) } else { None }
    }
    pub fn as_pair(&self) -> Option<&Pair> {
        if let Node::Pair(p) = self { Some(p) } else { None }
    }
    /// The comments, anchor, tag and range; `None` for a plain value or a pair.
    pub fn base(&self) -> Option<&NodeBase> {
        match self {
            Node::Scalar(s) => Some(&s.base),
            Node::Alias(a) => Some(&a.base),
            Node::Collection(c) => Some(&c.base),
            _ => None,
        }
    }
    pub fn base_mut(&mut self) -> Option<&mut NodeBase> {
        match self {
            Node::Scalar(s) => Some(&mut s.base),
            Node::Alias(a) => Some(&mut a.base),
            Node::Collection(c) => Some(&mut c.base),
            _ => None,
        }
    }
    /// `visit(node, visitor)`: depth first, keys before values. Returns `Break` when stopped.
    pub fn visit<'a>(&'a self, visitor: &mut dyn FnMut(&'a Node) -> Visit) -> Visit {
        match visitor(self) {
            Visit::Continue => {}
            other => return other,
        }
        js::grow(|| match self {
            Node::Collection(c) => {
                for item in &c.items {
                    if item.visit(visitor) == Visit::Break {
                        return Visit::Break;
                    }
                }
                Visit::Continue
            }
            Node::Pair(p) => {
                if p.key.visit(visitor) == Visit::Break {
                    return Visit::Break;
                }
                p.value.visit(visitor)
            }
            _ => Visit::Continue,
        })
    }
    /// [`Node::visit`] with nodes that can be edited or replaced; the children visited are the replacement's.
    pub fn visit_mut(&mut self, visitor: &mut dyn FnMut(&mut Node) -> Visit) -> Visit {
        match visitor(self) {
            Visit::Continue => {}
            other => return other,
        }
        js::grow(|| match self {
            Node::Collection(c) => {
                for item in &mut c.items {
                    if item.visit_mut(visitor) == Visit::Break {
                        return Visit::Break;
                    }
                }
                Visit::Continue
            }
            Node::Pair(p) => {
                if p.key.visit_mut(visitor) == Visit::Break {
                    return Visit::Break;
                }
                p.value.visit_mut(visitor)
            }
            _ => Visit::Continue,
        })
    }
    /// The anchor of a scalar or collection.
    pub(crate) fn anchor(&self) -> Option<&str> {
        match self {
            Node::Scalar(s) => s.base.anchor(),
            Node::Collection(c) => c.base.anchor(),
            _ => None,
        }
    }
    /// `String(node)`.
    pub(crate) fn to_js_string(&self) -> String {
        match self {
            Node::Value(v) => js::to_js_string(v),
            Node::Scalar(s) => js::to_js_string(&s.value),
            Node::Alias(a) => format!("*{}", a.source),
            Node::Collection(_) | Node::Pair(_) => js::json_stringify(&self.plain()),
        }
    }
    /// `toJSON()` without a document: aliases stay unresolved.
    fn plain(&self) -> Value {
        match self {
            Node::Value(v) => v.clone(),
            Node::Scalar(s) => s.value.clone(),
            Node::Alias(a) => Value::object([("source".to_owned(), Value::from(&a.source))].into_iter().collect()),
            Node::Pair(p) => Value::object([(p.key.to_js_string(), p.value.plain())].into_iter().collect()),
            Node::Collection(c) if c.is_map() => {
                Value::object(c.items.iter().filter_map(Node::as_pair).map(|p| (p.key.to_js_string(), p.value.plain())).collect())
            }
            Node::Collection(c) => Value::array(c.items.iter().map(Node::plain).collect()),
        }
    }
}
impl From<Scalar> for Node {
    fn from(s: Scalar) -> Self {
        Node::Scalar(s)
    }
}
impl From<Alias> for Node {
    fn from(a: Alias) -> Self {
        Node::Alias(a)
    }
}
impl From<Collection> for Node {
    fn from(c: Collection) -> Self {
        Node::Collection(c)
    }
}
impl From<Pair> for Node {
    fn from(p: Pair) -> Self {
        Node::Pair(Box::new(p))
    }
}
impl From<Value> for Node {
    fn from(v: Value) -> Self {
        Node::Value(v)
    }
}
