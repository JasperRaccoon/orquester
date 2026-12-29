//! Port of `jsonc-parser/lib/umd/impl/parser.js`.
use crate::ParseErrorCode;
use crate::json;
use crate::scanner::{JSONScanner, ScanError, SyntaxKind};
use crate::text::encode;
use rt_core::{Error, Result};
use rt_js::json::order_keys;
use serde_json::{Map, Value};
use std::fmt;
use std::rc::Rc;

/// Deepest nesting of arrays and objects accepted. Node's stack ends at 2,700 to 6,200, depending on the function and the JIT;
/// this is lower because recursing over the resulting `Value` (even `clone`) must fit a 2 MiB stack in a debug build.
pub const MAX_DEPTH: usize = 1500;

/// How to read the text; the default is `jsonc-parser`'s: comments allowed, trailing commas and an empty text reported as errors.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseOptions {
    pub disallow_comments: bool,
    pub allow_trailing_comma: bool,
    pub allow_empty_content: bool,
}

/// A syntax error and where it is, in UTF-16 units.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// The code; [`crate::print_parse_error_code`] names it.
    pub error: ParseErrorCode,
    pub offset: i64,
    pub length: i64,
}

/// One step of a path: a property name or an array index. `"a".into()`, `0.into()`; prints as `path.join(".")` shows it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Segment {
    Key(String),
    /// Zero-based; `-1` appends in [`crate::modify`].
    Index(i64),
}

/// A path from the root; `[]` is the root itself.
pub type JSONPath = Vec<Segment>;

impl Segment {
    /// The name, when this is a property (`typeof segment === "string"`).
    pub fn as_key(&self) -> Option<&str> {
        match self {
            Segment::Key(key) => Some(key),
            Segment::Index(_) => None,
        }
    }
    /// The index, when this is an array item (`typeof segment === "number"`).
    pub fn as_index(&self) -> Option<i64> {
        match self {
            Segment::Key(_) => None,
            Segment::Index(index) => Some(*index),
        }
    }
}
impl From<&str> for Segment {
    fn from(key: &str) -> Self {
        Segment::Key(key.to_owned())
    }
}
impl From<&String> for Segment {
    fn from(key: &String) -> Self {
        Segment::Key(key.clone())
    }
}
impl From<String> for Segment {
    fn from(key: String) -> Self {
        Segment::Key(key)
    }
}
impl From<i64> for Segment {
    fn from(index: i64) -> Self {
        Segment::Index(index)
    }
}
impl From<i32> for Segment {
    fn from(index: i32) -> Self {
        Segment::Index(index.into())
    }
}
impl From<usize> for Segment {
    fn from(index: usize) -> Self {
        Segment::Index(index as i64)
    }
}
impl fmt::Display for Segment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Segment::Key(key) => f.write_str(key),
            Segment::Index(index) => write!(f, "{index}"),
        }
    }
}

/// `node.type`; prints as TS spells it (`"object"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeType {
    Object,
    Array,
    /// An object's member: its children are the key (a `String` node) and, unless it is missing, the value.
    Property,
    String,
    Number,
    Boolean,
    Null,
}

impl fmt::Display for NodeType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            NodeType::Object => "object",
            NodeType::Array => "array",
            NodeType::Property => "property",
            NodeType::String => "string",
            NodeType::Number => "number",
            NodeType::Boolean => "boolean",
            NodeType::Null => "null",
        })
    }
}

struct NodeData {
    node_type: NodeType,
    value: Option<Value>,
    offset: i64,
    length: i64,
    parent: Option<usize>,
    children: Vec<usize>,
}

/// A node of the syntax tree: a cheap handle that keeps the whole tree alive, so `parent()` always works. `==` is JS's `===`.
#[derive(Clone)]
pub struct Node {
    /// In document order: a node comes before its descendants.
    tree: Rc<Vec<NodeData>>,
    index: usize,
}

