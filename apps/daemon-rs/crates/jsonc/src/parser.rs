//! Port of `jsonc-parser/lib/umd/impl/parser.js`.
use crate::ParseErrorCode;
use crate::json;
use crate::scanner::{JSONScanner, ScanError, SyntaxKind};
use crate::text::{decode, encode, substring};
use rt_core::{Error, Result};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::Cell;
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
    colon_offset: Option<i64>,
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
    /// Where a property's `:` is.
    pub fn colon_offset(&self) -> Option<i64> {
        self.data().colon_offset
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
    /// `(node.children ?? []).length`.
    pub fn children_len(&self) -> usize {
        self.data().children.len()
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

/// Where an offset is in the document; made by [`get_location`].
#[derive(Clone, Debug)]
pub struct Location {
    /// The previous property key (a `Property` node with its name as `value`) or literal value; it has no parent or children.
    pub previous_node: Option<Node>,
    /// The path to the offset; an incomplete key is `""`.
    pub path: JSONPath,
    /// Whether the offset is at a property key.
    pub is_at_property_key: bool,
}

impl Location {
    /// Whether the path matches: `"*"` stands for any one segment, `"**"` for any number of them.
    pub fn matches(&self, pattern: &[Segment]) -> bool {
        let mut k = 0;
        for segment in &self.path {
            let Some(p) = pattern.get(k) else { break };
            if p == segment || p.as_key() == Some("*") {
                k += 1;
            } else if p.as_key() != Some("**") {
                return false;
            }
        }
        k == pattern.len()
    }
}

/// Where a visitor call happened, and the path when the visitor asked for it.
struct At<'a> {
    offset: i64,
    length: i64,
    start_line: i64,
    start_character: i64,
    path: &'a [Segment],
}

/// Why a walk ended early.
enum Stop {
    /// The original's `throw earlyReturnException`.
    Early,
    TooDeep,
}
type Flow = std::result::Result<(), Stop>;

/// The callbacks of a walk. `visit`'s own, with its suppression rules, are the implementation for [`JSONVisitor`].
trait Handler {
    /// Whether `At::path` is kept up to date.
    const PATHS: bool = false;
    fn object_begin(&mut self, _at: &At) -> Flow {
        Ok(())
    }
    fn object_property(&mut self, _name: &str, _at: &At) -> Flow {
        Ok(())
    }
    fn object_end(&mut self, _at: &At) -> Flow {
        Ok(())
    }
    fn array_begin(&mut self, _at: &At) -> Flow {
        Ok(())
    }
    fn array_end(&mut self, _at: &At) -> Flow {
        Ok(())
    }
    fn literal_value(&mut self, _value: Value, _node_type: NodeType, _at: &At) -> Flow {
        Ok(())
    }
    fn separator(&mut self, _character: char, _at: &At) -> Flow {
        Ok(())
    }
    fn comment(&mut self, _at: &At) -> Flow {
        Ok(())
    }
    fn error(&mut self, _error: ParseErrorCode, _at: &At) -> Flow {
        Ok(())
    }
}

struct Walker<'a, H> {
    scanner: JSONScanner<'a>,
    json_path: JSONPath,
    options: ParseOptions,
    handler: &'a mut H,
}

/// An array or object being read. The original recurses here; this keeps its own stack.
enum Frame {
    Object { needs_comma: bool },
    Array { needs_comma: bool, is_first_element: bool },
}

/// What reading a value's first token led to.
enum Started {
    Container(Frame),
    Value(bool),
}

/// Calls a handler with the scanner's current token.
macro_rules! call {
    ($walker:expr, $method:ident $(, $arg:expr)*) => {{
        let at = At {
            offset: $walker.scanner.get_token_offset(),
            length: $walker.scanner.get_token_length(),
            start_line: $walker.scanner.get_token_start_line(),
            start_character: $walker.scanner.get_token_start_character(),
            path: &$walker.json_path,
        };
        $walker.handler.$method($($arg,)* &at)
    }};
}

