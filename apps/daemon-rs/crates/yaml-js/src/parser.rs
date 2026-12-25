//! Lexical tokens → a concrete syntax tree.
use crate::js::{self, NL, index_of};
use crate::lexer;

/// `token.type`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum T {
    ByteOrderMark,
    DocMode,
    FlowErrorEnd,
    Scalar,
    DocStart,
    DocEnd,
    Newline,
    SeqItemInd,
    ExplicitKeyInd,
    MapValueInd,
    FlowMapStart,
    FlowMapEnd,
    FlowSeqStart,
    FlowSeqEnd,
    Comma,
    Space,
    Comment,
    DirectiveLine,
    Alias,
    Anchor,
    Tag,
    SingleQuotedScalar,
    DoubleQuotedScalar,
    BlockScalarHeader,
    // tokens with structure
    BlockScalar,
    BlockMap,
    BlockSeq,
    FlowCollection,
    Document,
    Directive,
    Error,
}
impl T {
    pub fn name(self) -> &'static str {
        match self {
            T::ByteOrderMark => "byte-order-mark",
            T::DocMode => "doc-mode",
            T::FlowErrorEnd => "flow-error-end",
            T::Scalar => "scalar",
            T::DocStart => "doc-start",
            T::DocEnd => "doc-end",
            T::Newline => "newline",
            T::SeqItemInd => "seq-item-ind",
            T::ExplicitKeyInd => "explicit-key-ind",
            T::MapValueInd => "map-value-ind",
            T::FlowMapStart => "flow-map-start",
            T::FlowMapEnd => "flow-map-end",
            T::FlowSeqStart => "flow-seq-start",
            T::FlowSeqEnd => "flow-seq-end",
            T::Comma => "comma",
            T::Space => "space",
            T::Comment => "comment",
            T::DirectiveLine => "directive-line",
            T::Alias => "alias",
            T::Anchor => "anchor",
            T::Tag => "tag",
            T::SingleQuotedScalar => "single-quoted-scalar",
            T::DoubleQuotedScalar => "double-quoted-scalar",
            T::BlockScalarHeader => "block-scalar-header",
            T::BlockScalar => "block-scalar",
            T::BlockMap => "block-map",
            T::BlockSeq => "block-seq",
            T::FlowCollection => "flow-collection",
            T::Document => "document",
            T::Directive => "directive",
            T::Error => "error",
        }
    }
}

fn token_type(source: &[u16]) -> Option<T> {
    let c = |i: usize| js::at(source, i as i64);
    Some(match (source.len(), c(0)) {
        (0, _) | (1, '\n') => T::Newline,
        (1, '\u{feff}') => T::ByteOrderMark,
        (1, '\x02') => T::DocMode,
        (1, '\x18') => T::FlowErrorEnd,
        (1, '\x1f') => T::Scalar,
        (2, '\r') if c(1) == '\n' => T::Newline,
        (3, '-') if c(1) == '-' && c(2) == '-' => T::DocStart,
        (3, '.') if c(1) == '.' && c(2) == '.' => T::DocEnd,
        (1, '-') => T::SeqItemInd,
        (1, '?') => T::ExplicitKeyInd,
        (1, ':') => T::MapValueInd,
        (1, '{') => T::FlowMapStart,
        (1, '}') => T::FlowMapEnd,
        (1, '[') => T::FlowSeqStart,
        (1, ']') => T::FlowSeqEnd,
        (1, ',') => T::Comma,
        (_, ' ' | '\t') => T::Space,
        (_, '#') => T::Comment,
        (_, '%') => T::DirectiveLine,
        (_, '*') => T::Alias,
        (_, '&') => T::Anchor,
        (_, '!') => T::Tag,
        (_, '\'') => T::SingleQuotedScalar,
        (_, '"') => T::DoubleQuotedScalar,
        (_, '|' | '>') => T::BlockScalarHeader,
        _ => return None,
    })
}

/// A token of one lexeme.
#[derive(Clone, Debug)]
pub struct SourceToken<'a> {
    pub ty: T,
    pub offset: i64,
    pub indent: i64,
    pub source: &'a [u16],
    /// Set on an error token.
    pub message: Option<String>,
}