impl Node {
    fn at(&self, index: usize) -> Node {
        Node { tree: self.tree.clone(), index }
    }
    fn data(&self) -> &NodeData {
        &self.tree[self.index]
    }
    /// `node.type`.
    pub fn node_type(&self) -> NodeType {
        self.data().node_type
    }
    /// The value of a string, number, boolean or null node; a property's key is `child(0)`'s value.
    pub fn value(&self) -> Option<&Value> {
        self.data().value.as_ref()
    }
    /// Where the node's text starts, in UTF-16 units.
    pub fn offset(&self) -> i64 {
        self.data().offset
    }
    /// The length of the node's text, in UTF-16 units.
    pub fn length(&self) -> i64 {
        self.data().length
    }
    /// The enclosing node; `None` for the root. A value inside an object has the property as its parent.
    pub fn parent(&self) -> Option<Node> {
        self.data().parent.map(|index| self.at(index))
    }
    /// An array's items, an object's properties or a property's key and value; empty for the other types.
    pub fn children(&self) -> Vec<Node> {
        self.data().children.iter().map(|index| self.at(*index)).collect()
    }
    /// `node.children?.[index]`.
    pub fn child(&self, index: usize) -> Option<Node> {
        self.data().children.get(index).map(|index| self.at(*index))
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.index == other.index && Rc::ptr_eq(&self.tree, &other.tree)
    }
}
impl Eq for Node {}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Node({} {}+{}", self.node_type(), self.offset(), self.length())?;
        if let Some(value) = self.value() {
            write!(f, " {}", json::stringify(value))?;
        }
        f.write_str(")")
    }
}

/// The token a handler is called for.
#[derive(Clone, Copy)]
struct At {
    offset: i64,
    length: i64,
}
impl At {
    fn end(self) -> i64 {
        self.offset + self.length
    }
}

/// The callbacks of a walk.
trait Handler {
    fn object_begin(&mut self, at: At);
    fn object_property(&mut self, name: &str, at: At);
    fn object_end(&mut self, at: At);
    fn array_begin(&mut self, at: At);
    fn array_end(&mut self, at: At);
    fn literal_value(&mut self, value: Value, node_type: NodeType, at: At);
    fn comma(&mut self, _at: At) {}
    fn error(&mut self, error: ParseErrorCode, at: At);
}

struct Walker<'a, H> {
    scanner: JSONScanner<'a>,
    options: ParseOptions,
    handler: &'a mut H,
}

/// An array or object being read. The original recurses here; this keeps its own stack.
enum Frame {
    Object { needs_comma: bool },
    Array { needs_comma: bool },
}

/// What reading a value's first token led to.
enum Started {
    Container(Frame),
    Value(bool),
}