impl<H: Handler> Walker<'_, H> {
    fn scan_next(&mut self) -> std::result::Result<SyntaxKind, Stop> {
        loop {
            let token = self.scanner.scan();
            match self.scanner.get_token_error() {
                ScanError::None => {}
                ScanError::InvalidUnicode => call!(self, error, ParseErrorCode::InvalidUnicode)?,
                ScanError::InvalidEscapeCharacter => call!(self, error, ParseErrorCode::InvalidEscapeCharacter)?,
                ScanError::UnexpectedEndOfNumber => call!(self, error, ParseErrorCode::UnexpectedEndOfNumber)?,
                ScanError::UnexpectedEndOfComment => {
                    if !self.options.disallow_comments {
                        call!(self, error, ParseErrorCode::UnexpectedEndOfComment)?;
                    }
                }
                ScanError::UnexpectedEndOfString => call!(self, error, ParseErrorCode::UnexpectedEndOfString)?,
                ScanError::InvalidCharacter => call!(self, error, ParseErrorCode::InvalidCharacter)?,
            }
            match token {
                SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia => {
                    if self.options.disallow_comments {
                        call!(self, error, ParseErrorCode::InvalidCommentToken)?;
                    } else {
                        call!(self, comment)?;
                    }
                }
                SyntaxKind::Unknown => call!(self, error, ParseErrorCode::InvalidSymbol)?,
                SyntaxKind::Trivia | SyntaxKind::LineBreakTrivia => {}
                token => return Ok(token),
            }
        }
    }

    fn handle_error(&mut self, error: ParseErrorCode, skip_until_after: &[SyntaxKind], skip_until: &[SyntaxKind]) -> Flow {
        call!(self, error, error)?;
        if skip_until_after.len() + skip_until.len() > 0 {
            let mut token = self.scanner.get_token();
            while token != SyntaxKind::EOF {
                if skip_until_after.contains(&token) {
                    self.scan_next()?;
                    break;
                } else if skip_until.contains(&token) {
                    break;
                }
                token = self.scan_next()?;
            }
        }
        Ok(())
    }

    fn token(&self) -> SyntaxKind {
        self.scanner.get_token()
    }

    fn parse_literal(&mut self) -> std::result::Result<bool, Stop> {
        let (value, node_type) = match self.token() {
            SyntaxKind::StringLiteral => (Value::String(self.scanner.get_token_value()), NodeType::String),
            SyntaxKind::NumericLiteral => match self.scanner.get_token_value().parse::<f64>() {
                Ok(value) => (json::number(value), NodeType::Number),
                Err(_) => {
                    self.handle_error(ParseErrorCode::InvalidNumberFormat, &[], &[])?;
                    (Value::from(0), NodeType::Number)
                }
            },
            SyntaxKind::NullKeyword => (Value::Null, NodeType::Null),
            SyntaxKind::TrueKeyword => (Value::Bool(true), NodeType::Boolean),
            SyntaxKind::FalseKeyword => (Value::Bool(false), NodeType::Boolean),
            _ => return Ok(false),
        };
        call!(self, literal_value, value, node_type)?;
        self.scan_next()?;
        Ok(true)
    }

    /// `parseValue`, up to the container's opening token.
    fn start_value(&mut self) -> std::result::Result<Started, Stop> {
        let frame = match self.token() {
            SyntaxKind::OpenBracketToken => {
                call!(self, array_begin)?;
                Frame::Array { needs_comma: false, is_first_element: true }
            }
            SyntaxKind::OpenBraceToken => {
                call!(self, object_begin)?;
                Frame::Object { needs_comma: false }
            }
            _ => return Ok(Started::Value(self.parse_literal()?)),
        };
        self.scan_next()?; // consume open brace or bracket
        Ok(Started::Container(frame))
    }

    /// The comma between two members. `true`: it was a trailing one, the container ends here.
    fn parse_comma(&mut self, needs_comma: bool, close: SyntaxKind) -> std::result::Result<bool, Stop> {
        if self.token() == SyntaxKind::CommaToken {
            if !needs_comma {
                self.handle_error(ParseErrorCode::ValueExpected, &[], &[])?;
            }
            call!(self, separator, ',')?;
            self.scan_next()?; // consume comma
            return Ok(self.token() == close && self.options.allow_trailing_comma);
        } else if needs_comma {
            self.handle_error(ParseErrorCode::CommaExpected, &[], &[])?;
        }
        Ok(false)
    }

    fn end_container(&mut self, close: SyntaxKind, expected: ParseErrorCode) -> Flow {
        if self.token() != close {
            self.handle_error(expected, &[close], &[])
        } else {
            self.scan_next().map(drop) // consume close brace or bracket
        }
    }

    /// Reads one value with everything in it; `false` when there is none at the current token.
    fn parse_value(&mut self) -> std::result::Result<bool, Stop> {
        const MEMBER_END: &[SyntaxKind] = &[SyntaxKind::CloseBraceToken, SyntaxKind::CommaToken];
        const ITEM_END: &[SyntaxKind] = &[SyntaxKind::CloseBracketToken, SyntaxKind::CommaToken];
        let mut stack: Vec<Frame> = Vec::new();
        // The value just read, not yet accounted for in its container.
        let mut finished: Option<bool> = None;
        loop {
            if finished.is_none() && stack.is_empty() {
                match self.start_value()? {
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
                            self.handle_error(ParseErrorCode::ValueExpected, &[], MEMBER_END)?;
                        }
                        if H::PATHS {
                            self.json_path.pop(); // remove processed property name
                        }
                        *needs_comma = true;
                    }
                    if !matches!(self.token(), SyntaxKind::CloseBraceToken | SyntaxKind::EOF)
                        && !self.parse_comma(*needs_comma, SyntaxKind::CloseBraceToken)?
                    {
                        if self.token() != SyntaxKind::StringLiteral {
                            self.handle_error(ParseErrorCode::PropertyNameExpected, &[], MEMBER_END)?;
                            self.handle_error(ParseErrorCode::ValueExpected, &[], MEMBER_END)?;
                            *needs_comma = true;
                            continue;
                        }
                        let name = self.scanner.get_token_value();
                        call!(self, object_property, &name)?;
                        if H::PATHS {
                            self.json_path.push(Segment::Key(name)); // add property name afterwards
                        }
                        self.scan_next()?;
                        if self.token() == SyntaxKind::ColonToken {
                            call!(self, separator, ':')?;
                            self.scan_next()?; // consume colon
                            start_next = true;
                        } else {
                            self.handle_error(ParseErrorCode::ColonExpected, &[], MEMBER_END)?;
                            finished = Some(true); // the property is over, without a value
                            continue;
                        }
                    }
                }
                Frame::Array { needs_comma, is_first_element } => {
                    if let Some(found) = finished.take() {
                        if !found {
                            self.handle_error(ParseErrorCode::ValueExpected, &[], ITEM_END)?;
                        }
                        *needs_comma = true;
                    }
                    if !matches!(self.token(), SyntaxKind::CloseBracketToken | SyntaxKind::EOF)
                        && !self.parse_comma(*needs_comma, SyntaxKind::CloseBracketToken)?
                    {
                        if *is_first_element {
                            *is_first_element = false;
                            if H::PATHS {
                                self.json_path.push(Segment::Index(0));
                            }
                        } else if let Some(Segment::Index(index)) = self.json_path.last_mut() {
                            *index += 1;
                        }
                        start_next = true;
                    }
                }
            }
            if start_next {
                match self.start_value()? {
                    Started::Container(_) if stack.len() >= MAX_DEPTH => return Err(Stop::TooDeep),
                    Started::Container(frame) => stack.push(frame),
                    Started::Value(found) => finished = Some(found),
                }
                continue;
            }
            match stack.pop() {
                Some(Frame::Object { .. }) => {
                    call!(self, object_end)?;
                    self.end_container(SyntaxKind::CloseBraceToken, ParseErrorCode::CloseBraceExpected)?;
                }
                Some(Frame::Array { is_first_element, .. }) => {
                    call!(self, array_end)?;
                    if H::PATHS && !is_first_element {
                        self.json_path.pop(); // remove array index
                    }
                    self.end_container(SyntaxKind::CloseBracketToken, ParseErrorCode::CloseBracketExpected)?;
                }
                None => {}
            }
            finished = Some(true);
        }
    }

    fn run(&mut self) -> std::result::Result<bool, Stop> {
        self.scan_next()?;
        if self.token() == SyntaxKind::EOF {
            if self.options.allow_empty_content {
                return Ok(true);
            }
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[])?;
            return Ok(false);
        }
        if !self.parse_value()? {
            self.handle_error(ParseErrorCode::ValueExpected, &[], &[])?;
            return Ok(false);
        }
        if self.token() != SyntaxKind::EOF {
            self.handle_error(ParseErrorCode::EndOfFileExpected, &[], &[])?;
        }
        Ok(true)
    }
}