/// A collection item: `start` before the key or value, `sep` between them.
#[derive(Debug, Default)]
pub struct Item<'a> {
    pub start: Vec<SourceToken<'a>>,
    pub explicit_key: bool,
    pub key: Option<Box<Token<'a>>>,
    pub sep: Option<Vec<SourceToken<'a>>>,
    pub value: Option<Box<Token<'a>>>,
}
impl<'a> Item<'a> {
    fn start(start: Vec<SourceToken<'a>>) -> Self {
        Item { start, ..Item::default() }
    }
}

/// A CST node. Which members are used depends on `ty`.
#[derive(Debug)]
pub struct Token<'a> {
    pub ty: T,
    pub offset: i64,
    /// `None` where the token has no `indent` member.
    pub indent: Option<i64>,
    pub source: &'a [u16],
    pub message: Option<String>,
    /// `document`: what precedes the value.
    pub start: Vec<SourceToken<'a>>,
    /// `document`: the value.
    pub value: Option<Box<Token<'a>>>,
    /// `flow-collection`: the `{` or `[`.
    pub open: Option<SourceToken<'a>>,
    pub items: Vec<Item<'a>>,
    /// `block-scalar`: the header and what follows it.
    pub props: Vec<SourceToken<'a>>,
    pub end: Option<Vec<SourceToken<'a>>>,
}
impl<'a> Token<'a> {
    pub fn new(ty: T, offset: i64, indent: Option<i64>, source: &'a [u16]) -> Self {
        Token { ty, offset, indent, source, message: None, start: Vec::new(), value: None, open: None, items: Vec::new(), props: Vec::new(), end: None }
    }
    /// The end offset an error at the token spans to.
    pub fn error_end(&self) -> i64 {
        self.offset
            + match self.ty {
                T::BlockMap | T::BlockSeq | T::FlowCollection | T::Document => 1,
                _ => self.source.len() as i64,
            }
    }
}
/// Iterative, as a source can nest deeper than the stack.
impl Drop for Token<'_> {
    fn drop(&mut self) {
        if self.value.is_none() && self.items.is_empty() {
            return;
        }
        let mut pending: Vec<Box<Token<'_>>> = self.value.take().into_iter().collect();
        let mut items = std::mem::take(&mut self.items);
        loop {
            for mut item in items.drain(..) {
                pending.extend(item.key.take());
                pending.extend(item.value.take());
            }
            let Some(mut token) = pending.pop() else { break };
            pending.extend(token.value.take());
            items = std::mem::take(&mut token.items);
        }
    }
}

fn includes(list: &[SourceToken<'_>], ty: T) -> bool {
    list.iter().any(|t| t.ty == ty)
}
fn all_empty(list: &[SourceToken<'_>]) -> bool {
    list.iter().all(|t| matches!(t.ty, T::Space | T::Comment | T::Newline))
}
fn is_flow_token(t: &Token<'_>) -> bool {
    matches!(t.ty, T::Alias | T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar | T::FlowCollection)
}
/// `getFirstKeyStartProps(getPrevProps(parent))`: takes the props on the line of an implicit first key out of the parent.
fn take_first_key_props<'a>(parent: Option<&mut Token<'a>>) -> Vec<SourceToken<'a>> {
    let prev = match parent {
        Some(p) if p.ty == T::Document => Some(&mut p.start),
        Some(p) if p.ty == T::BlockMap => p.items.last_mut().map(|it| it.sep.as_mut().unwrap_or(&mut it.start)),
        Some(p) if p.ty == T::BlockSeq => p.items.last_mut().map(|it| &mut it.start),
        _ => None,
    };
    prev.map(first_key_start_props).unwrap_or_default()
}
fn first_key_start_props<'a>(prev: &mut Vec<SourceToken<'a>>) -> Vec<SourceToken<'a>> {
    let is_stop = |t: &SourceToken<'_>| matches!(t.ty, T::DocStart | T::ExplicitKeyInd | T::MapValueInd | T::SeqItemInd | T::Newline);
    let mut i = prev.iter().rposition(is_stop).map_or(0, |i| i + 1);
    while prev.get(i).is_some_and(|t| t.ty == T::Space) {
        i += 1;
    }
    prev.split_off(i.min(prev.len()))
}
fn fix_flow_seq_items(fc: &mut Token<'_>) {
    if !fc.open.as_ref().is_some_and(|s| s.ty == T::FlowSeqStart) {
        return;
    }
    for it in &mut fc.items {
        if it.value.is_some() || includes(&it.start, T::ExplicitKeyInd) || it.sep.as_ref().is_none_or(|sep| includes(sep, T::MapValueInd)) {
            continue;
        }
        let sep = it.sep.take().unwrap_or_default();
        it.value = it.key.take();
        match &mut it.value {
            Some(v) if is_flow_token(v) => match &mut v.end {
                Some(end) => end.extend(sep),
                None => v.end = Some(sep),
            },
            _ => it.start.extend(sep),
        }
    }
}