impl<H: Handler> Walker<'_, H> {
    /// The scanner's current token.
    fn at(&self) -> At {
        At { offset: self.scanner.get_token_offset(), length: self.scanner.get_token_length() }
    }
    fn error(&mut self, error: ParseErrorCode) {
        self.handler.error(error, self.at());
    }

    fn scan_next(&mut self) -> SyntaxKind {
        loop {
            let token = self.scanner.scan();
            match self.scanner.get_token_error() {
                ScanError::None => {}
                ScanError::InvalidUnicode => self.error(ParseErrorCode::InvalidUnicode),
                ScanError::InvalidEscapeCharacter => self.error(ParseErrorCode::InvalidEscapeCharacter),
                ScanError::UnexpectedEndOfNumber => self.error(ParseErrorCode::UnexpectedEndOfNumber),
                ScanError::UnexpectedEndOfComment => {
                    if !self.options.disallow_comments {
                        self.error(ParseErrorCode::UnexpectedEndOfComment);
                    }
                }
                ScanError::UnexpectedEndOfString => self.error(ParseErrorCode::UnexpectedEndOfString),
                ScanError::InvalidCharacter => self.error(ParseErrorCode::InvalidCharacter),
            }
            match token {
                SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia => {
                    if self.options.disallow_comments {
                        self.error(ParseErrorCode::InvalidCommentToken);
                    }
                }
                SyntaxKind::Unknown => self.error(ParseErrorCode::InvalidSymbol),
                SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia => {}
                token => return token,
            }
        }
    }

    fn handle_error(&mut self, error: ParseErrorCode, skip_until_after: &[SyntaxKind], skip_until: &[SyntaxKind]) {
        self.error(error);
        if skip_until_after.len() + skip_until.len() > 0 {
            let mut token = self.scanner.get_token();
            while token != SyntaxKind::EOF {
                if skip_until_after.contains(&token) {
                    self.scan_next();
                    break;
                } else if skip_until.contains(&token) {
                    break;
                }
                token = self.scan_next();
            }
        }
    }

    fn token(&self) -> SyntaxKind {
        self.scanner.get_token()
    }

    fn parse_literal(&mut self) -> bool {
        let (value, node_type) = match self.token() {
            SyntaxKind::StringLiteral => (Value::String(self.scanner.get_token_value()), NodeType::String),
            SyntaxKind::NumericLiteral => match self.scanner.get_token_value().parse::<f64>() {
                Ok(value) => (json::number(value), NodeType::Number),
                Err(_) => {
                    self.error(ParseErrorCode::InvalidNumberFormat);
                    (Value::from(0), NodeType::Number)
                }
            },
            SyntaxKind::NullKeyword => (Value::Null, NodeType::Null),
            SyntaxKind::TrueKeyword => (Value::Bool(true), NodeType::Boolean),
            SyntaxKind::FalseKeyword => (Value::Bool(false), NodeType::Boolean),
            _ => return false,
        };
        self.handler.literal_value(value, node_type, self.at());
        self.scan_next();
        true
    }

    /// `parseValue`, up to the container's opening token.
    fn start_value(&mut self) -> Started {
        let frame = match self.token() {
            SyntaxKind::OpenBracketToken => {
                self.handler.array_begin(self.at());
                Frame::Array { needs_comma: false }
            }
            SyntaxKind::OpenBraceToken => {
                self.handler.object_begin(self.at());
                Frame::Object { needs_comma: false }
            }
            _ => return Started::Value(self.parse_literal()),
        };
        self.scan_next(); // consume open brace or bracket
        Started::Container(frame)
    }

    /// The comma between two members. `true`: it was a trailing one, the container ends here.
    fn parse_comma(&mut self, needs_comma: bool, close: SyntaxKind) -> bool {
        if self.token() == SyntaxKind::CommaToken {
            if !needs_comma {
                self.error(ParseErrorCode::ValueExpected);
            }
            self.handler.comma(self.at());
            self.scan_next(); // consume comma
            return self.token() == close && self.options.allow_trailing_comma;
        } else if needs_comma {
            self.error(ParseErrorCode::CommaExpected);
        }
        false
    }

    fn end_container(&mut self, close: SyntaxKind, expected: ParseErrorCode) {
        if self.token() != close {
            self.handle_error(expected, &[close], &[]);
        } else {
            self.scan_next(); // consume close brace or bracket
        }
    }

    /// Reads one value with everything in it; `false` when there is none at the current token.
    fn parse_value(&mut self) -> Result<bool> {
        const MEMBER_END: &[SyntaxKind] = &[SyntaxKind::CloseBraceToken, SyntaxKind::CommaToken];
        const ITEM_END: &[SyntaxKind] = &[SyntaxKind::CloseBracketToken, SyntaxKind::CommaToken];
        let mut stack: Vec<Frame> = Vec::new();
        // The value just read, not yet accounted for in its container.
        let mut finished: Option<bool> = None;
        loop {
            if finished.is_none() && stack.is_empty() {
                match self.start_value() {
                    Started::Container(frame) => stack.push(frame),
                    Started::Value(found) => return Ok(found),
                }
            }
            let Some(frame) = stack.last_mut() else { return Ok(finished.unwrap_or(false)) };
            let mut start_next = false;
            match frame {
                Frame::Object { needs_comma } => {
                    if let Some(found) = finished.take() {
                        if !found {
                            self.handle_error(ParseErrorCode::ValueExpected, &[], MEMBER_END);
                        }
                        *needs_comma = true;
                    }
                    if !matches!(self.token(), SyntaxKind::CloseBraceToken | SyntaxKind::EOF)
                        && !self.parse_comma(*needs_comma, SyntaxKind::CloseBraceToken)
                    {
                        if self.token() != SyntaxKind::StringLiteral {
                            self.handle_error(ParseErrorCode::PropertyNameExpected, &[], MEMBER_END);
                            self.handle_error(ParseErrorCode::ValueExpected, &[], MEMBER_END);
                            *needs_comma = true;
                            continue;
                        }
                        let name = self.scanner.get_token_value();
                        self.handler.object_property(&name, self.at());
                        self.scan_next();
                        if self.token() == SyntaxKind::ColonToken {
                            self.scan_next(); // consume colon
                            start_next = true;
                        } else {
                            self.handle_error(ParseErrorCode::ColonExpected, &[], MEMBER_END);
                            finished = Some(true); // the property is over, without a value
                            continue;
                        }
                    }
                }
                Frame::Array { needs_comma } => {
                    if let Some(found) = finished.take() {
                        if !found {
                            self.handle_error(ParseErrorCode::ValueExpected, &[], ITEM_END);
                        }
                        *needs_comma = true;
                    }
                    if !matches!(self.token(), SyntaxKind::CloseBracketToken | SyntaxKind::EOF)
                        && !self.parse_comma(*needs_comma, SyntaxKind::CloseBracketToken)
                    {
                        start_next = true;
                    }
                }
            }
            if start_next {
                match self.start_value() {
                    Started::Container(_) if stack.len() >= MAX_DEPTH => {
                        return Err(Error::range_error("Maximum call stack size exceeded"));
                    }
                    Started::Container(frame) => stack.push(frame),
                    Started::Value(found) => finished = Some(found),
                }
                continue;
            }
            match stack.pop() {
                Some(Frame::Object { .. }) => {
                    self.handler.object_end(self.at());
                    self.end_container(SyntaxKind::CloseBraceToken, ParseErrorCode::CloseBraceExpected);
                }
                Some(Frame::Array { .. }) => {
                    self.handler.array_end(self.at());
                    self.end_container(SyntaxKind::CloseBracketToken, ParseErrorCode::CloseBracketExpected);
                }
                None => {}
            }
            finished = Some(true);
        }
    }

    fn run(&mut self) -> Result<()> {
        if self.scan_next() == SyntaxKind::EOF {
            if !self.options.allow_empty_content {
                self.error(ParseErrorCode::ValueExpected);
            }
        } else if !self.parse_value()? {
            self.error(ParseErrorCode::ValueExpected);
        } else if self.token() != SyntaxKind::EOF {
            self.error(ParseErrorCode::EndOfFileExpected);
        }
        Ok(())
    }
}