/// `Ok(None)`: the handler ended the walk early.
fn walk<H: Handler>(text: &[u16], handler: &mut H, options: ParseOptions) -> Result<Option<bool>> {
    let mut walker = Walker { scanner: JSONScanner::new(Cow::Borrowed(text), false), json_path: Vec::new(), options, handler };
    match walker.run() {
        Ok(valid) => Ok(Some(valid)),
        Err(Stop::Early) => Ok(None),
        Err(Stop::TooDeep) => Err(Error::range_error("Maximum call stack size exceeded")),
    }
}

/// Finds where `position` is in the document: its path, and the key or value before it.
pub fn get_location(text: &str, position: i64) -> Result<Location> {
    let mut finder = LocationFinder { position, segments: Vec::new(), previous_node: None, is_at_property_key: false };
    walk(&encode(text), &mut finder, ParseOptions::default())?;
    let previous_node = finder.previous_node.map(|(node_type, value, offset, length)| Node {
        tree: Rc::new(vec![NodeData { node_type, value: Some(value), offset, length, colon_offset: None, parent: None, children: Vec::new() }]),
        index: 0,
    });
    Ok(Location { previous_node, path: finder.segments, is_at_property_key: finder.is_at_property_key })
}

struct LocationFinder {
    position: i64,
    segments: JSONPath,
    previous_node: Option<(NodeType, Value, i64, i64)>,
    is_at_property_key: bool,
}