struct Parser<'a> {
    /// If true, space and sequence indicators count as indentation.
    at_new_line: bool,
    /// If true, the next token is a scalar value.
    at_scalar: bool,
    indent: i64,
    offset: i64,
    /// On the same line with a block map key.
    on_key_line: bool,
    /// The top is the node being built.
    stack: Vec<Token<'a>>,
    source: &'a [u16],
    ty: T,
    line_starts: Vec<i64>,
    out: Vec<Token<'a>>,
}

/// The tokens of the stream (documents, directives, comments, errors) and the offset of each line start.
pub fn parse(source: &[u16]) -> (Vec<Token<'_>>, Vec<i64>) {
    let mut p = Parser {
        at_new_line: true,
        at_scalar: false,
        indent: 0,
        offset: 0,
        on_key_line: false,
        stack: Vec::new(),
        source: &[],
        ty: T::Newline,
        line_starts: vec![0],
        out: Vec::new(),
    };
    for lexeme in lexer::lex(source) {
        p.next(lexeme);
    }
    while !p.stack.is_empty() {
        p.pop();
    }
    (std::mem::take(&mut p.out), std::mem::take(&mut p.line_starts))
}

impl<'a> Parser<'a> {
    fn next(&mut self, source: &'a [u16]) {
        self.source = source;
        let len = source.len() as i64;
        if self.at_scalar {
            self.at_scalar = false;
            self.step();
            self.offset += len;
            return;
        }
        let Some(ty) = token_type(source) else {
            let error = self.error(format!("Not a YAML token: {}", js::s(source)));
            self.pop_token(error);
            self.offset += len;
            return;
        };
        self.ty = ty;
        if ty == T::Scalar {
            self.at_new_line = false;
            self.at_scalar = true;
            return;
        }
        self.step();
        match ty {
            T::Newline => {
                self.at_new_line = true;
                self.indent = 0;
                self.line_starts.push(self.offset + len);
            }
            T::Space => {
                if self.at_new_line && js::at(source, 0) == ' ' {
                    self.indent += len;
                }
            }
            T::ExplicitKeyInd | T::MapValueInd | T::SeqItemInd => {
                if self.at_new_line {
                    self.indent += len;
                }
            }
            T::DocMode | T::FlowErrorEnd => return,
            _ => self.at_new_line = false,
        }
        self.offset += len;
    }