fn walk(text: &[u16], handler: &mut impl Handler, options: ParseOptions) -> Result<()> {
    Walker { scanner: JSONScanner::new(text), options, handler }.run()
}

/// Parses as much as it can of the text into a value; `None` when there is none. Check `errors` to know whether the text was valid.
/// As on any JS object, a `"__proto__"` key sets the prototype and is not in the result (unless the prototype was set to `null` before).
pub fn parse(text: &str, errors: Option<&mut Vec<ParseError>>, options: ParseOptions) -> Result<Option<Value>> {
    let mut builder = ValueBuilder { stack: Vec::new(), root: None, errors };
    walk(&encode(text), &mut builder, options)?;
    Ok(builder.root)
}

enum Partial {
    Array(Vec<Value>),
    /// `null_proto`: the prototype chain was cut by a `"__proto__": null`, so `"__proto__"` is an ordinary key from there on.
    Object { map: Map<String, Value>, current_property: Option<String>, null_proto: bool },
}

struct ValueBuilder<'a> {
    stack: Vec<Partial>,
    root: Option<Value>,
    errors: Option<&'a mut Vec<ParseError>>,
}

impl ValueBuilder<'_> {
    fn on_value(&mut self, value: Value, cuts_proto: bool) {
        match self.stack.last_mut() {
            Some(Partial::Array(items)) => items.push(value),
            Some(Partial::Object { map, current_property, null_proto }) => match current_property.take() {
                Some(key) if key == "__proto__" && !*null_proto => *null_proto = cuts_proto,
                Some(key) => drop(map.insert(key, value)),
                None => {}
            },
            None => self.root = Some(value),
        }
    }
    fn end(&mut self) {
        match self.stack.pop() {
            Some(Partial::Array(items)) => self.on_value(Value::Array(items), false),
            Some(Partial::Object { mut map, null_proto, .. }) => {
                order_keys(&mut map);
                self.on_value(Value::Object(map), null_proto);
            }
            None => {}
        }
    }
}

impl Handler for ValueBuilder<'_> {
    fn object_begin(&mut self, _at: At) {
        self.stack.push(Partial::Object { map: Map::new(), current_property: None, null_proto: false });
    }
    fn object_property(&mut self, name: &str, _at: At) {
        if let Some(Partial::Object { current_property, .. }) = self.stack.last_mut() {
            *current_property = Some(name.to_owned());
        }
    }
    fn object_end(&mut self, _at: At) {
        self.end()
    }
    fn array_begin(&mut self, _at: At) {
        self.stack.push(Partial::Array(Vec::new()));
    }
    fn array_end(&mut self, _at: At) {
        self.end()
    }
    fn literal_value(&mut self, value: Value, node_type: NodeType, _at: At) {
        self.on_value(value, node_type == NodeType::Null);
    }
    fn error(&mut self, error: ParseErrorCode, at: At) {
        if let Some(errors) = &mut self.errors {
            errors.push(ParseError { error, offset: at.offset, length: at.length });
        }
    }
}