impl LocationFinder {
    fn stop_if(&self, reached: bool) -> Flow {
        if reached { Err(Stop::Early) } else { Ok(()) }
    }
}

impl Handler for LocationFinder {
    fn object_begin(&mut self, at: &At) -> Flow {
        self.stop_if(self.position <= at.offset)?;
        self.previous_node = None;
        self.is_at_property_key = self.position > at.offset;
        self.segments.push(Segment::from("")); // a placeholder (will be replaced)
        Ok(())
    }
    fn object_property(&mut self, name: &str, at: &At) -> Flow {
        self.stop_if(self.position < at.offset)?;
        self.previous_node = Some((NodeType::Property, Value::from(name), at.offset, at.length));
        if let Some(last) = self.segments.last_mut() {
            *last = Segment::from(name);
        }
        self.stop_if(self.position <= at.offset + at.length)
    }
    fn object_end(&mut self, at: &At) -> Flow {
        self.stop_if(self.position <= at.offset)?;
        self.previous_node = None;
        self.segments.pop();
        Ok(())
    }
    fn array_begin(&mut self, at: &At) -> Flow {
        self.stop_if(self.position <= at.offset)?;
        self.previous_node = None;
        self.segments.push(Segment::Index(0));
        Ok(())
    }
    fn array_end(&mut self, at: &At) -> Flow {
        self.object_end(at)
    }
    fn literal_value(&mut self, value: Value, node_type: NodeType, at: &At) -> Flow {
        self.stop_if(self.position < at.offset)?;
        self.previous_node = Some((node_type, value, at.offset, at.length));
        self.stop_if(self.position <= at.offset + at.length)
    }
    fn separator(&mut self, character: char, at: &At) -> Flow {
        self.stop_if(self.position <= at.offset)?;
        if character == ':' && matches!(self.previous_node, Some((NodeType::Property, ..))) {
            self.is_at_property_key = false;
            self.previous_node = None;
        } else if character == ',' {
            match self.segments.last_mut() {
                Some(Segment::Index(index)) => *index += 1,
                Some(key) => {
                    self.is_at_property_key = true;
                    *key = Segment::from("");
                }
                None => {}
            }
            self.previous_node = None;
        }
        Ok(())
    }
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
    fn end(&mut self) -> Flow {
        match self.stack.pop() {
            Some(Partial::Array(items)) => self.on_value(Value::Array(items), false),
            Some(Partial::Object { map, null_proto, .. }) => self.on_value(Value::Object(json::js_key_order(map)), null_proto),
            None => {}
        }
        Ok(())
    }
}

