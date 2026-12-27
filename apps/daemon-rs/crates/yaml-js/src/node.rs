//! The document's nodes. The tree is owned: a node placed in two spots is two nodes.
use crate::js;
use crate::tags::{MAP_TAG, OMAP_TAG, SEQ_TAG, SET_TAG};
use crate::value::Value;
use rt_core::{Error, Result};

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
    fn keyed(&self) -> bool {
        self.kind != CollectionKind::Seq
    }
    fn position(&self, key: &Value) -> Option<usize> {
        if self.keyed() {
            find_pair(&self.items, key)
        } else {
            item_index(key).filter(|&i| i < self.items.len())
        }
    }
    /// `collection.get(key, true)`: the node at a key or index; a set answers with the [`Pair`], whose `key` is the member.
    pub fn get(&self, key: impl Into<Value>) -> Option<&Node> {
        match self.items.get(self.position(&key.into())?).filter(|n| !n.is_undefined())? {
            Node::Pair(p) if self.keyed() && self.kind != CollectionKind::Set => Some(&p.value).filter(|v| !v.is_nullish()),
            node => Some(node),
        }
    }
    /// The node at a key or index, for editing.
    pub fn get_mut(&mut self, key: impl Into<Value>) -> Option<&mut Node> {
        let i = self.position(&key.into())?;
        let whole = matches!(self.kind, CollectionKind::Seq | CollectionKind::Set);
        let item = self.items.get_mut(i).filter(|n| !n.is_undefined())?;
        if whole || !matches!(item, Node::Pair(_)) {
            return Some(item);
        }
        let Node::Pair(p) = item else { return None };
        Some(&mut p.value).filter(|v| !v.is_nullish())
    }
    /// `collection.has(key)`
    pub fn has(&self, key: impl Into<Value>) -> bool {
        self.position(&key.into()).is_some()
    }
    /// `collection.delete(key)`: whether there was one.
    pub fn delete(&mut self, key: impl Into<Value>) -> bool {
        let at = self.position(&key.into());
        if let Some(i) = at {
            self.items.remove(i);
        }
        at.is_some()
    }
    /// `collection.set(key, value)`: replaces the value (a scalar's node, comments and anchor stay) or appends it.
    pub fn set(&mut self, key: impl Into<Value>, value: impl Into<Node>) -> Result<()> {
        self.set_node(key.into(), value.into(), None)
    }
    /// `collection.add(value)`: a [`Pair`] for a map (an existing key is an error), any node for a sequence.
    pub fn add(&mut self, value: impl Into<Node>) -> Result<()> {
        self.add_node(value.into(), None)
    }
    pub(crate) fn add_node(&mut self, value: Node, sort: Option<&crate::options::SortMapEntries>) -> Result<()> {
        if !self.keyed() {
            self.items.push(value);
            return Ok(());
        }
        let pair = match value {
            Node::Pair(p) => *p,
            Node::Value(Value::Object(o)) if o.contains_key("key") => Pair::new(o["key"].clone(), o.get("value").cloned().unwrap_or(Value::Null)),
            other => Pair::new(other, Value::Null),
        };
        self.add_pair(pair, false, sort)
    }
    pub(crate) fn add_pair(&mut self, pair: Pair, overwrite: bool, sort: Option<&crate::options::SortMapEntries>) -> Result<()> {
        if let Some(i) = find_pair_node(&self.items, &pair.key) {
            if self.kind == CollectionKind::Set {
                return Ok(());
            }
            if !overwrite {
                return Err(Error::new(format!("Key {} already set", pair.key.to_js_string())));
            }
            if let Some(Node::Pair(prev)) = self.items.get_mut(i) {
                assign(&mut prev.value, pair.value);
            }
            return Ok(());
        }
        let at = sort.and_then(|sort| {
            self.items.iter().position(|it| it.as_pair().is_some_and(|it| crate::create_node::compare_pairs(sort, &pair, it).is_lt()))
        });
        match at.filter(|_| self.kind != CollectionKind::Set) {
            Some(i) => self.items.insert(i, pair.into()),
            None => self.items.push(pair.into()),
        }
        Ok(())
    }
    pub(crate) fn set_node(&mut self, key: Value, value: Node, sort: Option<&crate::options::SortMapEntries>) -> Result<()> {
        match self.kind {
            CollectionKind::Map | CollectionKind::OMap => self.add_pair(Pair::new(key, value), true, sort),
            CollectionKind::Set => {
                let Node::Value(Value::Bool(add)) = value else {
                    return Err(Error::new(format!("Expected boolean value for set(key, value) in a YAML set, not {}", value.type_of())));
                };
                match find_pair(&self.items, &key) {
                    Some(i) if !add => {
                        self.items.remove(i);
                    }
                    None if add => self.items.push(Pair::new(key, Value::Null).into()),
                    _ => {}
                }
                Ok(())
            }
            CollectionKind::Seq => {
                let Some(i) = item_index(&key) else {
                    return Err(Error::new(format!("Expected a valid index, not {}.", js::to_js_string(&key))));
                };
                if i >= self.items.len() {
                    self.items.resize_with(i, || Node::Value(Value::Undefined));
                    self.items.push(value);
                } else {
                    assign(&mut self.items[i], value);
                }
                Ok(())
            }
        }
    }
}