/// Parses as much as it can of the text into a syntax tree and returns its root; `None` when there is no value.
pub fn parse_tree(text: &str, errors: Option<&mut Vec<ParseError>>, options: ParseOptions) -> Result<Option<Node>> {
    parse_tree_units(&encode(text), errors, options)
}

pub(crate) fn parse_tree_units(text: &[u16], errors: Option<&mut Vec<ParseError>>, options: ParseOptions) -> Result<Option<Node>> {
    // Index 0 is the artificial root.
    let mut builder = TreeBuilder { nodes: Vec::new(), current_parent: 0, errors };
    builder.push(NodeType::Array, -1, -1, None);
    walk(text, &mut builder, options)?;
    let mut nodes = builder.nodes;
    let Some(root) = nodes[0].children.first().copied() else { return Ok(None) };
    nodes[root].parent = None;
    Ok(Some(Node { tree: Rc::new(nodes), index: root }))
}

struct TreeBuilder<'a> {
    nodes: Vec<NodeData>,
    current_parent: usize,
    errors: Option<&'a mut Vec<ParseError>>,
}

impl TreeBuilder<'_> {
    fn push(&mut self, node_type: NodeType, offset: i64, length: i64, value: Option<Value>) -> usize {
        let index = self.nodes.len();
        let parent = (index > 0).then_some(self.current_parent);
        self.nodes.push(NodeData { node_type, value, offset, length, parent, children: Vec::new() });
        if let Some(parent) = parent {
            self.nodes[parent].children.push(index);
        }
        index
    }
    fn complete(&mut self, end_offset: i64) {
        let node = &mut self.nodes[self.current_parent];
        node.length = end_offset - node.offset;
        self.current_parent = node.parent.unwrap_or(0);
    }
    fn ensure_property_complete(&mut self, end_offset: i64) {
        if self.nodes[self.current_parent].node_type == NodeType::Property {
            self.complete(end_offset);
        }
    }
}

impl Handler for TreeBuilder<'_> {
    fn object_begin(&mut self, at: At) {
        self.current_parent = self.push(NodeType::Object, at.offset, -1, None);
    }
    fn object_property(&mut self, name: &str, at: At) {
        self.current_parent = self.push(NodeType::Property, at.offset, -1, None);
        self.push(NodeType::String, at.offset, at.length, Some(Value::from(name)));
    }
    fn object_end(&mut self, at: At) {
        self.ensure_property_complete(at.end()); // in case of a missing value for a property
        self.complete(at.end());
        self.ensure_property_complete(at.end());
    }
    fn array_begin(&mut self, at: At) {
        self.current_parent = self.push(NodeType::Array, at.offset, -1, None);
    }
    fn array_end(&mut self, at: At) {
        self.complete(at.end());
        self.ensure_property_complete(at.end());
    }
    fn literal_value(&mut self, value: Value, node_type: NodeType, at: At) {
        self.push(node_type, at.offset, at.length, Some(value));
        self.ensure_property_complete(at.end());
    }
    fn comma(&mut self, at: At) {
        self.ensure_property_complete(at.offset);
    }
    fn error(&mut self, error: ParseErrorCode, at: At) {
        if let Some(errors) = &mut self.errors {
            errors.push(ParseError { error, offset: at.offset, length: at.length });
        }
    }
}

/// The value node at `path` under `root`; of a repeated key, the FIRST one that has a value.
pub fn find_node_at_location(root: &Node, path: &[Segment]) -> Option<Node> {
    let mut node = root.clone();
    for segment in path {
        node = match segment {
            Segment::Key(key) => {
                if node.node_type() != NodeType::Object {
                    return None;
                }
                let property = node.data().children.iter().map(|index| &node.tree[*index]).find(|property| {
                    property.children.len() == 2
                        && node.tree[property.children[0]].value.as_ref().and_then(Value::as_str) == Some(key.as_str())
                })?;
                node.at(property.children[1])
            }
            Segment::Index(index) => {
                if node.node_type() != NodeType::Array {
                    return None;
                }
                node.child(usize::try_from(*index).ok()?)?
            }
        };
    }
    Some(node)
}