impl Handler for ValueBuilder<'_> {
    fn object_begin(&mut self, _at: &At) -> Flow {
        self.stack.push(Partial::Object { map: Map::new(), current_property: None, null_proto: false });
        Ok(())
    }
    fn object_property(&mut self, name: &str, _at: &At) -> Flow {
        if let Some(Partial::Object { current_property, .. }) = self.stack.last_mut() {
            *current_property = Some(name.to_owned());
        }
        Ok(())
    }
    fn object_end(&mut self, _at: &At) -> Flow {
        self.end()
    }
    fn array_begin(&mut self, _at: &At) -> Flow {
        self.stack.push(Partial::Array(Vec::new()));
        Ok(())
    }
    fn array_end(&mut self, _at: &At) -> Flow {
        self.end()
    }
    fn literal_value(&mut self, value: Value, node_type: NodeType, _at: &At) -> Flow {
        self.on_value(value, node_type == NodeType::Null);
        Ok(())
    }
    fn error(&mut self, error: ParseErrorCode, at: &At) -> Flow {
        if let Some(errors) = &mut self.errors {
            errors.push(ParseError { error, offset: at.offset, length: at.length });
        }
        Ok(())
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
        self.nodes.push(NodeData { node_type, value, offset, length, colon_offset: None, parent, children: Vec::new() });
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
    fn object_begin(&mut self, at: &At) -> Flow {
        self.current_parent = self.push(NodeType::Object, at.offset, -1, None);
        Ok(())
    }
    fn object_property(&mut self, name: &str, at: &At) -> Flow {
        self.current_parent = self.push(NodeType::Property, at.offset, -1, None);
        self.push(NodeType::String, at.offset, at.length, Some(Value::from(name)));
        Ok(())
    }
    fn object_end(&mut self, at: &At) -> Flow {
        self.ensure_property_complete(at.offset + at.length); // in case of a missing value for a property
        self.complete(at.offset + at.length);
        self.ensure_property_complete(at.offset + at.length);
        Ok(())
    }
    fn array_begin(&mut self, at: &At) -> Flow {
        self.current_parent = self.push(NodeType::Array, at.offset, -1, None);
        Ok(())
    }
    fn array_end(&mut self, at: &At) -> Flow {
        self.complete(at.offset + at.length);
        self.ensure_property_complete(at.offset + at.length);
        Ok(())
    }
    fn literal_value(&mut self, value: Value, node_type: NodeType, at: &At) -> Flow {
        self.push(node_type, at.offset, at.length, Some(value));
        self.ensure_property_complete(at.offset + at.length);
        Ok(())
    }
    fn separator(&mut self, character: char, at: &At) -> Flow {
        if self.nodes[self.current_parent].node_type == NodeType::Property {
            if character == ':' {
                self.nodes[self.current_parent].colon_offset = Some(at.offset);
            } else if character == ',' {
                self.ensure_property_complete(at.offset);
            }
        }
        Ok(())
    }
    fn error(&mut self, error: ParseErrorCode, at: &At) -> Flow {
        if let Some(errors) = &mut self.errors {
            errors.push(ParseError { error, offset: at.offset, length: at.length });
        }
        Ok(())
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

/// The path of a node from the root of its tree.
pub fn get_node_path(node: &Node) -> JSONPath {
    let mut path = Vec::new();
    let mut node = node.clone();
    while let Some(parent) = node.parent() {
        match parent.node_type() {
            NodeType::Property => {
                let key = parent.child(0).and_then(|key| Some(key.value()?.as_str()?.to_owned()));
                path.extend(key.map(Segment::Key));
            }
            NodeType::Array => {
                path.extend(parent.data().children.iter().position(|index| *index == node.index).map(Segment::from));
            }
            _ => {}
        }
        node = parent;
    }
    path.reverse();
    path
}

/// The value of a node; `None` for a property node. Unlike [`parse`], it keeps a `"__proto__"` key.
pub fn get_node_value(node: &Node) -> Option<Value> {
    let tree = &node.tree;
    let mut end = node.index;
    while let Some(last) = tree[end].children.last() {
        end = *last;
    }
    // Descendants come after their parent in the tree: from the last one back, a node's children are ready when it is reached.
    let mut values: Vec<Option<Value>> = vec![None; end + 1 - node.index];
    for index in (node.index..=end).rev() {
        let data = &tree[index];
        let value = match data.node_type {
            NodeType::Array => Some(Value::Array(data.children.iter().filter_map(|child| values[child - node.index].take()).collect())),
            NodeType::Object => {
                let mut map = Map::new();
                for property in &data.children {
                    let [key, value] = tree[*property].children.as_slice() else { continue };
                    let key = tree[*key].value.as_ref().and_then(Value::as_str);
                    if let (Some(key), Some(value)) = (key, values[value - node.index].take()) {
                        map.insert(key.to_owned(), value);
                    }
                }
                Some(Value::Object(json::js_key_order(map)))
            }
            NodeType::Property => None,
            NodeType::Null | NodeType::String | NodeType::Number | NodeType::Boolean => data.value.clone(),
        };
        values[index - node.index] = value;
    }
    values.swap_remove(0)
}

/// The innermost node around `offset`; with `include_right_bound`, a node that ends at `offset` counts too.
pub fn find_node_at_offset(node: &Node, offset: i64, include_right_bound: bool) -> Option<Node> {
    let contains = |node: &NodeData| {
        let end = node.offset + node.length;
        (offset >= node.offset && offset < end) || (include_right_bound && offset == end)
    };
    if !contains(node.data()) {
        return None;
    }
    let mut index = node.index;
    loop {
        let children = &node.tree[index].children;
        match children.iter().take_while(|child| node.tree[**child].offset <= offset).find(|child| contains(&node.tree[**child])) {
            Some(child) => index = *child,
            None => return Some(node.at(index)),
        }
    }
}

/// Gives the path of the document element being visited, from inside a [`JSONVisitor`] callback.
pub type PathSupplier<'p> = &'p dyn Fn() -> JSONPath;

/// The callbacks of [`visit`], all optional. Their numbers are the token's `offset`, `length`, `start_line` and `start_character` (from 0).
#[derive(Default)]
pub struct JSONVisitor<'a> {
    /// At `{`. Returning `false` skips the object's contents (TS's `void` is `true`).
    pub on_object_begin: Option<Box<dyn FnMut(i64, i64, i64, i64, PathSupplier) -> bool + 'a>>,
    /// At a property's name; the path is the enclosing object's.
    pub on_object_property: Option<Box<dyn FnMut(&str, i64, i64, i64, i64, PathSupplier) + 'a>>,
    /// At `}`, or where the object breaks off.
    pub on_object_end: Option<Box<dyn FnMut(i64, i64, i64, i64) + 'a>>,
    /// At `[`. Returning `false` skips the array's items (TS's `void` is `true`).
    pub on_array_begin: Option<Box<dyn FnMut(i64, i64, i64, i64, PathSupplier) -> bool + 'a>>,
    /// At `]`, or where the array breaks off.
    pub on_array_end: Option<Box<dyn FnMut(i64, i64, i64, i64) + 'a>>,
    /// At a string, number, boolean or null value.
    pub on_literal_value: Option<Box<dyn FnMut(&Value, i64, i64, i64, i64, PathSupplier) + 'a>>,
    /// At a `','` or `':'`.
    pub on_separator: Option<Box<dyn FnMut(char, i64, i64, i64, i64) + 'a>>,
    /// At a comment, when comments are allowed.
    pub on_comment: Option<Box<dyn FnMut(i64, i64, i64, i64) + 'a>>,
    /// At a syntax error.
    pub on_error: Option<Box<dyn FnMut(ParseErrorCode, i64, i64, i64, i64) + 'a>>,
}

struct Visiting<'v, 'a> {
    visitor: &'v mut JSONVisitor<'a>,
    /// Depth of the begin callbacks suppressed; the others are called only at 0. As in the original, a container
    /// whose begin callback is not set does not add to it, but its end callback takes from it.
    suppressed_callbacks: usize,
}

impl Visiting<'_, '_> {
    fn end(suppressed_callbacks: &mut usize, callback: &mut Option<Box<dyn FnMut(i64, i64, i64, i64) + '_>>, at: &At) -> Flow {
        if let Some(callback) = callback {
            *suppressed_callbacks = suppressed_callbacks.saturating_sub(1);
            if *suppressed_callbacks == 0 {
                callback(at.offset, at.length, at.start_line, at.start_character);
            }
        }
        Ok(())
    }
    fn begin(
        suppressed_callbacks: &mut usize,
        callback: &mut Option<Box<dyn FnMut(i64, i64, i64, i64, PathSupplier) -> bool + '_>>,
        at: &At,
    ) -> Flow {
        if let Some(callback) = callback {
            if *suppressed_callbacks > 0 {
                *suppressed_callbacks += 1;
            } else if !callback(at.offset, at.length, at.start_line, at.start_character, &|| at.path.to_vec()) {
                *suppressed_callbacks = 1;
            }
        }
        Ok(())
    }
}

impl Handler for Visiting<'_, '_> {
    const PATHS: bool = true;
    fn object_begin(&mut self, at: &At) -> Flow {
        Self::begin(&mut self.suppressed_callbacks, &mut self.visitor.on_object_begin, at)
    }
    fn object_property(&mut self, name: &str, at: &At) -> Flow {
        if let Some(f) = self.visitor.on_object_property.as_mut().filter(|_| self.suppressed_callbacks == 0) {
            f(name, at.offset, at.length, at.start_line, at.start_character, &|| at.path.to_vec());
        }
        Ok(())
    }
    fn object_end(&mut self, at: &At) -> Flow {
        Self::end(&mut self.suppressed_callbacks, &mut self.visitor.on_object_end, at)
    }
    fn array_begin(&mut self, at: &At) -> Flow {
        Self::begin(&mut self.suppressed_callbacks, &mut self.visitor.on_array_begin, at)
    }
    fn array_end(&mut self, at: &At) -> Flow {
        Self::end(&mut self.suppressed_callbacks, &mut self.visitor.on_array_end, at)
    }
    fn literal_value(&mut self, value: Value, _node_type: NodeType, at: &At) -> Flow {
        if let Some(f) = self.visitor.on_literal_value.as_mut().filter(|_| self.suppressed_callbacks == 0) {
            f(&value, at.offset, at.length, at.start_line, at.start_character, &|| at.path.to_vec());
        }
        Ok(())
    }
    fn separator(&mut self, character: char, at: &At) -> Flow {
        if let Some(f) = self.visitor.on_separator.as_mut().filter(|_| self.suppressed_callbacks == 0) {
            f(character, at.offset, at.length, at.start_line, at.start_character);
        }
        Ok(())
    }
    fn comment(&mut self, at: &At) -> Flow {
        if let Some(f) = self.visitor.on_comment.as_mut().filter(|_| self.suppressed_callbacks == 0) {
            f(at.offset, at.length, at.start_line, at.start_character);
        }
        Ok(())
    }
    fn error(&mut self, error: ParseErrorCode, at: &At) -> Flow {
        if let Some(f) = self.visitor.on_error.as_mut().filter(|_| self.suppressed_callbacks == 0) {
            f(error, at.offset, at.length, at.start_line, at.start_character);
        }
        Ok(())
    }
}

/// Parses the text, calling `visitor` for each element reached; `false` when it holds no value.
pub fn visit(text: &str, visitor: &mut JSONVisitor, options: ParseOptions) -> Result<bool> {
    let mut visiting = Visiting { visitor, suppressed_callbacks: 0 };
    Ok(walk(&encode(text), &mut visiting, options)?.unwrap_or(true))
}

/// Removes the comments; with `replace_ch`, each of their characters but line breaks becomes it (a JS replacement string).
/// As in the original, the replacement also covers the character before each comment a second time.
pub fn strip_comments(text: &str, replace_ch: Option<&str>) -> String {
    let units = encode(text);
    let mut scanner = JSONScanner::new(Cow::Borrowed(&units), false);
    let mut parts: Vec<u16> = Vec::new();
    let mut offset = 0;
    loop {
        let pos = scanner.get_position();
        let kind = scanner.scan();
        if matches!(kind, SyntaxKind::LineCommentTrivia | SyntaxKind::BlockCommentTrivia | SyntaxKind::EOF) {
            if offset != pos {
                parts.extend_from_slice(substring(&units, offset, pos));
            }
            if let Some(replace_ch) = replace_ch {
                replace_all_but_line_breaks(scanner.token_value_units(), &encode(replace_ch), &mut parts);
            }
            offset = scanner.get_position();
        }
        if kind == SyntaxKind::EOF {
            return decode(&parts);
        }
    }
}

/// `value.replace(/[^\r\n]/g, replacement)`, with the replacement's `$$`, `$&`, `` $` `` and `$'`.
fn replace_all_but_line_breaks(value: &[u16], replacement: &[u16], out: &mut Vec<u16>) {
    const DOLLAR: u16 = b'$' as u16;
    for (i, unit) in value.iter().enumerate() {
        if *unit == 0x0a || *unit == 0x0d {
            out.push(*unit);
            continue;
        }
        let mut rest = replacement;
        while let Some((c, tail)) = rest.split_first() {
            let next = if *c == DOLLAR { tail.first().and_then(|n| u8::try_from(*n).ok()) } else { None };
            rest = tail.get(1..).unwrap_or(&[]);
            match next {
                Some(b'$') => out.push(DOLLAR),
                Some(b'&') => out.push(*unit),
                Some(b'`') => out.extend_from_slice(&value[..i]),
                Some(b'\'') => out.extend_from_slice(&value[i + 1..]),
                _ => {
                    out.push(*c);
                    rest = tail;
                }
            }
        }
    }
}