/// Replaces `prev`; a scalar keeps its node, comments and anchor when the new value is a primitive.
fn assign(prev: &mut Node, value: Node) {
    if let (Node::Scalar(s), Node::Value(v)) = (&mut *prev, &value)
        && !v.is_object_type()
    {
        s.value = v.clone();
    } else {
        *prev = value;
    }
}
fn find_pair(items: &[Node], key: &Value) -> Option<usize> {
    items.iter().position(|it| match it {
        Node::Pair(p) => match &p.key {
            Node::Value(v) => v.strict_equals(key),
            Node::Scalar(s) => !s.merge_key && s.value.strict_equals(key),
            _ => false,
        },
        _ => false,
    })
}
fn find_pair_node(items: &[Node], key: &Node) -> Option<usize> {
    match key {
        Node::Value(v) => find_pair(items, v),
        Node::Scalar(s) => find_pair(items, &s.value),
        _ => None,
    }
}
fn item_index(key: &Value) -> Option<usize> {
    let n = match key {
        Value::String(s) if !s.is_empty() => js::string_to_number(s),
        Value::Number(n) => *n,
        _ => return None,
    };
    (n.fract() == 0.0 && (0.0..4_294_967_296.0).contains(&n)).then_some(n as usize)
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
    /// A gap in a sequence, left by setting an item after its end.
    fn is_undefined(&self) -> bool {
        matches!(self, Node::Value(Value::Undefined))
    }
    pub fn as_scalar(&self) -> Option<&Scalar> {
        if let Node::Scalar(s) = self { Some(s) } else { None }
    }
    pub fn as_scalar_mut(&mut self) -> Option<&mut Scalar> {
        if let Node::Scalar(s) = self { Some(s) } else { None }
    }
    pub fn as_collection(&self) -> Option<&Collection> {
        if let Node::Collection(c) = self { Some(c) } else { None }
    }
    pub fn as_collection_mut(&mut self) -> Option<&mut Collection> {
        if let Node::Collection(c) = self { Some(c) } else { None }
    }
    pub fn as_pair(&self) -> Option<&Pair> {
        if let Node::Pair(p) = self { Some(p) } else { None }
    }
    /// The value of a scalar or plain value: what `get(key)` returns without `keepScalar`.
    pub fn value(&self) -> Option<&Value> {
        match self {
            Node::Value(v) => Some(v),
            Node::Scalar(s) => Some(&s.value),
            _ => None,
        }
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
    pub(crate) fn type_of(&self) -> &'static str {
        match self {
            Node::Value(Value::Undefined) => "undefined",
            Node::Value(Value::Bool(_)) => "boolean",
            Node::Value(Value::Number(_)) => "number",
            Node::Value(Value::String(_)) => "string",
            _ => "object",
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
macro_rules! from_value {
    ($($t:ty)*) => {$(impl From<$t> for Node { fn from(v: $t) -> Self { Node::Value(v.into()) } })*};
}
from_value!(Value &Value bool f64 i64 i32 u64 u32 usize &str String &String serde_json::Value &serde_json::Value);
