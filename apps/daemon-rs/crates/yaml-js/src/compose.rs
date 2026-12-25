//! The concrete syntax tree → documents.
use crate::directives::Directives;
use crate::document::Document;
use crate::errors::YAMLError;
use crate::js::{self, CR, NL, PushStr, SP, TAB, U, UNDEF, at, s, slice, substr};
use crate::node::{Alias, Collection, CollectionKind, Node, Pair, Scalar, ScalarType, append_line};
use crate::options::Options;
use crate::parser::{Item, SourceToken, T, Token};
use crate::tags::{Coll, Kind, STR_TAG, Schema, Tag, TagDefault, string_tag};
use crate::value::Value;
use rt_core::Result;
use std::sync::Arc;

/// Nesting at which composing gives up, about where the original runs out of stack.
const MAX_DEPTH: usize = 1500;

#[derive(Default)]
struct Sink {
    errors: Vec<YAMLError>,
    warnings: Vec<YAMLError>,
}
impl Sink {
    fn push(&mut self, pos: [i64; 2], code: &'static str, message: impl Into<String>, warning: bool) {
        let name = if warning { "YAMLWarning" } else { "YAMLParseError" };
        let error = YAMLError { name, code, message: message.into(), pos, line_pos: None };
        if warning { self.warnings.push(error) } else { self.errors.push(error) }
    }
    fn at(&mut self, offset: i64, code: &'static str, message: impl Into<String>) {
        self.push([offset, offset + 1], code, message, false);
    }
    fn token(&mut self, t: &SourceToken<'_>, code: &'static str, message: impl Into<String>) {
        self.push(token_pos(t), code, message, false);
    }
    fn node(&mut self, t: &Token<'_>, code: &'static str, message: impl Into<String>) {
        self.push([t.offset, t.error_end()], code, message, false);
    }
    fn range(&mut self, r: [i64; 3], code: &'static str, message: impl Into<String>) {
        self.push([r[0], r[1]], code, message, false);
    }
}
fn token_pos(t: &SourceToken<'_>) -> [i64; 2] {
    [t.offset, t.offset + t.source.len() as i64]
}

struct Ctx<'c> {
    at_key: bool,
    at_root: bool,
    depth: usize,
    directives: &'c Directives,
    options: &'c Options,
    schema: &'c mut Schema,
    sink: &'c mut Sink,
    /// The message of a `TypeError` in a collection, which `compose_node` reports as the original's `catch` does.
    thrown: Option<&'static str>,
}

// --- node ends, props ---