    fn error(&self, message: String) -> Token<'a> {
        let mut t = Token::new(T::Error, self.offset, None, self.source);
        t.message = Some(message);
        t
    }
    fn source_token(&self) -> SourceToken<'a> {
        SourceToken { ty: self.ty, offset: self.offset, indent: self.indent, source: self.source, message: None }
    }

    /// Hands the lexeme to the node on top, again while that only closes the node.
    fn step(&mut self) {
        loop {
            let top = self.stack.last().map(|t| t.ty);
            if self.ty == T::DocEnd && top != Some(T::DocEnd) {
                while !self.stack.is_empty() {
                    self.pop();
                }
                self.stack.push(Token::new(T::DocEnd, self.offset, None, self.source));
                return;
            }
            let again = match top {
                None => {
                    self.stream();
                    false
                }
                Some(T::Document) => self.document(),
                Some(T::Alias | T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar) => self.scalar(),
                Some(T::BlockScalar) => self.block_scalar(),
                Some(T::BlockMap) => self.block_map(),
                Some(T::BlockSeq) => self.block_sequence(),
                Some(T::FlowCollection) => self.flow_collection(),
                Some(T::DocEnd) => {
                    self.document_end();
                    false
                }
                _ => {
                    self.pop();
                    false
                }
            };
            if !again {
                return;
            }
        }
    }

    fn pop(&mut self) {
        match self.stack.pop() {
            Some(token) => self.pop_token(token),
            None => {
                let mut error = self.error("Tried to pop an empty stack".into());
                error.source = &[];
                self.out.push(error);
            }
        }
    }
    /// Adds a finished token to its parent, the top of the stack.
    fn pop_token(&mut self, mut token: Token<'a>) {
        let Some(top) = self.stack.last_mut() else {
            self.out.push(token);
            return;
        };
        if token.ty == T::BlockScalar {
            // Block scalars use their parent rather than header indent
            token.indent = Some(top.indent.unwrap_or(0));
        } else if token.ty == T::FlowCollection && top.ty == T::Document {
            // Ignore all indent for top-level flow collections
            token.indent = Some(0);
        }
        if token.ty == T::FlowCollection {
            fix_flow_seq_items(&mut token);
        }
        // Trailing empty lines and comments of a nested block belong to its parent.
        let trailing = |token: &mut Token<'a>| {
            if !matches!(token.ty, T::BlockMap | T::BlockSeq) {
                return None;
            }
            let indent = token.indent.unwrap_or(0);
            let last = token.items.last()?;
            let moves = last.sep.is_none()
                && last.value.is_none()
                && !last.start.is_empty()
                && all_empty(&last.start)
                && (indent == 0 || last.start.iter().all(|st| st.ty != T::Comment || st.indent < indent));
            if moves { token.items.pop().map(|it| it.start) } else { None }
        };
        match top.ty {
            T::Document => {
                if let Some(start) = trailing(&mut token) {
                    top.end = Some(start);
                }
                top.value = Some(Box::new(token));
            }
            T::BlockScalar => {
                let message = token.message.take();
                top.props.push(SourceToken { ty: token.ty, offset: token.offset, indent: token.indent.unwrap_or(0), source: token.source, message }); // error
            }
            T::BlockMap => match top.items.last_mut() {
                Some(it) if it.value.is_none() && it.sep.is_some() => {
                    let start = trailing(&mut token);
                    it.value = Some(Box::new(token));
                    top.items.extend(start.map(Item::start));
                }
                Some(it) if it.value.is_none() => {
                    it.key = Some(Box::new(token));
                    it.sep = Some(Vec::new());
                    self.on_key_line = !it.explicit_key;
                }
                _ => {
                    top.items.push(Item { key: Some(Box::new(token)), sep: Some(Vec::new()), ..Item::default() });
                    self.on_key_line = true;
                }
            },
            T::BlockSeq => {
                let start = trailing(&mut token);
                let value = Some(Box::new(token));
                match top.items.last_mut() {
                    Some(it) if it.value.is_none() => it.value = value,
                    _ => top.items.push(Item { value, ..Item::default() }),
                }
                top.items.extend(start.map(Item::start));
            }
            T::FlowCollection => match top.items.last_mut() {
                Some(it) if it.value.is_none() => {
                    if it.sep.is_some() {
                        it.value = Some(Box::new(token));
                    } else {
                        it.key = Some(Box::new(token));
                        it.sep = Some(Vec::new());
                    }
                }
                _ => top.items.push(Item { key: Some(Box::new(token)), sep: Some(Vec::new()), ..Item::default() }),
            },
            _ => {
                self.pop();
                self.pop_token(token);
            }
        }
    }

    fn stream(&mut self) {
        let token = match self.ty {
            T::DirectiveLine => Token::new(T::Directive, self.offset, None, self.source),
            T::ByteOrderMark | T::Space | T::Comment | T::Newline => Token::new(self.ty, self.offset, Some(self.indent), self.source),
            T::DocMode | T::DocStart => {
                let mut doc = Token::new(T::Document, self.offset, None, &[]);
                if self.ty == T::DocStart {
                    doc.start.push(self.source_token());
                }
                self.stack.push(doc);
                return;
            }
            _ => self.error(format!("Unexpected {} token in YAML stream", self.ty.name())),
        };
        self.out.push(token);
    }
    fn document(&mut self) -> bool {
        let st = self.source_token();
        let Some(doc) = self.stack.last_mut() else { return false };
        if doc.value.is_some() {
            return self.line_end();
        }
        match self.ty {
            T::DocStart => {
                if !all_empty(&doc.start) {
                    self.pop();
                    return true;
                }
                doc.start.push(st);
                return false;
            }
            T::Anchor | T::Tag | T::Space | T::Comment | T::Newline => {
                doc.start.push(st);
                return false;
            }
            _ => {}
        }
        match self.start_block_value() {
            Some(bv) => self.stack.push(bv),
            None => {
                let error = self.error(format!("Unexpected {} token in YAML document", self.ty.name()));
                self.out.push(error);
            }
        }
        false
    }
    fn scalar(&mut self) -> bool {
        if self.ty != T::MapValueInd {
            return self.line_end();
        }
        let Some(mut scalar) = self.stack.pop() else { return false };
        let start = take_first_key_props(self.stack.last_mut());
        let mut sep = scalar.end.take().unwrap_or_default();
        sep.push(self.source_token());
        self.push_map_with_key(start, scalar, sep);
        false
    }
    /// Replaces the node on top, already taken off, by a map that has it as its first key.
    fn push_map_with_key(&mut self, start: Vec<SourceToken<'a>>, key: Token<'a>, sep: Vec<SourceToken<'a>>) {
        let mut map = Token::new(T::BlockMap, key.offset, key.indent, &[]);
        map.items.push(Item { start, key: Some(Box::new(key)), sep: Some(sep), ..Item::default() });
        self.on_key_line = true;
        self.stack.push(map);
    }
    fn count_lines_in_source(&mut self) {
        let mut nl = index_of(self.source, NL, 0) + 1;
        while nl != 0 {
            self.line_starts.push(self.offset + nl);
            nl = index_of(self.source, NL, nl) + 1;
        }
    }
    fn block_scalar(&mut self) -> bool {
        match self.ty {
            T::Space | T::Comment | T::Newline => {
                let st = self.source_token();
                if let Some(scalar) = self.stack.last_mut() {
                    scalar.props.push(st);
                }
                false
            }
            T::Scalar => {
                if let Some(scalar) = self.stack.last_mut() {
                    scalar.source = self.source;
                }
                // block-scalar source includes trailing newline
                self.at_new_line = true;
                self.indent = 0;
                self.count_lines_in_source();
                self.pop();
                false
            }
            _ => {
                self.pop();
                true
            }
        }
    }
    /// A newline, space or comment inside a block collection.
    fn block_filler(&mut self) {
        let st = self.source_token();
        let Some(top) = self.stack.last_mut() else { return };
        let (n, indent) = (top.items.len(), top.indent.unwrap_or(0));
        let prev_ends = n >= 2 && top.items[n - 2].value.as_ref().is_some_and(|v| v.end.is_some());
        let Some(it) = top.items.last_mut() else { return };
        if self.ty == T::Newline {
            if let Some(value) = &mut it.value {
                match &mut value.end {
                    Some(end) if end.last().is_some_and(|t| t.ty == T::Comment) => end.push(st),
                    _ => top.items.push(Item::start(vec![st])),
                }
            } else {
                it.sep.as_mut().unwrap_or(&mut it.start).push(st);
            }
            return;
        }
        if it.value.is_some() {
            top.items.push(Item::start(vec![st]));
        } else if let Some(sep) = &mut it.sep {
            sep.push(st);
        } else {
            let at_indented_comment = self.ty == T::Comment && self.indent > indent && it.start.iter().all(|t| matches!(t.ty, T::Newline | T::Space));
            if at_indented_comment && prev_ends {
                let start = top.items.pop().map(|it| it.start).unwrap_or_default();
                if let Some(end) = top.items.last_mut().and_then(|it| it.value.as_mut()).and_then(|v| v.end.as_mut()) {
                    end.extend(start);
                    end.push(st);
                }
                return;
            }
            it.start.push(st);
        }
    }
    fn new_block_map(&self, item: Item<'a>) -> Token<'a> {
        let mut map = Token::new(T::BlockMap, self.offset, Some(self.indent), &[]);
        map.items.push(item);
        map
    }
    fn block_map(&mut self) -> bool {
        if matches!(self.ty, T::Newline | T::Space | T::Comment) {
            if self.ty == T::Newline {
                self.on_key_line = false;
            }
            self.block_filler();
            return false;
        }
        let st = self.source_token();
        let Some(map) = self.stack.last_mut() else { return false };
        let map_indent = map.indent.unwrap_or(0);
        if self.indent < map_indent {
            self.pop();
            return true;
        }
        let Some(it) = map.items.last_mut() else { return false };
        // `it.sep` is set if the pair already has a key or : separator
        let at_map_indent = !self.on_key_line && self.indent == map_indent;
        let at_next_item = at_map_indent && (it.sep.is_some() || it.explicit_key) && self.ty != T::SeqItemInd;
        // For empty nodes, assign newline-separated not indented empty tokens to following node
        let mut start: Vec<SourceToken<'a>> = Vec::new();
        if at_next_item
            && it.value.is_none()
            && let Some(sep) = &mut it.sep
        {
            let mut nl = Vec::new();
            for (i, st) in sep.iter().enumerate() {
                match st.ty {
                    T::Newline => nl.push(i),
                    T::Space => {}
                    T::Comment if st.indent <= map_indent => {}
                    _ => nl.clear(),
                }
            }
            if nl.len() >= 2 {
                start = sep.split_off(nl[1]);
            }
        }
        let has_value = it.value.is_some();
        match self.ty {
            T::Anchor | T::Tag => {
                if at_next_item || has_value {
                    start.push(st);
                    map.items.push(Item::start(start));
                    self.on_key_line = true;
                } else {
                    it.sep.as_mut().unwrap_or(&mut it.start).push(st);
                }
                return false;
            }
            T::ExplicitKeyInd => {
                if it.sep.is_none() && !it.explicit_key {
                    it.start.push(st);
                    it.explicit_key = true;
                } else if at_next_item || has_value {
                    start.push(st);
                    map.items.push(Item { start, explicit_key: true, ..Item::default() });
                } else {
                    let map = self.new_block_map(Item { start: vec![st], explicit_key: true, ..Item::default() });
                    self.stack.push(map);
                }
                self.on_key_line = true;
                return false;
            }
            T::MapValueInd => {
                let empty_key = |start: Vec<SourceToken<'a>>, st: SourceToken<'a>| Item { start, sep: Some(vec![st]), ..Item::default() };
                let mut nested = None;
                match &mut it.sep {
                    None if !it.explicit_key || includes(&it.start, T::Newline) => {
                        it.key = None;
                        it.sep = Some(vec![st]);
                    }
                    None => nested = Some(empty_key(first_key_start_props(&mut it.start), st)),
                    Some(_) if has_value || (!it.explicit_key && at_next_item) => {
                        let start = if it.explicit_key { Vec::new() } else { start };
                        map.items.push(empty_key(start, st));
                    }
                    Some(sep) if includes(sep, T::MapValueInd) => {
                        nested = Some(empty_key(if it.explicit_key { start } else { Vec::new() }, st));
                    }
                    Some(sep) if it.explicit_key && it.key.as_ref().is_some_and(|k| is_flow_token(k)) && !includes(sep, T::Newline) => {
                        let start = first_key_start_props(&mut it.start);
                        let key = it.key.take();
                        let mut sep = it.sep.take().unwrap_or_default();
                        sep.push(st);
                        nested = Some(Item { start, key, sep: Some(sep), ..Item::default() });
                    }
                    Some(sep) => {
                        if it.explicit_key {
                            // Not actually at next item
                            sep.append(&mut start);
                        }
                        sep.push(st);
                    }
                }
                if let Some(item) = nested {
                    let map = self.new_block_map(item);
                    self.stack.push(map);
                }
                self.on_key_line = true;
                return false;
            }
            T::Alias | T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar => {
                let fs = self.flow_scalar();
                let Some(map) = self.stack.last_mut() else { return false };
                let Some(it) = map.items.last_mut() else { return false };
                if at_next_item || has_value {
                    map.items.push(Item { start, key: Some(Box::new(fs)), sep: Some(Vec::new()), ..Item::default() });
                    self.on_key_line = true;
                } else if it.sep.is_some() {
                    self.stack.push(fs);
                } else {
                    it.key = Some(Box::new(fs));
                    it.sep = Some(Vec::new());
                    self.on_key_line = true;
                }
                return false;
            }
            _ => {
                let same_line_as_key = !it.explicit_key && it.sep.as_ref().is_some_and(|sep| !includes(sep, T::Newline));
                if let Some(bv) = self.start_block_value() {
                    if bv.ty == T::BlockSeq {
                        if same_line_as_key {
                            let error = self.error("Unexpected block-seq-ind on same line with key".into());
                            self.pop_token(error);
                            return false;
                        }
                    } else if at_map_indent && let Some(map) = self.stack.last_mut() {
                        map.items.push(Item::start(start));
                    }
                    self.stack.push(bv);
                    return false;
                }
            }
        }
        self.pop();
        true
    }
    fn block_sequence(&mut self) -> bool {
        let st = self.source_token();
        let Some(seq) = self.stack.last_mut() else { return false };
        let seq_indent = seq.indent.unwrap_or(0);
        let Some(it) = seq.items.last_mut() else { return false };
        match self.ty {
            T::Newline | T::Space | T::Comment => {
                self.block_filler();
                return false;
            }
            T::Anchor | T::Tag if it.value.is_none() && self.indent > seq_indent => {
                it.start.push(st);
                return false;
            }
            T::SeqItemInd if self.indent == seq_indent => {
                if it.value.is_some() || includes(&it.start, T::SeqItemInd) {
                    seq.items.push(Item::start(vec![st]));
                } else {
                    it.start.push(st);
                }
                return false;
            }
            _ => {}
        }
        if self.indent > seq_indent
            && let Some(bv) = self.start_block_value()
        {
            self.stack.push(bv);
            return false;
        }
        self.pop();
        true
    }
    fn flow_collection(&mut self) -> bool {
        if self.ty == T::FlowErrorEnd {
            loop {
                self.pop();
                if self.stack.last().is_none_or(|t| t.ty != T::FlowCollection) {
                    return false;
                }
            }
        }
        let st = self.source_token();
        let Some(fc) = self.stack.last_mut() else { return false };
        if fc.end.as_ref().is_none_or(Vec::is_empty) {
            // `Some` while the last item can still take a value
            let open = fc.items.last_mut().filter(|it| it.value.is_none());
            match self.ty {
                T::Comma | T::ExplicitKeyInd => {
                    match fc.items.last_mut() {
                        Some(it) if it.sep.is_none() => it.start.push(st),
                        _ => fc.items.push(Item::start(vec![st])),
                    }
                    return false;
                }
                T::MapValueInd => {
                    match open {
                        None => fc.items.push(Item { sep: Some(vec![st]), ..Item::default() }),
                        Some(it) => match &mut it.sep {
                            Some(sep) => sep.push(st),
                            None => {
                                it.key = None;
                                it.sep = Some(vec![st]);
                            }
                        },
                    }
                    return false;
                }
                T::Space | T::Comment | T::Newline | T::Anchor | T::Tag => {
                    match open {
                        None => fc.items.push(Item::start(vec![st])),
                        Some(it) => it.sep.as_mut().unwrap_or(&mut it.start).push(st),
                    }
                    return false;
                }
                T::Alias | T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar => {
                    let fs = self.flow_scalar();
                    let Some(fc) = self.stack.last_mut() else { return false };
                    match fc.items.last_mut().filter(|it| it.value.is_none()) {
                        None => fc.items.push(Item { key: Some(Box::new(fs)), sep: Some(Vec::new()), ..Item::default() }),
                        Some(it) if it.sep.is_some() => self.stack.push(fs),
                        Some(it) => {
                            it.key = Some(Box::new(fs));
                            it.sep = Some(Vec::new());
                        }
                    }
                    return false;
                }
                T::FlowMapEnd | T::FlowSeqEnd => {
                    fc.end.get_or_insert_default().push(st);
                    return false;
                }
                _ => {}
            }
            if let Some(bv) = self.start_block_value() {
                self.stack.push(bv);
                return false;
            }
            self.pop();
            return true;
        }
        let fc_indent = fc.indent;
        let n = self.stack.len();
        let parent = if n >= 2 { self.stack.get(n - 2) } else { None };
        let Some(parent) = parent else { return self.line_end() };
        if parent.ty == T::BlockMap
            && ((self.ty == T::MapValueInd && parent.indent == fc_indent)
                || (self.ty == T::Newline && parent.items.last().is_some_and(|it| it.sep.is_none())))
        {
            self.pop();
            return true;
        }
        if self.ty == T::MapValueInd && parent.ty != T::FlowCollection {
            let Some(mut fc) = self.stack.pop() else { return false };
            let start = take_first_key_props(self.stack.last_mut());
            fix_flow_seq_items(&mut fc);
            let mut sep = fc.end.as_mut().map(|end| end.split_off(1)).unwrap_or_default();
            sep.push(st);
            self.push_map_with_key(start, fc, sep);
            return false;
        }
        self.line_end()
    }
    fn flow_scalar(&mut self) -> Token<'a> {
        self.count_lines_in_source();
        Token::new(self.ty, self.offset, Some(self.indent), self.source)
    }
    /// The node the lexeme starts, a child of the top of the stack.
    fn start_block_value(&mut self) -> Option<Token<'a>> {
        let mut token = |ty| Token::new(ty, self.offset, Some(self.indent), &[]);
        let st = SourceToken { ty: self.ty, offset: self.offset, indent: self.indent, source: self.source, message: None };
        match self.ty {
            T::Alias | T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar => Some(self.flow_scalar()),
            T::BlockScalarHeader => {
                let mut t = token(T::BlockScalar);
                t.props.push(st);
                Some(t)
            }
            T::FlowMapStart | T::FlowSeqStart => {
                let mut t = token(T::FlowCollection);
                t.open = Some(st);
                t.end = Some(Vec::new());
                Some(t)
            }
            T::SeqItemInd => {
                let mut t = token(T::BlockSeq);
                t.items.push(Item::start(vec![st]));
                Some(t)
            }
            T::ExplicitKeyInd => {
                let mut t = token(T::BlockMap);
                self.on_key_line = true;
                let mut start = take_first_key_props(self.stack.last_mut());
                start.push(st);
                t.items.push(Item { start, explicit_key: true, ..Item::default() });
                Some(t)
            }
            T::MapValueInd => {
                let mut t = token(T::BlockMap);
                self.on_key_line = true;
                let start = take_first_key_props(self.stack.last_mut());
                t.items.push(Item { start, sep: Some(vec![st]), ..Item::default() });
                Some(t)
            }
            _ => None,
        }
    }
    fn document_end(&mut self) {
        if self.ty == T::DocMode {
            return;
        }
        let st = self.source_token();
        if let Some(doc_end) = self.stack.last_mut() {
            doc_end.end.get_or_insert_default().push(st);
        }
        if self.ty == T::Newline {
            self.pop();
        }
    }
    fn line_end(&mut self) -> bool {
        if matches!(self.ty, T::Comma | T::DocStart | T::DocEnd | T::FlowSeqEnd | T::FlowMapEnd | T::MapValueInd) {
            self.pop();
            return true;
        }
        if self.ty == T::Newline {
            self.on_key_line = false;
        }
        // all but spaces and comments are errors here
        let st = self.source_token();
        if let Some(token) = self.stack.last_mut() {
            token.end.get_or_insert_default().push(st);
        }
        if self.ty == T::Newline {
            self.pop();
        }
        false
    }
}