struct End {
    comment: String,
    offset: i64,
}
fn resolve_end(end: &[SourceToken<'_>], mut offset: i64, req_space: bool, sink: &mut Sink) -> End {
    let mut comment = String::new();
    let mut has_space = false;
    let mut sep = String::new();
    for token in end {
        match token.ty {
            T::Space => has_space = true,
            T::Comment => {
                if req_space && !has_space {
                    sink.token(token, "MISSING_CHAR", COMMENT_SPACE);
                }
                if !comment.is_empty() {
                    comment.push_str(&sep);
                }
                comment.push_str(&comment_text(token));
                sep.clear();
            }
            T::Newline => {
                if !comment.is_empty() {
                    sep.push_str(&s(token.source));
                }
                has_space = true;
            }
            ty => sink.token(token, "UNEXPECTED_TOKEN", format!("Unexpected {} at node end", ty.name())),
        }
        offset += token.source.len() as i64;
    }
    End { comment, offset }
}
const COMMENT_SPACE: &str = "Comments must be separated from other tokens by white space characters";
const PROP_SPACE: &str = "Tags and anchors must be separated from the next token by white space";
fn comment_text(t: &SourceToken<'_>) -> String {
    if t.source.len() > 1 { s(&t.source[1..]) } else { " ".into() }
}

/// What the props need to know of the token that follows them.
#[derive(Clone, Copy)]
struct Next {
    ty: T,
    offset: i64,
    empty: bool,
}
impl Next {
    fn token(t: &Token<'_>) -> Self {
        Next { ty: t.ty, offset: t.offset, empty: t.source.is_empty() }
    }
    fn first(list: Option<&Vec<SourceToken<'_>>>) -> Option<Self> {
        list?.first().map(|t| Next { ty: t.ty, offset: t.offset, empty: t.source.is_empty() })
    }
}
struct Props<'t, 'a> {
    comma: Option<&'t SourceToken<'a>>,
    found: Option<&'t SourceToken<'a>>,
    space_before: bool,
    comment: String,
    has_newline: bool,
    anchor: Option<&'t SourceToken<'a>>,
    tag: Option<&'t SourceToken<'a>>,
    newline_after_prop: Option<&'t SourceToken<'a>>,
    end: i64,
    start: i64,
}
struct PropArgs {
    flow: Option<&'static str>,
    indicator: T,
    next: Option<Next>,
    offset: i64,
    parent_indent: i64,
    start_on_newline: bool,
}
fn resolve_props<'t, 'a>(tokens: &'t [SourceToken<'a>], args: PropArgs, sink: &mut Sink) -> Props<'t, 'a> {
    let PropArgs { flow, indicator, next, offset, parent_indent, start_on_newline } = args;
    let mut space_before = false;
    let mut at_newline = start_on_newline;
    let mut has_space = start_on_newline;
    let mut comment = String::new();
    let mut comment_sep = String::new();
    let mut has_newline = false;
    let mut req_space = false;
    let (mut tab, mut anchor, mut tag, mut newline_after_prop, mut comma, mut found) =
        (None::<&SourceToken<'a>>, None::<&'t SourceToken<'a>>, None::<&'t SourceToken<'a>>, None, None, None);
    let mut start = None;
    for token in tokens {
        if req_space {
            if !matches!(token.ty, T::Space | T::Newline | T::Comma) {
                sink.at(token.offset, "MISSING_CHAR", PROP_SPACE);
            }
            req_space = false;
        }
        if let Some(t) = tab {
            if at_newline && !matches!(token.ty, T::Comment | T::Newline) {
                sink.token(t, "TAB_AS_INDENT", "Tabs are not allowed as indentation");
            }
            tab = None;
        }
        match token.ty {
            T::Space => {
                // At the doc level, tabs at line start may be parsed as leading white space rather than indentation.
                // In a flow collection, only the parser handles indent.
                if flow.is_none()
                    && (indicator != T::DocStart || next.is_none_or(|n| n.ty != T::FlowCollection))
                    && token.source.contains(&TAB)
                {
                    tab = Some(token);
                }
                has_space = true;
            }
            T::Comment => {
                if !has_space {
                    sink.token(token, "MISSING_CHAR", COMMENT_SPACE);
                }
                if !comment.is_empty() {
                    comment.push_str(&comment_sep);
                }
                comment.push_str(&comment_text(token));
                comment_sep.clear();
                at_newline = false;
            }
            T::Newline => {
                if at_newline {
                    if !comment.is_empty() {
                        comment.push_str(&s(token.source));
                    } else if found.is_none() || indicator != T::SeqItemInd {
                        space_before = true;
                    }
                } else {
                    comment_sep.push_str(&s(token.source));
                }
                at_newline = true;
                has_newline = true;
                if anchor.is_some() || tag.is_some() {
                    newline_after_prop = Some(token);
                }
                has_space = true;
            }
            T::Anchor => {
                if anchor.is_some() {
                    sink.token(token, "MULTIPLE_ANCHORS", "A node can have at most one anchor");
                }
                if token.source.last() == Some(&u16::from(b':')) {
                    let o = token.offset + token.source.len() as i64 - 1;
                    sink.push([o, o + 1], "BAD_ALIAS", "Anchor ending in : is ambiguous", true);
                }
                anchor = Some(token);
                start = start.or(Some(token.offset));
                at_newline = false;
                has_space = false;
                req_space = true;
            }
            T::Tag => {
                if tag.is_some() {
                    sink.token(token, "MULTIPLE_TAGS", "A node can have at most one tag");
                }
                tag = Some(token);
                start = start.or(Some(token.offset));
                at_newline = false;
                has_space = false;
                req_space = true;
            }
            ty if ty == indicator => {
                if anchor.is_some() || tag.is_some() {
                    sink.token(token, "BAD_PROP_ORDER", format!("Anchors and tags must be after the {} indicator", s(token.source)));
                }
                if found.is_some() {
                    sink.token(token, "UNEXPECTED_TOKEN", format!("Unexpected {} in {}", s(token.source), flow.unwrap_or("collection")));
                }
                found = Some(token);
                at_newline = matches!(indicator, T::SeqItemInd | T::ExplicitKeyInd);
                has_space = false;
            }
            T::Comma if flow.is_some() => {
                if comma.is_some() {
                    sink.token(token, "UNEXPECTED_TOKEN", format!("Unexpected , in {}", flow.unwrap_or_default()));
                }
                comma = Some(token);
                at_newline = false;
                has_space = false;
            }
            ty => {
                sink.token(token, "UNEXPECTED_TOKEN", format!("Unexpected {} token", ty.name()));
                at_newline = false;
                has_space = false;
            }
        }
    }
    let end = tokens.last().map_or(offset, |t| t.offset + t.source.len() as i64);
    if req_space
        && let Some(next) = next
        && !matches!(next.ty, T::Space | T::Newline | T::Comma)
        && (next.ty != T::Scalar || !next.empty)
    {
        sink.at(next.offset, "MISSING_CHAR", PROP_SPACE);
    }
    if let Some(t) = tab
        && ((at_newline && t.indent <= parent_indent) || next.is_some_and(|n| matches!(n.ty, T::BlockMap | T::BlockSeq)))
    {
        sink.token(t, "TAB_AS_INDENT", "Tabs are not allowed as indentation");
    }
    Props { comma, found, space_before, comment, has_newline, anchor, tag, newline_after_prop, end, start: start.unwrap_or(end) }
}

// --- scalars ---

struct Resolved {
    value: String,
    ty: Option<ScalarType>,
    comment: String,
    range: [i64; 3],
}

fn resolve_flow_scalar(token: &Token<'_>, strict: bool, sink: &mut Sink) -> Resolved {
    let source = token.source;
    let len = source.len() as i64;
    let mut on_error = |rel: i64, code, msg: String| sink.at(token.offset + rel, code, msg);
    let (ty, value) = match token.ty {
        T::SingleQuotedScalar => (ScalarType::QuoteSingle, single_quoted_value(source, &mut on_error)),
        T::DoubleQuotedScalar => (ScalarType::QuoteDouble, double_quoted_value(source, &mut on_error)),
        _ => (ScalarType::Plain, plain_value(source, &mut on_error)),
    };
    let value_end = token.offset + len;
    let re = resolve_end(token.end.as_deref().unwrap_or(&[]), value_end, strict, sink);
    Resolved { value: s(&value), ty: Some(ty), comment: re.comment, range: [token.offset, value_end, re.offset] }
}
type OnError<'e> = &'e mut dyn FnMut(i64, &'static str, String);

fn plain_value(source: &[u16], on_error: OnError<'_>) -> U {
    let bad = match at(source, 0) {
        '\t' => "a tab character".to_owned(),
        ',' => "flow indicator character ,".to_owned(),
        '%' => "directive indicator character %".to_owned(),
        c @ ('|' | '>') => format!("block scalar indicator {c}"),
        c @ ('@' | '`') => format!("reserved character {c}"),
        _ => String::new(),
    };
    if !bad.is_empty() {
        on_error(0, "BAD_SCALAR_START", format!("Plain value cannot start with {bad}"));
    }
    unfold_lines(source)
}
fn single_quoted_value(source: &[u16], on_error: OnError<'_>) -> U {
    let quote = u16::from(b'\'');
    if source.last() != Some(&quote) || source.len() == 1 {
        on_error(source.len() as i64, "MISSING_CHAR", "Missing closing 'quote".into());
    }
    let unfolded = unfold_lines(slice(source, 1, -1));
    let mut out = U::with_capacity(unfolded.len());
    let mut i = 0;
    while i < unfolded.len() {
        out.push(unfolded[i]);
        i += if unfolded[i] == quote && unfolded.get(i + 1) == Some(&quote) { 2 } else { 1 };
    }
    out
}
fn is_blank(c: &u16) -> bool {
    *c == SP || *c == TAB
}
fn trim_start(mut s: &[u16]) -> &[u16] {
    while let [c, rest @ ..] = s
        && is_blank(c)
    {
        s = rest;
    }
    s
}
fn trim_end(mut s: &[u16]) -> &[u16] {
    while let [rest @ .., c] = s
        && is_blank(c)
    {
        s = rest;
    }
    s
}
fn unfold_lines(source: &[u16]) -> U {
    let mut lines: Vec<&[u16]> = source.split(|&c| c == NL).collect();
    let Some(last) = lines.pop().filter(|_| !lines.is_empty()) else { return source.to_vec() };
    let mut res = U::with_capacity(source.len());
    let mut sep = SP;
    for (i, line) in lines.iter().enumerate() {
        let line = line.strip_suffix(&[CR]).unwrap_or(line);
        if i == 0 {
            res.add_u(trim_end(line));
            continue;
        }
        let line = trim_start(trim_end(line));
        if line.is_empty() {
            if sep == NL {
                res.push(sep);
            } else {
                sep = NL;
            }
        } else {
            res.push(sep);
            res.add_u(line);
            sep = SP;
        }
    }
    res.push(sep);
    res.add_u(trim_start(last));
    res
}
fn double_quoted_value(source: &[u16], on_error: OnError<'_>) -> U {
    let ch = |i: i64| at(source, i);
    let len = source.len() as i64;
    let mut res = U::with_capacity(source.len());
    let mut i = 1;
    while i < len - 1 {
        match ch(i) {
            '\r' if ch(i + 1) == '\n' => {}
            '\n' => i = fold_newline(source, i, &mut res),
            '\\' => {
                i += 1;
                let next = ch(i);
                if let Some(c) = escape_code(next) {
                    res.push(c);
                } else if next == '\n' || (next == '\r' && ch(i + 1) == '\n') {
                    // skip escaped newlines, but still trim the following line
                    if next == '\r' {
                        i += 1;
                    }
                    while matches!(ch(i + 1), ' ' | '\t') {
                        i += 1;
                    }
                } else if let Some(n) = match next {
                    'x' => Some(2),
                    'u' => Some(4),
                    'U' => Some(8),
                    _ => None,
                } {
                    parse_char_code(source, i + 1, n, &mut res, on_error);
                    i += n;
                } else {
                    let raw = substr(source, i - 1, 2);
                    on_error(i - 1, "BAD_DQ_ESCAPE", format!("Invalid escape sequence {}", s(raw)));
                    res.add_u(raw);
                }
            }
            ' ' | '\t' => {
                // trim trailing whitespace
                let start = i;
                while matches!(ch(i + 1), ' ' | '\t') {
                    i += 1;
                }
                if !(ch(i + 1) == '\n' || (ch(i + 1) == '\r' && ch(i + 2) == '\n')) {
                    res.add_u(slice(source, start, i + 1));
                }
            }
            _ => res.push(source[i as usize]),
        }
        i += 1;
    }
    if source.last() != Some(&u16::from(b'"')) || source.len() == 1 {
        on_error(len, "MISSING_CHAR", "Missing closing \"quote".into());
    }
    res
}
/// Folds a single newline into a space, several into one less. Returns the offset of the last character folded.
fn fold_newline(source: &[u16], mut offset: i64, res: &mut U) -> i64 {
    let mut newlines = 0;
    loop {
        match at(source, offset + 1) {
            '\r' if at(source, offset + 2) != '\n' => break,
            '\n' => newlines += 1,
            ' ' | '\t' | '\r' => {}
            _ => break,
        }
        offset += 1;
    }
    if newlines == 0 { res.push(SP) } else { res.resize(res.len() + newlines, NL) }
    offset
}
fn escape_code(c: char) -> Option<u16> {
    Some(match c {
        '0' => 0,
        'a' => 7,
        'b' => 8,
        'e' => 0x1b,
        'f' => 0x0c,
        'n' => 0x0a,
        'r' => 0x0d,
        't' | '\t' => 9,
        'v' => 0x0b,
        'N' => 0x85,
        '_' => 0xa0,
        'L' => 0x2028,
        'P' => 0x2029,
        ' ' | '"' | '/' | '\\' => c as u16,
        _ => return None,
    })
}
fn parse_char_code(source: &[u16], offset: i64, length: i64, res: &mut U, on_error: OnError<'_>) {
    let cc = s(substr(source, offset, length));
    let code = if cc.len() as i64 == length && cc.bytes().all(|b| b.is_ascii_hexdigit()) { u32::from_str_radix(&cc, 16).ok() } else { None };
    match code {
        Some(code @ 0..=0xffff) => res.push(code as u16),
        Some(code) if char::from_u32(code).is_some() => {
            let mut buf = [0; 2];
            res.add_u(char::from_u32(code).unwrap_or_default().encode_utf16(&mut buf));
        }
        _ => {
            let raw = substr(source, offset - 2, length + 2);
            on_error(offset - 2, "BAD_DQ_ESCAPE", format!("Invalid escape sequence {}", s(raw)));
            res.add_u(raw);
        }
    }
}

fn resolve_block_scalar(ctx: &mut Ctx<'_>, scalar: &Token<'_>) -> Resolved {
    let start = scalar.offset;
    let header = parse_block_scalar_header(scalar, ctx.options.strict, ctx.sink);
    let ty = if header.folded { ScalarType::BlockFolded } else { ScalarType::BlockLiteral };
    // Lines as (indent, content)
    let lines: Vec<(i64, &[u16])> = if scalar.source.is_empty() {
        Vec::new()
    } else {
        let split = |line| {
            let content = trim_spaces(line);
            ((line.len() - content.len()) as i64, content)
        };
        scalar.source.split(|&c| c == NL).map(split).collect()
    };
    let is_empty = |content: &[u16]| content.is_empty() || content == [CR];
    // determine the end of content & start of chomping
    let mut chomp_start = lines.iter().rposition(|l| !is_empty(l.1)).map_or(0, |i| i + 1);
    let end = start + header.length + scalar.source.len() as i64;
    let done = |value: U| Resolved { value: s(&value), ty: Some(ty), comment: header.comment.clone(), range: [start, end, end] };
    // shortcut for empty contents
    if chomp_start == 0 {
        let n = if header.chomp == '+' && !lines.is_empty() { (lines.len() - 1).max(1) } else { 0 };
        return done(vec![NL; n]);
    }
    // find the indentation level to trim from start
    let mut trim_indent = scalar.indent.unwrap_or(0) + header.indent;
    let mut offset = scalar.offset + header.length;
    let mut content_start = 0;
    for (i, &(indent, content)) in lines[..chomp_start].iter().enumerate() {
        if is_empty(content) {
            if header.indent == 0 && indent > trim_indent {
                trim_indent = indent;
            }
        } else {
            if indent < trim_indent {
                ctx.sink.at(
                    offset + indent,
                    "MISSING_CHAR",
                    "Block scalars with more-indented leading empty lines must use an explicit indentation indicator",
                );
            }
            if header.indent == 0 {
                trim_indent = indent;
            }
            content_start = i;
            if trim_indent == 0 && !ctx.at_root {
                ctx.sink.at(offset, "BAD_INDENT", "Block scalar values in collections must be indented");
            }
            break;
        }
        offset += indent + content.len() as i64 + 1;
    }
    // include trailing more-indented empty lines in content
    if let Some(i) = lines.iter().rposition(|l| l.0 > trim_indent).filter(|&i| i >= chomp_start) {
        chomp_start = i + 1;
    }
    let extra = |indent: i64| (indent - trim_indent).max(0) as usize;
    let mut value = U::with_capacity(scalar.source.len());
    // leading whitespace is kept intact
    for &(indent, _) in &lines[..content_start] {
        value.spaces(extra(indent));
        value.push(NL);
    }
    let mut sep = "";
    let mut prev_more_indented = false;
    for &(mut indent, mut content) in &lines[content_start..chomp_start] {
        offset += indent + content.len() as i64 + 1;
        let crlf = content.last() == Some(&CR);
        if crlf {
            content = &content[..content.len() - 1];
        }
        if !content.is_empty() && indent < trim_indent {
            let src = if header.indent != 0 { "explicit indentation indicator" } else { "first line" };
            let at = offset - content.len() as i64 - if crlf { 2 } else { 1 };
            ctx.sink.at(at, "BAD_INDENT", format!("Block scalar lines must not be less indented than their {src}"));
            indent = 0;
        }
        if !header.folded {
            value.add(sep);
            value.spaces(extra(indent));
            value.add_u(content);
            sep = "\n";
        } else if indent > trim_indent || content.first() == Some(&TAB) {
            // more-indented content within a folded block
            if sep == " " {
                sep = "\n";
            } else if !prev_more_indented && sep == "\n" {
                sep = "\n\n";
            }
            value.add(sep);
            value.spaces(extra(indent));
            value.add_u(content);
            sep = "\n";
            prev_more_indented = true;
        } else if content.is_empty() {
            // empty line
            if sep == "\n" {
                value.push(NL);
            } else {
                sep = "\n";
            }
        } else {
            value.add(sep);
            value.add_u(content);
            sep = " ";
            prev_more_indented = false;
        }
    }
    match header.chomp {
        '-' => {}
        '+' => {
            for &(indent, _) in &lines[chomp_start..] {
                value.push(NL);
                value.spaces(extra(indent));
            }
            if value.last() != Some(&NL) {
                value.push(NL);
            }
        }
        _ => value.push(NL),
    }
    done(value)
}
fn trim_spaces(mut s: &[u16]) -> &[u16] {
    while let [SP, rest @ ..] = s {
        s = rest;
    }
    s
}
struct Header {
    folded: bool,
    indent: i64,
    /// `-`, `+`, or NUL for none.
    chomp: char,
    comment: String,
    length: i64,
}
fn parse_block_scalar_header(scalar: &Token<'_>, strict: bool, sink: &mut Sink) -> Header {
    let source = scalar.props.first().map_or(&[][..], |t| t.source);
    let mut indent = 0;
    let mut chomp = '\0';
    let mut error = -1;
    for i in 1..source.len() as i64 {
        match at(source, i) {
            ch @ ('-' | '+') if chomp == '\0' => chomp = ch,
            ch @ '1'..='9' if indent == 0 => indent = ch as i64 - '0' as i64,
            _ if error == -1 => error = scalar.offset + i,
            _ => {}
        }
    }
    if error != -1 {
        sink.at(error, "UNEXPECTED_TOKEN", format!("Block scalar header includes extra characters: {}", s(source)));
    }
    let mut has_space = false;
    let mut comment = String::new();
    let mut length = source.len() as i64;
    for token in scalar.props.iter().skip(1) {
        match token.ty {
            T::Space => has_space = true,
            T::Newline => {}
            T::Comment => {
                if strict && !has_space {
                    sink.token(token, "MISSING_CHAR", COMMENT_SPACE);
                }
                comment = s(&token.source[1..]);
            }
            T::Error => sink.token(token, "UNEXPECTED_TOKEN", token.message.clone().unwrap_or_default()),
            ty => sink.token(token, "UNEXPECTED_TOKEN", format!("Unexpected token in block scalar header: {}", ty.name())),
        }
        length += token.source.len() as i64;
    }
    Header { folded: at(source, 0) == '>', indent, chomp, comment, length }
}

fn tag_name(ctx: &mut Ctx<'_>, tag: Option<&SourceToken<'_>>) -> Option<String> {
    let tag = tag?;
    let sink = &mut *ctx.sink;
    ctx.directives.tag_name(&s(tag.source), &mut |msg| sink.token(tag, "TAG_RESOLVE_FAILED", msg))
}

fn compose_scalar(ctx: &mut Ctx<'_>, token: &Token<'_>, tag_token: Option<&SourceToken<'_>>) -> Scalar {
    let Resolved { value, ty, comment, range } =
        if token.ty == T::BlockScalar { resolve_block_scalar(ctx, token) } else { resolve_flow_scalar(token, ctx.options.strict, ctx.sink) };
    let tag_name = tag_name(ctx, tag_token);
    let tag = if ctx.options.string_keys && ctx.at_key {
        string_tag().clone()
    } else if let (Some(name), Some(tag_token)) = (tag_name.as_deref().filter(|n| !n.is_empty()), tag_token) {
        find_scalar_tag_by_name(ctx, &value, name, tag_token)
    } else if token.ty == T::Scalar {
        find_scalar_tag_by_test(ctx, &value, token)
    } else {
        string_tag().clone()
    };
    let pos = tag_token.map_or([token.offset, token.error_end()], token_pos);
    let sink = &mut *ctx.sink;
    let res = tag.resolve_scalar(&value, &mut |msg| sink.push(pos, "TAG_RESOLVE_FAILED", msg, false));
    let mut scalar = match res {
        Ok(scalar) => scalar,
        Err(error) => {
            ctx.sink.push(pos, "TAG_RESOLVE_FAILED", error.message(), false);
            Scalar::new(value.as_str())
        }
    };
    scalar.base.range = Some(range);
    scalar.source = Some(value);
    scalar.r#type = ty;
    scalar.base.tag = tag_name.filter(|n| !n.is_empty());
    scalar.format = tag.format;
    if !comment.is_empty() {
        scalar.base.comment = Some(comment);
    }
    scalar
}
fn find_scalar_tag_by_name(ctx: &mut Ctx<'_>, value: &str, name: &str, token: &SourceToken<'_>) -> Arc<Tag> {
    if name == "!" {
        return string_tag().clone(); // non-specific tag
    }
    let mut with_test = Vec::new();
    for tag in &ctx.schema.tags {
        if tag.collection().is_none() && tag.tag == name {
            if tag.is_default() && tag.has_test() {
                with_test.push(tag);
            } else {
                return tag.clone();
            }
        }
    }
    if let Some(tag) = with_test.into_iter().find(|t| t.tests(value)) {
        return tag.clone();
    }
    if let Some(kt) = ctx.schema.known_tag(name).filter(|t| t.collection().is_none()) {
        // Ensure that the known tag is available for stringifying, but does not get used by default.
        ctx.schema.tags.push(Arc::new(Tag { default: TagDefault::False, untested: true, ..Tag::clone(&kt) }));
        return kt;
    }
    ctx.sink.push(token_pos(token), "TAG_RESOLVE_FAILED", format!("Unresolved tag: {name}"), name != STR_TAG);
    string_tag().clone()
}
fn find_scalar_tag_by_test(ctx: &mut Ctx<'_>, value: &str, token: &Token<'_>) -> Arc<Tag> {
    let at_key = ctx.at_key;
    let applies = |t: &&Arc<Tag>| (t.default == TagDefault::True || (at_key && t.default == TagDefault::Key)) && t.tests(value);
    let tag = ctx.schema.tags.iter().find(applies).unwrap_or(string_tag()).clone();
    if let Some(compat) = &ctx.schema.compat {
        let compat = compat.iter().find(|t| t.is_default() && t.tests(value)).unwrap_or(string_tag());
        if tag.tag != compat.tag {
            let (ts, cs) = (ctx.directives.tag_string(&tag.tag), ctx.directives.tag_string(&compat.tag));
            ctx.sink.push([token.offset, token.error_end()], "TAG_RESOLVE_FAILED", format!("Value may be parsed as either {ts} or {cs}"), true);
        }
    }
    tag
}

// --- nodes ---

fn compose_node(ctx: &mut Ctx<'_>, token: &Token<'_>, props: &Props<'_, '_>) -> Node {
    let at_key = ctx.at_key;
    let anchor = |node: &mut Node| {
        if let (Some(a), Some(base)) = (props.anchor, node.base_mut()) {
            base.anchor = Some(s(&a.source[1..]));
        }
    };
    let mut node = match token.ty {
        T::Alias => {
            let alias = compose_alias(ctx, token);
            if props.anchor.is_some() || props.tag.is_some() {
                ctx.sink.node(token, "ALIAS_PROPS", "An alias node must not specify any properties");
            }
            Some(Node::Alias(alias))
        }
        T::Scalar | T::SingleQuotedScalar | T::DoubleQuotedScalar | T::BlockScalar => {
            let mut node = Node::Scalar(compose_scalar(ctx, token, props.tag));
            anchor(&mut node);
            Some(node)
        }
        T::BlockMap | T::BlockSeq | T::FlowCollection if ctx.depth < MAX_DEPTH => {
            ctx.depth += 1;
            let mut node = js::grow(|| compose_collection(ctx, token, props));
            ctx.depth -= 1;
            if let Some(message) = ctx.thrown.take() {
                ctx.sink.node(token, "RESOURCE_EXHAUSTION", message);
                None
            } else {
                anchor(&mut node);
                Some(node)
            }
        }
        T::BlockMap | T::BlockSeq | T::FlowCollection => {
            ctx.sink.node(token, "RESOURCE_EXHAUSTION", "Maximum call stack size exceeded");
            None
        }
        ty => {
            let message = token.message.clone().unwrap_or_else(|| format!("Unsupported token (type: {})", ty.name()));
            ctx.sink.node(token, "UNEXPECTED_TOKEN", message);
            None
        }
    }
    .unwrap_or_else(|| compose_empty_node(ctx, token.offset, None, props));
    if let Some(a) = props.anchor
        && node.base().is_some_and(|b| b.anchor.as_deref() == Some(""))
    {
        ctx.sink.token(a, "BAD_ALIAS", "Anchor cannot be an empty string");
    }
    if at_key && ctx.options.string_keys {
        let is_string = node
            .as_scalar()
            .is_some_and(|sc| matches!(sc.value, Value::String(_)) && !sc.merge_key && sc.base.tag.as_deref().is_none_or(|t| t == STR_TAG));
        if !is_string {
            let pos = props.tag.map_or([token.offset, token.error_end()], token_pos);
            ctx.sink.push(pos, "NON_STRING_KEY", "With stringKeys, all keys must be strings", false);
        }
    }
    if let Some(base) = node.base_mut() {
        if props.space_before {
            base.space_before = true;
        }
        if !props.comment.is_empty() {
            let comment = Some(props.comment.clone());
            if token.ty == T::Scalar && token.source.is_empty() {
                base.comment = comment;
            } else {
                base.comment_before = comment;
            }
        }
    }
    node
}
fn compose_empty_node(ctx: &mut Ctx<'_>, offset: i64, before: Option<&[SourceToken<'_>]>, props: &Props<'_, '_>) -> Node {
    let token = Token::new(T::Scalar, empty_scalar_position(offset, before), Some(-1), &[]);
    let mut scalar = compose_scalar(ctx, &token, props.tag);
    if let Some(a) = props.anchor {
        scalar.base.anchor = Some(s(&a.source[1..]));
        if a.source.len() == 1 {
            ctx.sink.token(a, "BAD_ALIAS", "Anchor cannot be an empty string");
        }
    }
    if props.space_before {
        scalar.base.space_before = true;
    }
    if !props.comment.is_empty() {
        scalar.base.comment = Some(props.comment.clone());
        if let Some(range) = &mut scalar.base.range {
            range[2] = props.end;
        }
    }
    Node::Scalar(scalar)
}
fn empty_scalar_position(mut offset: i64, before: Option<&[SourceToken<'_>]>) -> i64 {
    let Some(before) = before else { return offset };
    let Some(i) = before.iter().rposition(|t| !matches!(t.ty, T::Space | T::Comment | T::Newline)) else {
        return offset - before.iter().map(|t| t.source.len() as i64).sum::<i64>();
    };
    offset -= before[i + 1..].iter().map(|t| t.source.len() as i64).sum::<i64>();
    // Technically, an empty scalar is immediately after the last non-empty node,
    // but it's more useful to place it after any whitespace.
    offset + before[i + 1..].iter().take_while(|t| t.ty == T::Space).map(|t| t.source.len() as i64).sum::<i64>()
}
fn compose_alias(ctx: &mut Ctx<'_>, token: &Token<'_>) -> Alias {
    let mut alias = Alias { source: s(&token.source[1..]), ..Alias::default() };
    if alias.source.is_empty() {
        ctx.sink.at(token.offset, "BAD_ALIAS", "Alias cannot be an empty string");
    }
    let value_end = token.offset + token.source.len() as i64;
    if alias.source.ends_with(':') {
        ctx.sink.push([value_end - 1, value_end], "BAD_ALIAS", "Alias ending in : is ambiguous", true);
    }
    let re = resolve_end(token.end.as_deref().unwrap_or(&[]), value_end, ctx.options.strict, ctx.sink);
    alias.base.range = Some([token.offset, value_end, re.offset]);
    if !re.comment.is_empty() {
        alias.base.comment = Some(re.comment);
    }
    alias
}

// --- collections ---

fn compose_collection(ctx: &mut Ctx<'_>, token: &Token<'_>, props: &Props<'_, '_>) -> Node {
    let tag_name = tag_name(ctx, props.tag).filter(|n| !n.is_empty());
    if token.ty == T::BlockSeq {
        let last_prop = match (props.anchor, props.tag) {
            (Some(a), Some(t)) => Some(if a.offset > t.offset { a } else { t }),
            (a, t) => a.or(t),
        };
        if let Some(p) = last_prop
            && props.newline_after_prop.is_none_or(|nl| nl.offset < p.offset)
        {
            ctx.sink.token(p, "MISSING_CHAR", "Missing newline after block sequence props");
        }
    }
    let exp = match token.ty {
        T::BlockMap => Coll::Map,
        T::BlockSeq => Coll::Seq,
        _ if is_flow_map(token) => Coll::Map,
        _ => Coll::Seq,
    };
    // shortcut: check if it's a generic YAMLMap or YAMLSeq before jumping into the custom tag logic.
    let generic = if exp == Coll::Map { crate::tags::MAP_TAG } else { crate::tags::SEQ_TAG };
    let (Some(tag_token), Some(name)) = (props.tag, tag_name.as_deref().filter(|n| *n != "!" && *n != generic)) else {
        return Node::Collection(resolve_collection(ctx, token, tag_name.as_deref(), None));
    };
    let tag = match ctx.schema.tags.iter().find(|t| t.tag == name && t.collection() == Some(exp)).cloned() {
        Some(tag) => tag,
        None => match ctx.schema.known_tag(name) {
            Some(kt) if kt.collection() == Some(exp) => {
                ctx.schema.tags.push(Arc::new(Tag { default: TagDefault::False, ..Tag::clone(&kt) }));
                kt
            }
            kt => {
                let (code, message) = match kt {
                    Some(kt) => (
                        "BAD_COLLECTION_TYPE",
                        format!("{} used for {} collection, but expects {}", kt.tag, exp.as_str(), kt.collection().map_or("scalar", Coll::as_str)),
                    ),
                    None => ("TAG_RESOLVE_FAILED", format!("Unresolved tag: {name}")),
                };
                ctx.sink.push(token_pos(tag_token), code, message, true);
                return Node::Collection(resolve_collection(ctx, token, Some(name), None));
            }
        },
    };
    let coll = resolve_collection(ctx, token, Some(name), Some(&tag));
    let sink = &mut *ctx.sink;
    let mut node = resolve_collection_tag(tag.kind, coll, &mut |msg: String| sink.token(tag_token, "TAG_RESOLVE_FAILED", msg));
    node.base.tag = Some(name.into());
    Node::Collection(node)
}
fn is_flow_map(token: &Token<'_>) -> bool {
    token.open.as_ref().is_some_and(|t| t.ty == T::FlowMapStart)
}
/// `tag.resolve(coll, onError)` of a collection tag.
fn resolve_collection_tag(kind: Kind, mut coll: Collection, on_error: &mut dyn FnMut(String)) -> Collection {
    match kind {
        Kind::Set => {
            if !coll.has_all_null_values(true) {
                on_error("Set items must all have null values".into());
            }
        }
        Kind::Pairs | Kind::OMap => {
            resolve_pairs(&mut coll, on_error);
            if kind == Kind::OMap {
                let mut seen: Vec<&Value> = Vec::new();
                for key in coll.items.iter().filter_map(|it| it.as_pair()?.key.as_scalar()) {
                    if !key.merge_key && seen.iter().any(|v| v.same_value_zero(&key.value)) {
                        on_error(format!("Ordered maps must not include duplicate keys: {}", js::to_js_string(&key.value)));
                    } else {
                        seen.push(&key.value);
                    }
                }
            }
        }
        _ => {}
    }
    coll
}
fn resolve_pairs(seq: &mut Collection, on_error: &mut dyn FnMut(String)) {
    for slot in &mut seq.items {
        let pair = match std::mem::take(slot) {
            Node::Pair(p) => *p,
            Node::Collection(map) if map.is_map() => {
                if map.items.len() > 1 {
                    on_error("Each pair must have its own sequence indicator".into());
                }
                let mut pair = match map.items.into_iter().next() {
                    Some(Node::Pair(p)) => *p,
                    _ => Pair::new(Scalar::new(Value::Null), Value::Null),
                };
                if let (Some(cb), Some(base)) = (map.base.comment_before, pair.key.base_mut()) {
                    prepend_line(&mut base.comment_before, cb);
                }
                if let Some(c) = map.base.comment {
                    let cn = if pair.value.is_nullish() { &mut pair.key } else { &mut pair.value };
                    if let Some(base) = cn.base_mut() {
                        prepend_line(&mut base.comment, c);
                    }
                }
                pair
            }
            other => Pair::new(other, Value::Null),
        };
        *slot = pair.into();
    }
}
/// `a = a ? b + "\n" + a : b`
fn prepend_line(a: &mut Option<String>, b: String) {
    *a = Some(match a.take() {
        Some(a) if !a.is_empty() => format!("{b}\n{a}"),
        _ => b,
    });
}
fn resolve_collection(ctx: &mut Ctx<'_>, token: &Token<'_>, tag_name: Option<&str>, tag: Option<&Tag>) -> Collection {
    let mut coll = match token.ty {
        T::BlockMap => resolve_block_map(ctx, token, tag),
        T::BlockSeq => resolve_block_seq(ctx, token, tag),
        _ => resolve_flow_collection(ctx, token, tag),
    };
    // If we got a tagName matching the class, or the tag name is '!',
    // then use the tagName from the node class used to create it.
    match tag_name {
        Some("!") => coll.base.tag = Some(coll.tag_name().into()),
        Some(name) => coll.base.tag = Some(name.into()),
        None => {}
    }
    coll
}
fn new_collection(default: CollectionKind, tag: Option<&Tag>) -> Collection {
    Collection::new(match tag.map(|t| t.kind) {
        Some(Kind::Set) => CollectionKind::Set,
        Some(Kind::OMap) => CollectionKind::OMap,
        _ => default,
    })
}
fn map_includes(ctx: &Ctx<'_>, items: &[Node], search: &Node) -> bool {
    let Some(key) = search.as_scalar().filter(|k| ctx.options.unique_keys && !k.merge_key) else { return false };
    items.iter().any(|it| it.as_pair().and_then(|p| p.key.as_scalar()).is_some_and(|k| !k.merge_key && k.value.strict_equals(&key.value)))
}
fn range_of(node: &Node) -> [i64; 3] {
    node.base().and_then(|b| b.range).unwrap_or_default()
}
fn append_comment(node: &mut Node, comment: &str) {
    if let Some(base) = node.base_mut() {
        append_line(&mut base.comment, comment);
    }
}

const START_COL_MSG: &str = "All mapping items must start at the same column";
fn resolve_block_map(ctx: &mut Ctx<'_>, bm: &Token<'_>, tag: Option<&Tag>) -> Collection {
    let mut map = new_collection(CollectionKind::Map, tag);
    ctx.at_root = false;
    let bm_indent = bm.indent.unwrap_or(0);
    let mut offset = bm.offset;
    let mut comment_end = None;
    for Item { start, key, sep, value, .. } in &bm.items {
        // key properties
        let key_props = resolve_props(
            start,
            PropArgs {
                flow: None,
                indicator: T::ExplicitKeyInd,
                next: key.as_deref().map(Next::token).or_else(|| Next::first(sep.as_ref())),
                offset,
                parent_indent: bm_indent,
                start_on_newline: true,
            },
            ctx.sink,
        );
        let implicit_key = key_props.found.is_none();
        if let Some(found) = key_props.found {
            if found.indent != bm_indent {
                ctx.sink.at(offset, "BAD_INDENT", START_COL_MSG);
            }
        } else {
            if let Some(key) = key {
                if key.ty == T::BlockSeq {
                    ctx.sink.at(offset, "BLOCK_AS_IMPLICIT_KEY", "A block sequence may not be used as an implicit map key");
                } else if key.indent.is_some_and(|i| i != bm_indent) {
                    ctx.sink.at(offset, "BAD_INDENT", START_COL_MSG);
                }
            }
            if key_props.anchor.is_none() && key_props.tag.is_none() && sep.is_none() {
                comment_end = Some(key_props.end);
                if !key_props.comment.is_empty() {
                    append_line(&mut map.base.comment, &key_props.comment);
                }
                continue;
            }
            if key_props.newline_after_prop.is_some() || contains_newline(key.as_deref()) {
                let pos = match key {
                    Some(key) => [key.offset, key.error_end()],
                    None => start.last().map_or([offset, offset + 1], token_pos),
                };
                ctx.sink.push(pos, "MULTILINE_IMPLICIT_KEY", "Implicit keys need to be on a single line", false);
            }
        }
        // key value
        ctx.at_key = true;
        let key_start = key_props.end;
        let mut key_node = match key {
            Some(key) => compose_node(ctx, key, &key_props),
            None => compose_empty_node(ctx, key_start, Some(start), &key_props),
        };
        if ctx.schema.compat.is_some() {
            ctx.thrown = flow_indent_check(bm_indent, key.as_deref(), ctx.sink);
            if ctx.thrown.is_some() {
                return map;
            }
        }
        ctx.at_key = false;
        if map_includes(ctx, &map.items, &key_node) {
            ctx.sink.at(key_start, "DUPLICATE_KEY", "Map keys must be unique");
        }
        // value properties
        let sep = sep.as_deref().unwrap_or(&[]);
        let value_props = resolve_props(
            sep,
            PropArgs {
                flow: None,
                indicator: T::MapValueInd,
                next: value.as_deref().map(Next::token),
                offset: range_of(&key_node)[2],
                parent_indent: bm_indent,
                start_on_newline: key.as_ref().is_none_or(|k| k.ty == T::BlockScalar),
            },
            ctx.sink,
        );
        offset = value_props.end;
        let pair = if let Some(found) = value_props.found {
            if implicit_key {
                if value.as_ref().is_some_and(|v| v.ty == T::BlockMap) && !value_props.has_newline {
                    ctx.sink.at(offset, "BLOCK_AS_IMPLICIT_KEY", "Nested mappings are not allowed in compact mappings");
                }
                if ctx.options.strict && key_props.start < found.offset - 1024 {
                    let msg = "The : indicator must be at most 1024 chars after the start of an implicit block mapping key";
                    ctx.sink.range(range_of(&key_node), "KEY_OVER_1024_CHARS", msg);
                }
            }
            // value value
            let value_node = match value {
                Some(value) => compose_node(ctx, value, &value_props),
                None => compose_empty_node(ctx, offset, Some(sep), &value_props),
            };
            if ctx.schema.compat.is_some() {
                ctx.thrown = flow_indent_check(bm_indent, value.as_deref(), ctx.sink);
                if ctx.thrown.is_some() {
                    return map;
                }
            }
            offset = range_of(&value_node)[2];
            Pair::new(key_node, value_node)
        } else {
            // key with no value
            if implicit_key {
                ctx.sink.range(range_of(&key_node), "MISSING_CHAR", "Implicit map keys need to be followed by map values");
            }
            if !value_props.comment.is_empty() {
                append_comment(&mut key_node, &value_props.comment);
            }
            Pair::new(key_node, Value::Null)
        };
        map.items.push(pair.into());
    }
    if let Some(end) = comment_end.filter(|&e| e != 0 && e < offset) {
        ctx.sink.at(end, "IMPOSSIBLE", "Map comment with trailing content");
    }
    map.base.range = Some([bm.offset, offset, comment_end.unwrap_or(offset)]);
    map
}
fn resolve_block_seq(ctx: &mut Ctx<'_>, bs: &Token<'_>, tag: Option<&Tag>) -> Collection {
    let mut seq = new_collection(CollectionKind::Seq, tag);
    ctx.at_root = false;
    ctx.at_key = false;
    let bs_indent = bs.indent.unwrap_or(0);
    let mut offset = bs.offset;
    let mut comment_end = None;
    for Item { start, value, .. } in &bs.items {
        let props = resolve_props(
            start,
            PropArgs {
                flow: None,
                indicator: T::SeqItemInd,
                next: value.as_deref().map(Next::token),
                offset,
                parent_indent: bs_indent,
                start_on_newline: true,
            },
            ctx.sink,
        );
        if props.found.is_none() {
            if props.anchor.is_some() || props.tag.is_some() || value.is_some() {
                if value.as_ref().is_some_and(|v| v.ty == T::BlockSeq) {
                    ctx.sink.at(props.end, "BAD_INDENT", "All sequence items must start at the same column");
                } else {
                    ctx.sink.at(offset, "MISSING_CHAR", "Sequence item without - indicator");
                }
            } else {
                comment_end = Some(props.end);
                if !props.comment.is_empty() {
                    seq.base.comment = Some(props.comment);
                }
                continue;
            }
        }
        let node = match value {
            Some(value) => compose_node(ctx, value, &props),
            None => compose_empty_node(ctx, props.end, Some(start), &props),
        };
        if ctx.schema.compat.is_some() {
            ctx.thrown = flow_indent_check(bs_indent, value.as_deref(), ctx.sink);
            if ctx.thrown.is_some() {
                return seq;
            }
        }
        offset = range_of(&node)[2];
        seq.items.push(node);
    }
    seq.base.range = Some([bs.offset, offset, comment_end.unwrap_or(offset)]);
    seq
}

const BLOCK_MSG: &str = "Block collections are not allowed within flow collections";
const FLOW_KEY_MSG: &str = "Implicit keys of flow sequence pairs need to be on a single line";
fn is_block(t: &Option<Box<Token<'_>>>) -> bool {
    t.as_ref().is_some_and(|t| matches!(t.ty, T::BlockMap | T::BlockSeq))
}
fn resolve_flow_collection(ctx: &mut Ctx<'_>, fc: &Token<'_>, tag: Option<&Tag>) -> Collection {
    let is_map = is_flow_map(fc);
    let (fc_name, fc_title) = if is_map { ("flow map", "Flow map") } else { ("flow sequence", "Flow sequence") };
    let mut coll = new_collection(if is_map { CollectionKind::Map } else { CollectionKind::Seq }, tag);
    coll.flow = Some(true);
    let at_root = ctx.at_root;
    ctx.at_root = false;
    ctx.at_key = false;
    let fc_indent = fc.indent.unwrap_or(0);
    let mut offset = fc.offset + 1;
    for (i, Item { start, key, sep, value, .. }) in fc.items.iter().enumerate() {
        let mut props = resolve_props(
            start,
            PropArgs {
                flow: Some(fc_name),
                indicator: T::ExplicitKeyInd,
                next: key.as_deref().map(Next::token).or_else(|| Next::first(sep.as_ref())),
                offset,
                parent_indent: fc_indent,
                start_on_newline: false,
            },
            ctx.sink,
        );
        if props.found.is_none() {
            if props.anchor.is_none() && props.tag.is_none() && sep.is_none() && value.is_none() {
                if let Some(comma) = props.comma.filter(|_| i == 0) {
                    ctx.sink.token(comma, "UNEXPECTED_TOKEN", format!("Unexpected , in {fc_name}"));
                } else if i < fc.items.len() - 1 {
                    ctx.sink.at(props.start, "UNEXPECTED_TOKEN", format!("Unexpected empty item in {fc_name}"));
                }
                if !props.comment.is_empty() {
                    append_line(&mut coll.base.comment, &props.comment);
                }
                offset = props.end;
                continue;
            }
            if !is_map
                && ctx.options.strict
                && contains_newline(key.as_deref())
                && let Some(key) = key
            {
                ctx.sink.node(key, "MULTILINE_IMPLICIT_KEY", FLOW_KEY_MSG);
            }
        }
        if i == 0 {
            if let Some(comma) = props.comma {
                ctx.sink.token(comma, "UNEXPECTED_TOKEN", format!("Unexpected , in {fc_name}"));
            }
        } else {
            if props.comma.is_none() {
                ctx.sink.at(props.start, "MISSING_CHAR", format!("Missing , between {fc_name} items"));
            }
            if !props.comment.is_empty() {
                let prev_comment = start
                    .iter()
                    .find(|t| !matches!(t.ty, T::Comma | T::Space))
                    .filter(|t| t.ty == T::Comment && t.source.len() > 1)
                    .map(|t| s(&t.source[1..]));
                if let Some(prev_comment) = prev_comment {
                    let prev = match coll.items.last_mut() {
                        Some(Node::Pair(p)) if p.value.is_nullish() => Some(&mut p.key),
                        Some(Node::Pair(p)) => Some(&mut p.value),
                        other => other,
                    };
                    if let Some(prev) = prev {
                        append_comment(prev, &prev_comment);
                    }
                    props.comment = props.comment.get(prev_comment.len() + 1..).unwrap_or_default().to_owned();
                }
            }
        }
        if !is_map && sep.is_none() && props.found.is_none() {
            // item is a value in a seq → key & sep are empty, start does not include ? or :
            let value_node = match value {
                Some(value) => compose_node(ctx, value, &props),
                None => compose_empty_node(ctx, props.end, None, &props),
            };
            offset = range_of(&value_node)[2];
            if is_block(value) {
                ctx.sink.range(range_of(&value_node), "BLOCK_IN_FLOW", BLOCK_MSG);
            }
            coll.items.push(value_node);
            continue;
        }
        // item is a key+value pair
        // key value
        ctx.at_key = true;
        let key_start = props.end;
        let mut key_node = match key {
            Some(key) => compose_node(ctx, key, &props),
            None => compose_empty_node(ctx, key_start, Some(start), &props),
        };
        if is_block(key) {
            ctx.sink.range(range_of(&key_node), "BLOCK_IN_FLOW", BLOCK_MSG);
        }
        ctx.at_key = false;
        // value properties
        let sep_tokens = sep.as_deref().unwrap_or(&[]);
        let value_props = resolve_props(
            sep_tokens,
            PropArgs {
                flow: Some(fc_name),
                indicator: T::MapValueInd,
                next: value.as_deref().map(Next::token),
                offset: range_of(&key_node)[2],
                parent_indent: fc_indent,
                start_on_newline: false,
            },
            ctx.sink,
        );
        if let Some(found) = value_props.found {
            if !is_map && props.found.is_none() && ctx.options.strict {
                if let Some(st) = sep_tokens.iter().take_while(|t| !std::ptr::eq(*t, found)).find(|t| t.ty == T::Newline) {
                    ctx.sink.token(st, "MULTILINE_IMPLICIT_KEY", FLOW_KEY_MSG);
                }
                if props.start < found.offset - 1024 {
                    let msg = "The : indicator must be at most 1024 chars after the start of an implicit flow sequence key";
                    ctx.sink.token(found, "KEY_OVER_1024_CHARS", msg);
                }
            }
        } else if let Some(value) = value {
            if at(value.source, 0) == ':' {
                ctx.sink.node(value, "MISSING_CHAR", format!("Missing space after : in {fc_name}"));
            } else {
                ctx.sink.at(value_props.start, "MISSING_CHAR", format!("Missing , or : between {fc_name} items"));
            }
        }
        // value value
        let value_node = match value {
            Some(value) => Some(compose_node(ctx, value, &value_props)),
            None if value_props.found.is_some() => Some(compose_empty_node(ctx, value_props.end, Some(sep_tokens), &value_props)),
            None => None,
        };
        if let Some(node) = &value_node {
            if is_block(value) {
                ctx.sink.range(range_of(node), "BLOCK_IN_FLOW", BLOCK_MSG);
            }
        } else if !value_props.comment.is_empty() {
            append_comment(&mut key_node, &value_props.comment);
        }
        if is_map && map_includes(ctx, &coll.items, &key_node) {
            ctx.sink.at(key_start, "DUPLICATE_KEY", "Map keys must be unique");
        }
        let key_range = range_of(&key_node);
        let end_range = value_node.as_ref().map(range_of);
        let pair = Pair::new(key_node, value_node.unwrap_or_default());
        if is_map {
            coll.items.push(pair.into());
        } else {
            let mut map = Collection::new(CollectionKind::Map);
            map.flow = Some(true);
            map.items.push(pair.into());
            let end = end_range.unwrap_or(key_range);
            map.base.range = Some([key_range[0], end[1], end[2]]);
            coll.items.push(map.into());
        }
        offset = end_range.map_or(value_props.end, |r| r[2]);
    }
    let expected_end = if is_map { T::FlowMapEnd } else { T::FlowSeqEnd };
    let mut rest = fc.end.as_deref().unwrap_or(&[]);
    let mut ce_pos = offset;
    match rest.first() {
        Some(ce) if ce.ty == expected_end => {
            ce_pos = ce.offset + ce.source.len() as i64;
            rest = &rest[1..];
        }
        ce => {
            let expected = if is_map { '}' } else { ']' };
            let (code, msg) = if at_root {
                ("MISSING_CHAR", format!("{fc_title} must end with a {expected}"))
            } else {
                ("BAD_INDENT", format!("{fc_title} in block collection must be sufficiently indented and end with a {expected}"))
            };
            ctx.sink.at(offset, code, msg);
            if ce.is_some_and(|ce| ce.source.len() == 1) {
                rest = &rest[1..];
            }
        }
    }
    let mut end_offset = ce_pos;
    if !rest.is_empty() {
        let end = resolve_end(rest, ce_pos, ctx.options.strict, ctx.sink);
        if !end.comment.is_empty() {
            append_line(&mut coll.base.comment, &end.comment);
        }
        end_offset = end.offset;
    }
    coll.base.range = Some([fc.offset, ce_pos, end_offset]);
    coll
}

fn contains_newline(key: Option<&Token<'_>>) -> bool {
    let mut pending: Vec<&Token<'_>> = key.into_iter().collect();
    while let Some(key) = pending.pop() {
        let has = |list: Option<&[SourceToken<'_>]>| list.is_some_and(|l| l.iter().any(|t| t.ty == T::Newline));
        match key.ty {
            T::Alias | T::Scalar | T::DoubleQuotedScalar | T::SingleQuotedScalar => {
                if key.source.contains(&NL) || has(key.end.as_deref()) {
                    return true;
                }
            }
            T::FlowCollection => {
                for it in &key.items {
                    if has(Some(&it.start)) || has(it.sep.as_deref()) {
                        return true;
                    }
                    pending.extend(it.key.as_deref());
                    pending.extend(it.value.as_deref());
                }
            }
            _ => return true,
        }
    }
    false
}
fn flow_indent_check(indent: i64, fc: Option<&Token<'_>>, sink: &mut Sink) -> Option<&'static str> {
    let fc = fc.filter(|fc| fc.ty == T::FlowCollection)?;
    let Some(end) = fc.end.as_ref().and_then(|e| e.first()) else {
        return Some("Cannot read properties of undefined (reading 'indent')");
    };
    if end.indent == indent && matches!(end.ty, T::FlowSeqEnd | T::FlowMapEnd) && contains_newline(Some(fc)) {
        sink.push(token_pos(end), "BAD_INDENT", "Flow end indicator should be more indented than parent", true);
    }
    None
}

// --- documents ---

fn compose_doc(options: &Options, directives: &mut Directives, token: &Token<'_>, sink: &mut Sink) -> Result<Document> {
    let mut doc = Document::with_directives(options, directives.at_document())?;
    let start = &token.start;
    let props = resolve_props(
        start,
        PropArgs {
            flow: None,
            indicator: T::DocStart,
            next: token.value.as_deref().map(Next::token).or_else(|| Next::first(token.end.as_ref())),
            offset: token.offset,
            parent_indent: 0,
            start_on_newline: true,
        },
        sink,
    );
    if props.found.is_some() {
        doc.directives.doc_start = Some(true);
        if token.value.as_ref().is_some_and(|v| matches!(v.ty, T::BlockMap | T::BlockSeq)) && !props.has_newline {
            sink.at(props.end, "MISSING_CHAR", "Block collection cannot start on same line with directives-end marker");
        }
    }
    let mut ctx = Ctx { at_key: false, at_root: true, depth: 0, directives: &doc.directives, options, schema: &mut doc.schema, sink, thrown: None };
    let contents = match &token.value {
        Some(value) => compose_node(&mut ctx, value, &props),
        None => compose_empty_node(&mut ctx, props.end, Some(start), &props),
    };
    let content_end = range_of(&contents)[2];
    doc.contents = contents;
    let re = resolve_end(token.end.as_deref().unwrap_or(&[]), content_end, false, sink);
    if !re.comment.is_empty() {
        doc.comment = Some(re.comment);
    }
    doc.range = Some([token.offset, content_end, re.offset]);
    Ok(doc)
}

fn parse_prelude(prelude: &[&[u16]]) -> (String, bool) {
    let mut comment = String::new();
    let mut at_comment = false;
    let mut after_empty_line = false;
    let mut i = 0;
    while i < prelude.len() {
        match at(prelude[i], 0) {
            '#' => {
                if !comment.is_empty() {
                    comment.push_str(if after_empty_line { "\n\n" } else { "\n" });
                }
                let text = &prelude[i][1..];
                comment.push_str(&if text.is_empty() { " ".to_owned() } else { s(text) });
                at_comment = true;
                after_empty_line = false;
            }
            '%' => {
                if prelude.get(i + 1).map_or(UNDEF, |p| at(p, 0)) != '#' {
                    i += 1;
                }
                at_comment = false;
            }
            _ => {
                // This may be wrong after doc-end, but in that case it doesn't matter
                if !at_comment {
                    after_empty_line = true;
                }
                at_comment = false;
            }
        }
        i += 1;
    }
    (comment, after_empty_line)
}

/// `Composer`
struct Composer<'a> {
    options: &'a Options,
    directives: Directives,
    doc: Option<Document>,
    at_directives: bool,
    prelude: Vec<&'a [u16]>,
    sink: Sink,
    docs: Vec<Document>,
}

/// The documents of a token stream; `end_offset` forces one out of an empty stream.
pub fn compose(tokens: Vec<Token<'_>>, options: &Options, end_offset: Option<i64>) -> Result<Vec<Document>> {
    let mut c = Composer {
        options,
        directives: Directives::new(options.version.as_str()),
        doc: None,
        at_directives: false,
        prelude: Vec::new(),
        sink: Sink::default(),
        docs: Vec::new(),
    };
    for token in &tokens {
        c.next(token)?;
    }
    if let Some(mut doc) = c.doc.take() {
        c.decorate(&mut doc, true);
        c.docs.push(doc);
    } else if let Some(end) = end_offset {
        let mut doc = Document::with_directives(options, c.directives.at_document())?;
        if c.at_directives {
            c.sink.at(end, "MISSING_CHAR", "Missing directives-end indicator line");
        }
        doc.range = Some([0, end, end]);
        c.decorate(&mut doc, false);
        c.docs.push(doc);
    }
    Ok(c.docs)
}

impl<'a> Composer<'a> {
    fn decorate(&mut self, doc: &mut Document, after_doc: bool) {
        let (comment, after_empty_line) = parse_prelude(&self.prelude);
        if !comment.is_empty() {
            if after_doc {
                append_line(&mut doc.comment, &comment);
            } else if after_empty_line || doc.directives.doc_start.is_some() || doc.contents.is_nullish() {
                doc.comment_before = Some(comment);
            } else {
                let target = match &mut doc.contents {
                    Node::Collection(dc) if dc.flow != Some(true) && !dc.items.is_empty() => match &mut dc.items[0] {
                        Node::Pair(p) => &mut p.key,
                        it => it,
                    },
                    dc => dc,
                };
                if let Some(base) = target.base_mut() {
                    prepend_line(&mut base.comment_before, comment);
                }
            }
        }
        let sink = std::mem::take(&mut self.sink);
        if after_doc {
            doc.errors.extend(sink.errors);
            doc.warnings.extend(sink.warnings);
        } else {
            doc.errors = sink.errors;
            doc.warnings = sink.warnings;
        }
        self.prelude.clear();
    }
    fn next(&mut self, token: &Token<'a>) -> Result<()> {
        let pos = [token.offset, token.error_end()];
        match token.ty {
            T::Directive => {
                let sink = &mut self.sink;
                self.directives
                    .add(&s(token.source), &mut |offset, message, warning| sink.push([pos[0] + offset, pos[1]], "BAD_DIRECTIVE", message, warning));
                self.prelude.push(token.source);
                self.at_directives = true;
            }
            T::Document => {
                let mut doc = compose_doc(self.options, &mut self.directives, token, &mut self.sink)?;
                if self.at_directives && doc.directives.doc_start.is_none() {
                    self.sink.push(pos, "MISSING_CHAR", "Missing directives-end/doc-start indicator line", false);
                }
                self.decorate(&mut doc, false);
                self.docs.extend(self.doc.replace(doc));
                self.at_directives = false;
            }
            T::ByteOrderMark | T::Space => {}
            T::Comment | T::Newline => self.prelude.push(token.source),
            T::Error => {
                let mut msg = token.message.clone().unwrap_or_default();
                if !token.source.is_empty() {
                    msg.push_str(": ");
                    msg.push_str(&s(&js::json_quote(token.source)));
                }
                let error = YAMLError { name: "YAMLParseError", code: "UNEXPECTED_TOKEN", message: msg, pos, line_pos: None };
                match &mut self.doc {
                    Some(doc) if !self.at_directives => doc.errors.push(error),
                    _ => self.sink.errors.push(error),
                }
            }
            T::DocEnd => {
                let Some(mut doc) = self.doc.take() else {
                    self.sink.push(pos, "UNEXPECTED_TOKEN", "Unexpected doc-end without preceding document", false);
                    return Ok(());
                };
                doc.directives.doc_end = true;
                let end = resolve_end(
                    token.end.as_deref().unwrap_or(&[]),
                    token.offset + token.source.len() as i64,
                    doc.options.strict,
                    &mut self.sink,
                );
                self.decorate(&mut doc, true);
                if !end.comment.is_empty() {
                    append_line(&mut doc.comment, &end.comment);
                }
                if let Some(range) = &mut doc.range {
                    range[2] = end.offset;
                }
                self.doc = Some(doc);
            }
            ty => self.sink.push(pos, "UNEXPECTED_TOKEN", format!("Unsupported token {}", ty.name()), false),
        }
        Ok(())
    }
}

