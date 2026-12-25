//! Nodes → YAML text.
use crate::create_node::Creator;
use crate::date;
use crate::document::Document;
use crate::fold::{FoldOptions, Mode, fold_flow_lines};
use crate::js::{self, NL, PushStr, SP, TAB, U, UNDEF, at, index_of, is_lt, pad_newline_runs, slice, starts_with, substr, substring, u};
use crate::node::{Collection, CollectionKind, Node, NodeBase, Pair, Scalar, ScalarType, truthy};
use crate::options::{BlockQuote, CollectionStyle, Options};
use crate::tags::{self, FLOAT_TAG, Kind, STR_TAG, Tag};
use crate::value::Value;
use rt_core::{Error, Result};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

/// The stringify context. Copied for a nested level, as `Object.assign({}, ctx)`; `anchors` is shared.
#[derive(Clone)]
struct Ctx<'x> {
    anchors: Rc<RefCell<HashSet<String>>>,
    doc: &'x Document,
    options: &'x Options,
    indent: usize,
    indent_step: usize,
    in_flow: Option<bool>,
    all_null_values: bool,
    implicit_key: bool,
    /// The value is a string, not another type's text.
    actual_string: bool,
    force_block_indent: bool,
    indent_at_start: Option<i64>,
}
impl<'x> Ctx<'x> {
    fn new(doc: &'x Document, options: &'x Options) -> Self {
        Ctx {
            anchors: Rc::default(),
            doc,
            options,
            indent: 0,
            indent_step: options.indent,
            in_flow: match options.collection_style {
                CollectionStyle::Any => None,
                CollectionStyle::Block => Some(false),
                CollectionStyle::Flow => Some(true),
            },
            all_null_values: false,
            implicit_key: false,
            actual_string: false,
            force_block_indent: false,
            indent_at_start: None,
        }
    }
    fn flow(&self) -> bool {
        self.in_flow == Some(true)
    }
    fn fold(&self, indent_at_start: Option<i64>) -> FoldOptions {
        FoldOptions { indent_at_start, line_width: self.options.line_width, min_content_width: self.options.min_content_width }
    }
}
/// The `onComment` and `onChompKeep` callbacks: a flag to raise, or nothing to call.
type Call<'f> = Option<&'f mut bool>;
fn call(f: Call<'_>) {
    if let Some(f) = f {
        *f = true;
    }
}

// --- comments ---

/// `#` at the start of each line that is not empty; a line of one space becomes `#`.
fn stringify_comment(text: &str) -> U {
    let text = u(text);
    let mut out = U::with_capacity(text.len() + 1);
    let mut i = 0;
    let mut line_start = true;
    while i < text.len() {
        if line_start && !is_lt(text[i]) {
            out.add("#");
            if text[i] == SP && text.get(i + 1).is_none_or(|&c| is_lt(c)) {
                i += 1;
                line_start = false;
                continue;
            }
        }
        out.push(text[i]);
        line_start = is_lt(text[i]);
        i += 1;
    }
    out
}
fn indent_comment(comment: U, indent: usize) -> U {
    if !comment.is_empty() && comment.iter().all(|&c| c == NL) {
        return comment[1..].to_vec();
    }
    if indent == 0 {
        return comment;
    }
    let mut out = U::with_capacity(comment.len() + indent);
    for i in 0..comment.len() {
        if i == 0 || is_lt(comment[i - 1]) {
            let rest = comment[i..].iter().find(|&&c| c != SP);
            if rest.is_some_and(|&c| !is_lt(c)) {
                out.spaces(indent);
            }
        }
        out.push(comment[i]);
    }
    out
}
/// Appends a comment to the line that ends `str`.
fn add_line_comment(str: &mut U, indent: usize, comment: &str) {
    let comment = stringify_comment(comment);
    if str.last() == Some(&NL) {
        str.add_u(&indent_comment(comment, indent));
    } else if comment.contains(&NL) {
        str.push(NL);
        str.add_u(&indent_comment(comment, indent));
    } else {
        if str.last() != Some(&SP) {
            str.push(SP);
        }
        str.add_u(&comment);
    }
}
fn trim_start(mut s: &[u16]) -> &[u16] {
    while let [c, rest @ ..] = s
        && char::from_u32(u32::from(*c)).is_some_and(|c| js::trim(c.encode_utf8(&mut [0; 4])).is_empty())
    {
        s = rest;
    }
    s
}
fn strip_leading_newlines(s: &str) -> &str {
    s.trim_start_matches('\n')
}
fn add_comment_before(ctx: &Ctx<'_>, lines: &mut Vec<U>, comment: Option<&str>, chomp_keep: bool) {
    let comment = comment.map(|c| if chomp_keep { strip_leading_newlines(c) } else { c });
    if let Some(c) = comment.filter(|c| !c.is_empty()) {
        let ic = indent_comment(stringify_comment(c), ctx.indent);
        lines.push(trim_start(&ic).to_vec()); // Avoid double indent on first line
    }
}

// --- documents ---

/// `stringifyDocument`
pub fn stringify_document(doc: &Document, options: &Options) -> Result<String> {
    let mut lines: Vec<U> = Vec::new();
    let mut has_directives = options.directives == Some(true);
    if options.directives != Some(false) {
        let dir = doc.directives.to_lines(&doc.contents);
        if !dir.is_empty() {
            lines.push(u(&dir));
            has_directives = true;
        } else if doc.directives.doc_start == Some(true) {
            has_directives = true;
        }
    }
    if has_directives {
        lines.push(u("---"));
    }
    let mut ctx = Ctx::new(doc, options);
    if let Some(cb) = truthy(&doc.comment_before) {
        if lines.len() != 1 {
            lines.insert(0, U::new());
        }
        lines.insert(0, indent_comment(stringify_comment(cb), 0));
    }
    let doc_comment = truthy(&doc.comment);
    let mut chomp_keep = false;
    let mut content_comment = None;
    let is_falsy = matches!(&doc.contents, Node::Value(v) if !v.is_truthy());
    if is_falsy {
        lines.push(stringify(&doc.contents, &mut ctx, None, None)?);
    } else {
        if let Some(base) = doc.contents.base() {
            if base.space_before && has_directives {
                lines.push(U::new());
            }
            if let Some(cb) = base.comment_before() {
                lines.push(indent_comment(stringify_comment(cb), 0));
            }
            // top-level block scalars need to be indented if followed by a comment
            ctx.force_block_indent = doc_comment.is_some();
            content_comment = base.comment();
        }
        let mut comment_done = false;
        let on_chomp_keep = if content_comment.is_some() { None } else { Some(&mut chomp_keep) };
        let mut body = stringify(&doc.contents, &mut ctx, Some(&mut comment_done), on_chomp_keep)?;
        if comment_done {
            content_comment = None;
        }
        if let Some(c) = content_comment {
            add_line_comment(&mut body, 0, c);
        }
        if matches!(at(&body, 0), '|' | '>') && lines.last().is_some_and(|l| js::s(l) == "---") {
            // Top-level block scalars with a preceding doc marker ought to use the same line for their header.
            let mut line = u("--- ");
            line.add_u(&body);
            if let Some(last) = lines.last_mut() {
                *last = line;
            }
        } else {
            lines.push(body);
        }
    }
    if doc.directives.doc_end {
        match doc_comment.map(stringify_comment) {
            None => lines.push(u("...")),
            Some(cs) if cs.contains(&NL) => {
                lines.push(u("..."));
                lines.push(indent_comment(cs, 0));
            }
            Some(cs) => {
                let mut line = u("... ");
                line.add_u(&cs);
                lines.push(line);
            }
        }
    } else if let Some(dc) = doc_comment.map(|c| if chomp_keep { strip_leading_newlines(c) } else { c }).filter(|c| !c.is_empty()) {
        if (!chomp_keep || content_comment.is_some()) && lines.last().is_some_and(|l| !l.is_empty()) {
            lines.push(U::new());
        }
        lines.push(indent_comment(stringify_comment(dc), 0));
    }
    let mut out = String::new();
    for line in &lines {
        out.push_str(&js::s(line));
        out.push('\n');
    }
    Ok(out)
}

/// A collection key as an object's property name.
pub fn stringify_key(doc: &Document, options: &Options, anchors: HashSet<String>, key: &Node) -> Result<String> {
    let mut ctx = Ctx::new(doc, options);
    ctx.anchors = Rc::new(RefCell::new(anchors));
    ctx.in_flow = Some(true);
    Ok(match key {
        Node::Scalar(s) => js::to_js_string(&s.value),
        Node::Alias(a) => js::s(&stringify_alias(&a.source, &ctx)?),
        Node::Collection(c) => js::s(&collection_to_string(c, &ctx, None, None)?),
        _ => String::new(),
    })
}

// --- nodes ---

fn get_tag_object<'t>(tags: &'t [Arc<Tag>], node: &Node) -> Result<&'t Arc<Tag>> {
    let (format, tag) = (node.as_scalar().and_then(|s| s.format), node.base().and_then(|b| truthy(&b.tag)));
    if let Some(tag) = tag {
        let mut matching = tags.iter().filter(|t| t.tag == tag);
        let first = matching.clone().next();
        if let Some(t) = matching.find(|t| t.format == format).or(first) {
            return Ok(t);
        }
    }
    let found = match node {
        Node::Scalar(s) => {
            let identifies = |t: &&Arc<Tag>| if s.merge_key { t.kind == Kind::Merge } else { t.identifies(&s.value) };
            let mut matching: Vec<_> = tags.iter().filter(identifies).collect();
            if matching.len() > 1 && matching.iter().any(|t| t.has_test()) {
                matching.retain(|t| t.has_test());
            }
            matching.iter().find(|t| t.format == format).or_else(|| matching.iter().find(|t| t.format.is_none())).copied()
        }
        Node::Collection(c) => tags.iter().find(|t| match t.kind {
            Kind::Map => c.is_map(),
            Kind::Seq => c.is_seq(),
            Kind::Set => c.kind == CollectionKind::Set,
            Kind::OMap => c.kind == CollectionKind::OMap,
            _ => false,
        }),
        _ => None,
    };
    found.ok_or_else(|| {
        let name = match node {
            Node::Scalar(s) => match &s.value {
                Value::Undefined => "undefined",
                Value::Null => "null",
                Value::Bool(_) => "Boolean",
                Value::Number(_) => "Number",
                Value::String(_) => "String",
                Value::Date(_) => "Date",
                Value::Bytes(_) => "Buffer",
                Value::Array(_) => "Array",
                Value::Object(_) => "Object",
                Value::Map(_) => "Map",
                Value::Set(_) => "Set",
            },
            Node::Collection(c) => match c.kind {
                CollectionKind::Map => "YAMLMap",
                CollectionKind::Seq => "YAMLSeq",
                CollectionKind::Set => "YAMLSet",
                CollectionKind::OMap => "YAMLOMap",
            },
            _ => "Object",
        };
        Error::new(format!("Tag not resolved for {name} value"))
    })
}

/// A name that can be an anchor; the original's `\x19` upper bound is kept.
fn anchor_is_valid(anchor: &str) -> Result<()> {
    let bad = |c: char| c <= '\x19' || matches!(c, ',' | '[' | ']' | '{' | '}') || js::trim(c.encode_utf8(&mut [0; 4])).is_empty();
    if anchor.chars().any(bad) {
        return Err(Error::new(format!("Anchor must not contain whitespace or control characters: {}", js::json_quote_str(anchor))));
    }
    Ok(())
}
// needs to be called before value stringifier to allow for circular anchor refs
fn stringify_props(node: &Node, tag_obj: &Tag, ctx: &Ctx<'_>) -> Result<String> {
    let mut props = Vec::new();
    if let Some(anchor) = node.anchor() {
        anchor_is_valid(anchor)?;
        ctx.anchors.borrow_mut().insert(anchor.to_owned());
        props.push(format!("&{anchor}"));
    }
    let tag = match node.base().and_then(|b| b.tag.as_deref()) {
        Some(tag) => Some(tag),
        None if tag_obj.is_default() => None,
        None => Some(tag_obj.tag.as_str()),
    };
    if let Some(tag) = tag.filter(|t| !t.is_empty()) {
        props.push(ctx.doc.directives.tag_string(tag));
    }
    Ok(props.join(" "))
}
fn stringify_alias(source: &str, ctx: &Ctx<'_>) -> Result<U> {
    anchor_is_valid(source)?;
    if ctx.options.verify_alias_order && !ctx.anchors.borrow().contains(source) {
        return Err(Error::new(format!("Unresolved alias (the anchor must be set before the alias): {source}")));
    }
    Ok(u(&if ctx.implicit_key { format!("*{source} ") } else { format!("*{source}") }))
}

/// The node of a plain value standing in a node's place, with its tag (`doc.createNode(value)`).
fn wrap(value: &Value, ctx: &Ctx<'_>) -> Result<(Node, Option<Arc<Tag>>)> {
    let options = Options { sort_map_entries: ctx.doc.options.sort_map_entries.clone(), ..Options::default() };
    Creator::new(&ctx.doc.schema, &ctx.doc.contents, &options).create_root(value, None)
}

fn stringify(item: &Node, ctx: &mut Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    js::grow(|| stringify_inner(item, ctx, on_comment, on_chomp_keep))
}
fn stringify_inner(item: &Node, ctx: &mut Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    let wrapped;
    let mut tag_obj = None;
    let node = match item {
        Node::Pair(p) => return stringify_pair(p, ctx, on_comment, on_chomp_keep),
        Node::Alias(a) => return stringify_alias(&a.source, ctx),
        Node::Value(v) => {
            (wrapped, tag_obj) = wrap(v, ctx)?;
            &wrapped
        }
        node => node,
    };
    let doc = ctx.doc;
    let tag_obj = match &tag_obj {
        Some(t) => t,
        None => get_tag_object(&doc.schema.tags, node)?,
    };
    let props = stringify_props(node, tag_obj, ctx)?;
    if !props.is_empty() {
        ctx.indent_at_start = Some(ctx.indent_at_start.unwrap_or(0) + js::u(&props).len() as i64 + 1);
    }
    let str = match node {
        Node::Scalar(s) => stringify_scalar(s, tag_obj, ctx, on_comment, on_chomp_keep)?,
        // A collection with a scalar's tag: the tag's `stringify` reads the members of a scalar and finds none.
        Node::Collection(c) if tag_obj.collection().is_none() && (tag_obj.kind != Kind::Custom || tag_obj.stringify.is_some()) => {
            if matches!(tag_obj.kind, Kind::JsonStr | Kind::JsonNull | Kind::JsonBool | Kind::JsonInt | Kind::JsonFloat) {
                return Err(Error::type_error("Cannot read properties of undefined (reading '0')"));
            }
            let bare = Scalar { value: Value::Undefined, base: c.base.clone(), ..Scalar::default() };
            stringify_scalar(&bare, tag_obj, ctx, on_comment, on_chomp_keep)?
        }
        Node::Collection(c) => collection_to_string(c, ctx, on_comment, on_chomp_keep)?,
        _ => U::new(),
    };
    if props.is_empty() {
        return Ok(str);
    }
    let mut out = u(&props);
    if matches!(node, Node::Scalar(_)) || matches!(at(&str, 0), '{' | '[') {
        out.push(SP);
    } else {
        out.push(NL);
        out.spaces(ctx.indent);
    }
    out.add_u(&str);
    Ok(out)
}

/// `tag.stringify(item, ctx, …)`
fn stringify_scalar(s: &Scalar, tag: &Tag, ctx: &mut Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    use Kind::*;
    let source = s.source.as_deref().filter(|s| !s.is_empty());
    let options = ctx.options;
    let bool_str = |b: bool| if b { u(&options.true_str) } else { u(&options.false_str) };
    let non_negative_int = matches!(s.value, Value::Number(n) if n.fract() == 0.0 && n >= 0.0);
    let radix11 = |radix, prefix: &str| match s.value {
        Value::Number(n) if n.fract() == 0.0 => u(&format!("{}{prefix}{}", if n < 0.0 { "-" } else { "" }, js::to_radix(n.abs(), radix))),
        _ => stringify_number(s),
    };
    Ok(match tag.kind {
        Custom => match &tag.stringify {
            Some(f) => u(&f(s)),
            None => stringify_string(&StrItem::scalar(s), ctx, on_comment, on_chomp_keep)?,
        },
        Str => {
            let mut ctx = Ctx { actual_string: true, ..ctx.clone() };
            stringify_string(&StrItem::scalar(s), &mut ctx, on_comment, on_chomp_keep)?
        }
        Null => match &s.source {
            Some(source) if tags::is_null_source(source) => u(source),
            _ => u(&options.null_str),
        },
        Bool => match source.filter(|v| tags::is_bool_source(v)) {
            Some(v) if s.value == v.starts_with(['t', 'T']) => u(v),
            _ => bool_str(s.value.is_truthy()),
        },
        True11 | False11 => {
            let b = s.value.is_truthy();
            match source.filter(|v| if b { tags::is_true11(v) } else { tags::is_false11(v) }) {
                Some(v) => u(v),
                None => bool_str(b),
            }
        }
        IntOct if non_negative_int => u(&format!("0o{}", js::to_radix(js::to_number(&s.value), 8))),
        IntHex if non_negative_int => u(&format!("0x{}", js::to_radix(js::to_number(&s.value), 16))),
        IntBin11 => radix11(2, "0b"),
        IntOct11 => radix11(8, "0"),
        IntHex11 => radix11(16, "0x"),
        FloatExp | FloatExp11 => {
            let n = js::to_number(&s.value);
            if n.is_finite() { u(&js::to_exponential(n)) } else { stringify_number(s) }
        }
        IntOct | IntHex | Int | Int11 | FloatNaN | Float | Float11 => stringify_number(s),
        IntTime | FloatTime => stringify_sexagesimal(s),
        JsonStr | JsonNull | JsonBool | JsonInt | JsonFloat => u(&js::json_stringify(&s.value)),
        Merge => u("<<"),
        Timestamp => match &s.value {
            v if v.is_nullish() => U::new(),
            Value::Date(ms) => {
                let iso = date::to_iso_string(**ms).ok_or_else(|| Error::range_error("Invalid time value"))?;
                let short = iso.strip_suffix(".000Z").map(|t| t.strip_suffix("T00:00:00").unwrap_or(t));
                u(short.unwrap_or(&iso))
            }
            _ => return Err(Error::type_error("value?.toISOString is not a function")),
        },
        Binary => {
            let bytes = match &s.value {
                v if !v.is_truthy() => return Ok(U::new()),
                Value::Bytes(b) => b,
                _ => {
                    // `Buffer.from(value.buffer)`
                    let message = "The first argument must be of type string or an instance of Buffer, ArrayBuffer, or Array or an Array-like Object. Received undefined";
                    return Err(Error::type_error(message).with_code("ERR_INVALID_ARG_TYPE"));
                }
            };
            let mut str = u(&rt_js::base64::encode(&***bytes));
            let ty = s.r#type.unwrap_or(ScalarType::BlockLiteral);
            if ty != ScalarType::QuoteDouble {
                let width = (options.line_width - ctx.indent as i64).max(options.min_content_width).max(0) as usize;
                if width == 0 {
                    return Err(Error::range_error("Invalid array length"));
                }
                let sep = if ty == ScalarType::BlockLiteral { NL } else { SP };
                str = str.chunks(width).collect::<Vec<_>>().join(&sep);
            }
            let item = StrItem { comment: s.base.comment(), ty: Some(ty), value: str };
            stringify_string(&item, ctx, on_comment, on_chomp_keep)?
        }
        // Without a stringify of its own the value's text is written as a string.
        JsonError | Map | Seq | OMap | Pairs | Set => stringify_string(&StrItem::scalar(s), ctx, on_comment, on_chomp_keep)?,
    })
}
fn stringify_number(s: &Scalar) -> U {
    let num = js::to_number(&s.value);
    if !num.is_finite() {
        return u(if num.is_nan() {
            ".nan"
        } else if num < 0.0 {
            "-.inf"
        } else {
            ".inf"
        });
    }
    let mut n = match s.value {
        Value::Number(n) if n == 0.0 && n.is_sign_negative() => "-0".into(),
        ref v => js::json_stringify(v),
    };
    if s.format.is_none()
        && s.min_fraction_digits > 0
        && truthy(&s.base.tag).is_none_or(|t| t == FLOAT_TAG)
        && n.strip_prefix('-').unwrap_or(&n).starts_with(|c: char| c.is_ascii_digit())
        && !n.contains('e')
    {
        let i = n.find('.').unwrap_or_else(|| {
            n.push('.');
            n.len() - 1
        });
        let d = s.min_fraction_digits.saturating_sub(n.len() - i - 1);
        n.extend(std::iter::repeat_n('0', d));
    }
    u(&n)
}
/// `hhhh:mm:ss.sss`
fn stringify_sexagesimal(s: &Scalar) -> U {
    let mut value = js::to_number(&s.value);
    if !value.is_finite() {
        return stringify_number(s);
    }
    let sign = if value < 0.0 { "-" } else { "" };
    value = value.abs();
    let mut parts = vec![value % 60.0]; // seconds, including ms
    if value < 60.0 {
        parts.insert(0, 0.0); // at least one : is required
    } else {
        value = (value - parts[0]) / 60.0;
        parts.insert(0, value % 60.0); // minutes
        if value >= 60.0 {
            value = (value - parts[0]) / 60.0;
            parts.insert(0, value); // hours
        }
    }
    let mut text = parts.into_iter().map(|n| format!("{:0>2}", js::number_to_string(n))).collect::<Vec<_>>().join(":");
    // % 60 may introduce error
    let digits = text.len() - text.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if let Some(i) = text[text.len() - digits..].find("000000") {
        text.truncate(text.len() - digits + i);
    }
    u(&format!("{sign}{text}"))
}

// --- collections ---

fn collection_to_string(c: &Collection, ctx: &Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    if c.is_seq() {
        return stringify_collection(c, ctx, ctx.indent + 2, on_comment, on_chomp_keep);
    }
    let mut ctx = ctx.clone();
    if c.kind == CollectionKind::Set {
        if !c.has_all_null_values(true) {
            return Err(Error::new("Set items must all have null values"));
        }
        ctx.all_null_values = true;
    }
    if let Some(item) = c.items.iter().find(|it| it.as_pair().is_none()) {
        return Err(Error::new(format!("Map items must all be pairs; found {} instead", js::json_quote_str(&item.to_js_string()))));
    }
    if !ctx.all_null_values && c.has_all_null_values(false) {
        ctx.all_null_values = true;
    }
    stringify_collection(c, &ctx, ctx.indent, on_comment, on_chomp_keep)
}
fn stringify_collection(c: &Collection, ctx: &Ctx<'_>, item_indent: usize, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    if ctx.in_flow.or(c.flow) == Some(true) {
        stringify_flow_collection(c, ctx, item_indent)
    } else {
        stringify_block_collection(c, ctx, item_indent, on_comment, on_chomp_keep)
    }
}
fn stringify_block_collection(c: &Collection, ctx: &Ctx<'_>, item_indent: usize, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    let mut item_ctx = Ctx { indent: item_indent, ..ctx.clone() };
    let mut chomp_keep = false; // flag for the preceding node's status
    let mut lines: Vec<U> = Vec::new();
    for item in &c.items {
        let mut comment = None;
        let before = |lines: &mut Vec<U>, base: &NodeBase| {
            if !chomp_keep && base.space_before {
                lines.push(U::new());
            }
            add_comment_before(ctx, lines, base.comment_before(), chomp_keep);
        };
        if let Some(base) = item.base() {
            before(&mut lines, base);
            comment = base.comment();
        } else if let Some(base) = item.as_pair().and_then(|p| p.key.base()) {
            before(&mut lines, base);
        }
        chomp_keep = false;
        let mut comment_done = false;
        let mut str = stringify(item, &mut item_ctx, Some(&mut comment_done), Some(&mut chomp_keep))?;
        if let Some(comment) = comment.filter(|_| !comment_done) {
            add_line_comment(&mut str, item_indent, comment);
            chomp_keep = false;
        }
        if c.is_seq() {
            let mut line = u("- ");
            line.add_u(&str);
            str = line;
        }
        lines.push(str);
    }
    let mut str = U::new();
    if lines.is_empty() {
        str.add(if c.is_map() { "{}" } else { "[]" });
    }
    for (i, line) in lines.iter().enumerate() {
        if i > 0 {
            str.push(NL);
            if !line.is_empty() {
                str.spaces(ctx.indent);
            }
        }
        str.add_u(line);
    }
    if let Some(comment) = c.base.comment() {
        str.push(NL);
        str.add_u(&indent_comment(stringify_comment(comment), ctx.indent));
        call(on_comment);
    } else if chomp_keep {
        call(on_chomp_keep);
    }
    Ok(str)
}
fn stringify_flow_collection(c: &Collection, ctx: &Ctx<'_>, item_indent: usize) -> Result<U> {
    let item_indent = item_indent + ctx.indent_step;
    let mut item_ctx = Ctx { indent: item_indent, in_flow: Some(true), ..ctx.clone() };
    let line_width = ctx.options.line_width;
    let mut req_newline = false;
    let mut lines_at_value = 0;
    let mut lines: Vec<U> = Vec::new();
    let width = |lines: &[U]| lines.iter().map(|l| l.len() as i64 + 2).sum::<i64>() + 2;
    for (i, item) in c.items.iter().enumerate() {
        let mut comment = None;
        let before = |lines: &mut Vec<U>, base: &NodeBase| {
            if base.space_before {
                lines.push(U::new());
            }
            add_comment_before(ctx, lines, base.comment_before(), false);
        };
        if let Some(base) = item.base() {
            before(&mut lines, base);
            comment = base.comment();
        } else if let Some(pair) = item.as_pair() {
            let ik = pair.key.base();
            if let Some(ik) = ik {
                before(&mut lines, ik);
                req_newline |= ik.comment().is_some();
            }
            if let Some(iv) = pair.value.base() {
                comment = iv.comment();
                req_newline |= iv.comment_before().is_some();
            } else if pair.value.is_nullish() {
                comment = ik.and_then(NodeBase::comment);
            }
        }
        req_newline |= comment.is_some();
        let mut comment_done = false;
        let mut str = stringify(item, &mut item_ctx, Some(&mut comment_done), None)?;
        req_newline |= lines.len() > lines_at_value || str.contains(&NL);
        if i < c.items.len() - 1 {
            str.add(",");
        } else if ctx.options.trailing_comma {
            if line_width > 0 {
                req_newline |= width(&lines) + str.len() as i64 + 2 > line_width;
            }
            if req_newline {
                str.add(",");
            }
        }
        if let Some(comment) = comment.filter(|_| !comment_done) {
            add_line_comment(&mut str, item_indent, comment);
        }
        lines.push(str);
        lines_at_value = lines.len();
    }
    let (start, end) = if c.is_map() { ("{", "}") } else { ("[", "]") };
    let mut str = u(start);
    if !lines.is_empty() {
        if !req_newline {
            req_newline = line_width > 0 && width(&lines) > line_width;
        }
        if req_newline {
            for line in &lines {
                str.push(NL);
                if !line.is_empty() {
                    str.spaces(ctx.indent_step + ctx.indent);
                    str.add_u(line);
                }
            }
            str.push(NL);
            str.spaces(ctx.indent);
        } else {
            let padding = if ctx.options.flow_collection_padding { " " } else { "" };
            str.add(padding);
            str.add_u(&lines.join(&SP));
            str.add(padding);
        }
    }
    str.add(end);
    Ok(str)
}

fn stringify_pair(pair: &Pair, ctx: &Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    let Pair { key, value } = pair;
    let (all_null_values, indent, options) = (ctx.all_null_values, ctx.indent, ctx.options);
    let simple_keys = options.simple_keys;
    let mut key_comment = key.base().and_then(NodeBase::comment);
    let key_is_object = |v: &Value| v.is_object_type() || v.is_null();
    if simple_keys {
        if key_comment.is_some() {
            return Err(Error::new("With simple keys, key nodes cannot have comments"));
        }
        if matches!(key, Node::Collection(_)) || matches!(key, Node::Value(v) if key_is_object(v)) {
            return Err(Error::new("With simple keys, collection cannot be used as a key value"));
        }
    }
    let null_value = value.is_nullish();
    let mut explicit_key = !simple_keys
        && match key {
            Node::Value(v) => !v.is_truthy() || v.is_object_type(),
            Node::Scalar(s) => matches!(s.r#type, Some(ScalarType::BlockFolded | ScalarType::BlockLiteral)),
            Node::Collection(_) => true,
            Node::Alias(_) | Node::Pair(_) => true,
        }
        || (!simple_keys && key_comment.is_some() && null_value && !ctx.flow());
    let mut ctx = Ctx {
        all_null_values: false,
        implicit_key: !explicit_key && (simple_keys || !all_null_values),
        indent: indent + ctx.indent_step,
        ..ctx.clone()
    };
    let mut key_comment_done = false;
    let mut chomp_keep = false;
    let mut str = stringify(key, &mut ctx, Some(&mut key_comment_done), Some(&mut chomp_keep))?;
    if !explicit_key && !ctx.flow() && str.len() > 1024 {
        if simple_keys {
            return Err(Error::new("With simple keys, single line scalar must not span more than 1024 characters"));
        }
        explicit_key = true;
    }
    let prefixed = |str: &U| {
        let mut out = u("? ");
        out.add_u(str);
        out
    };
    if ctx.flow() {
        if all_null_values || null_value {
            if key_comment_done {
                call(on_comment);
            }
            return Ok(if str.is_empty() {
                u("?")
            } else if explicit_key {
                prefixed(&str)
            } else {
                str
            });
        }
    } else if (all_null_values && !simple_keys) || (null_value && explicit_key) {
        str = prefixed(&str);
        match key_comment.filter(|_| !key_comment_done) {
            Some(comment) => add_line_comment(&mut str, ctx.indent, comment),
            None if chomp_keep => call(on_chomp_keep),
            None => {}
        }
        return Ok(str);
    }
    if key_comment_done {
        key_comment = None;
    }
    if explicit_key {
        if let Some(comment) = key_comment {
            add_line_comment(&mut str, ctx.indent, comment);
        }
        str = prefixed(&str);
        str.push(NL);
        str.spaces(indent);
        str.add(":");
    } else {
        str.add(":");
        if let Some(comment) = key_comment {
            add_line_comment(&mut str, ctx.indent, comment);
        }
    }
    let created;
    let mut value = value;
    let (mut vsb, mut vcb, mut value_comment) = (false, None, None);
    if let Some(base) = value.base() {
        vsb = base.space_before;
        vcb = base.comment_before();
        value_comment = base.comment();
    } else if let Node::Value(v) = value
        && v.is_object_type()
    {
        created = wrap(v, &ctx)?.0;
        value = &created;
    }
    ctx.implicit_key = false;
    // `doc.createNode` can also make a scalar (a date), which is indented as one.
    if !explicit_key && key_comment.is_none() && matches!(value, Node::Scalar(_)) {
        ctx.indent_at_start = Some(str.len() as i64 + 1);
    }
    chomp_keep = false;
    if !options.indent_seq
        && ctx.indent_step >= 2
        && !ctx.flow()
        && !explicit_key
        && let Node::Collection(c) = value
        && c.is_seq()
        && c.flow != Some(true)
        && truthy(&c.base.tag).is_none()
        && c.base.anchor().is_none()
    {
        // If indentSeq === false, consider '- ' as part of indentation where possible
        ctx.indent -= 2;
    }
    let mut value_comment_done = false;
    let value_str = stringify(value, &mut ctx, Some(&mut value_comment_done), Some(&mut chomp_keep))?;
    let mut ws = u(" ");
    if key_comment.is_some() || vsb || vcb.is_some() {
        ws = if vsb { vec![NL] } else { U::new() };
        if let Some(vcb) = vcb {
            ws.push(NL);
            ws.add_u(&indent_comment(stringify_comment(vcb), ctx.indent));
        }
        if value_str.is_empty() && !ctx.flow() {
            if ws == [NL] && value_comment.is_some() {
                ws.push(NL);
            }
        } else {
            ws.push(NL);
            ws.spaces(ctx.indent);
        }
    } else if let (false, Node::Collection(c)) = (explicit_key, value) {
        let vs0 = at(&value_str, 0);
        let nl0 = index_of(&value_str, NL, 0);
        let has_newline = nl0 != -1;
        let flow = ctx.in_flow.or(c.flow).unwrap_or(c.items.is_empty());
        if has_newline || !flow {
            let mut has_props_line = false;
            if has_newline && matches!(vs0, '&' | '!') {
                let mut sp0 = index_of(&value_str, SP, 0);
                if vs0 == '&' && sp0 != -1 && sp0 < nl0 && at(&value_str, sp0 + 1) == '!' {
                    sp0 = index_of(&value_str, SP, sp0 + 1);
                }
                if sp0 == -1 || nl0 < sp0 {
                    has_props_line = true;
                }
            }
            if !has_props_line {
                ws = vec![NL];
                ws.spaces(ctx.indent);
            }
        }
    } else if value_str.is_empty() || value_str[0] == NL {
        ws = U::new();
    }
    str.add_u(&ws);
    str.add_u(&value_str);
    if ctx.flow() {
        if value_comment_done {
            call(on_comment);
        }
    } else if let Some(comment) = value_comment.filter(|_| !value_comment_done) {
        add_line_comment(&mut str, ctx.indent, comment);
    } else if chomp_keep {
        call(on_chomp_keep);
    }
    Ok(str)
}

// --- strings ---

struct StrItem<'s> {
    comment: Option<&'s str>,
    ty: Option<ScalarType>,
    value: U,
}
impl<'s> StrItem<'s> {
    fn scalar(s: &'s Scalar) -> Self {
        StrItem { comment: s.base.comment(), ty: s.r#type, value: u(&js::to_js_string(&s.value)) }
    }
}

/// `/^(%|---|\.\.\.)/m`. Also checks for lines starting with %, as parsing the output as YAML 1.1 will presume that's
/// starting a new document.
fn contains_document_marker(s: &[u16]) -> bool {
    (0..s.len()).any(|i| {
        (i == 0 || is_lt(s[i - 1])) && {
            let rest = &s[i..];
            starts_with(rest, "%") || starts_with(rest, "---") || starts_with(rest, "...")
        }
    })
}
fn line_length_over_limit(s: &[u16], line_width: i64, indent: usize) -> bool {
    if line_width <= 0 {
        return false;
    }
    let limit = line_width - indent as i64;
    let len = s.len() as i64;
    if len <= limit {
        return false;
    }
    let mut start = 0;
    for (i, &c) in s.iter().enumerate() {
        let i = i as i64;
        if c == NL {
            if i - start > limit {
                return true;
            }
            start = i + 1;
            if len - start <= limit {
                return false;
            }
        }
    }
    true
}
fn text_indent(value: &[u16], ctx: &Ctx<'_>) -> usize {
    if ctx.indent > 0 {
        ctx.indent
    } else if contains_document_marker(value) {
        2
    } else {
        0
    }
}

fn double_quoted_string(value: &[u16], ctx: &Ctx<'_>) -> U {
    let json = js::json_quote(value);
    if ctx.options.double_quoted_as_json {
        return json;
    }
    let indent = text_indent(value, ctx);
    let len = json.len() as i64;
    let mut str = U::with_capacity(json.len());
    let mut start = 0;
    let mut i = 0;
    while i < len {
        let mut ch = at(&json, i);
        if ch == ' ' && at(&json, i + 1) == '\\' && at(&json, i + 2) == 'n' {
            // space before newline needs to be escaped to not be folded
            str.add_u(slice(&json, start, i));
            str.add("\\ ");
            i += 1;
            start = i;
            ch = '\\';
        }
        if ch == '\\' {
            match at(&json, i + 1) {
                'u' => {
                    str.add_u(slice(&json, start, i));
                    let code = js::s(substr(&json, i + 2, 4));
                    match code.as_str() {
                        "0000" => str.add("\\0"),
                        "0007" => str.add("\\a"),
                        "000b" => str.add("\\v"),
                        "001b" => str.add("\\e"),
                        _ => match code.strip_prefix("00") {
                            Some(code) => {
                                str.add("\\x");
                                str.add(code);
                            }
                            None => str.add_u(substr(&json, i, 6)),
                        },
                    }
                    i += 5;
                    start = i + 1;
                }
                'n' => {
                    if ctx.implicit_key || at(&json, i + 2) == '"' || len < ctx.options.double_quoted_min_multi_line_length {
                        i += 1;
                    } else {
                        // folding will eat first newline
                        str.add_u(slice(&json, start, i));
                        str.add("\n\n");
                        while at(&json, i + 2) == '\\' && at(&json, i + 3) == 'n' && at(&json, i + 4) != '"' {
                            str.push(NL);
                            i += 2;
                        }
                        str.spaces(indent);
                        // space after newline needs to be escaped to not be folded
                        if at(&json, i + 2) == ' ' {
                            str.add("\\");
                        }
                        i += 1;
                        start = i + 1;
                    }
                }
                _ => i += 1,
            }
        }
        i += 1;
    }
    let str = if start != 0 {
        str.add_u(slice(&json, start, len));
        str
    } else {
        json
    };
    if ctx.implicit_key { str } else { fold_flow_lines(str, indent, Mode::Quoted, &ctx.fold(ctx.indent_at_start)).0 }
}
fn is_blank(c: u16) -> bool {
    c == SP || c == TAB
}
fn single_quoted_string(value: &[u16], ctx: &Ctx<'_>) -> U {
    // single quoted string can't have leading or trailing whitespace around newline
    let blank_at_newline = || value.windows(2).any(|w| (is_blank(w[0]) && w[1] == NL) || (w[0] == NL && is_blank(w[1])));
    if ctx.options.single_quote == Some(false) || (ctx.implicit_key && value.contains(&NL)) || blank_at_newline() {
        return double_quoted_string(value, ctx);
    }
    let indent = text_indent(value, ctx);
    let quote = u16::from(b'\'');
    let mut res = vec![quote];
    for &c in &pad_newline_runs(value, "", "\n", indent) {
        res.push(c);
        if c == quote {
            res.push(c);
        }
    }
    res.push(quote);
    if ctx.implicit_key { res } else { fold_flow_lines(res, indent, Mode::Flow, &ctx.fold(ctx.indent_at_start)).0 }
}
fn quoted_string(value: &[u16], ctx: &Ctx<'_>) -> U {
    let has = |c: u8| value.contains(&u16::from(c));
    let single = match ctx.options.single_quote {
        Some(false) => false,
        prefer => match (has(b'"'), has(b'\'')) {
            (true, false) => true,
            (false, true) => false,
            _ => prefer == Some(true),
        },
    };
    if single { single_quoted_string(value, ctx) } else { double_quoted_string(value, ctx) }
}

/// `value.replace(/\n+/g, "\n$&").replace(/(?:^|\n)([\t ].*)(?:([\n\t ]*)\n(?![\n\t ]))?/g, "$1$2").replace(/\n+/g, "$&" + indent)`:
/// more-indented lines aren't folded.
fn fold_value(value: &[u16], indent: usize) -> U {
    let v = pad_newline_runs(value, "\n", "", 0);
    let mut out = U::with_capacity(v.len());
    let mut i = 0;
    while i < v.len() {
        let text = if i == 0 && is_blank(v[0]) {
            0
        } else if v[i] == NL && v.get(i + 1).is_some_and(|&c| is_blank(c)) {
            i + 1
        } else {
            out.push(v[i]);
            i += 1;
            continue;
        };
        let end = v[text..].iter().position(|&c| is_lt(c)).map_or(v.len(), |n| text + n);
        out.add_u(&v[text..end]);
        // the next empty lines only at the end of the indent
        let run = v[end..].iter().take_while(|&&c| c == NL || is_blank(c)).count();
        i = end;
        if run > 0 && v[end + run - 1] == NL {
            out.add_u(&v[end..end + run - 1]);
            i = end + run;
        }
    }
    pad_newline_runs(&out, "", "", indent)
}
fn block_string(item: &StrItem<'_>, ctx: &Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> U {
    let options = ctx.options;
    let mut value = &item.value[..];
    // 1. Block can't end in whitespace unless the last line is non-empty.
    // 2. Strings consisting of only whitespace are best rendered explicitly.
    let trailing_blank = value.iter().rev().take_while(|&&c| is_blank(c)).count();
    if options.block_quote == BlockQuote::False || (trailing_blank > 0 && trailing_blank < value.len() && value[value.len() - trailing_blank - 1] == NL) {
        return quoted_string(value, ctx);
    }
    let indent = if ctx.indent > 0 {
        ctx.indent
    } else if ctx.force_block_indent || contains_document_marker(value) {
        2
    } else {
        0
    };
    let literal = match options.block_quote {
        BlockQuote::Literal => true,
        BlockQuote::Folded => false,
        _ => match item.ty {
            Some(ScalarType::BlockFolded) => false,
            Some(ScalarType::BlockLiteral) => true,
            _ => !line_length_over_limit(value, options.line_width, indent),
        },
    };
    if value.is_empty() {
        return u(if literal { "|\n" } else { ">\n" });
    }
    // determine chomping from whitespace at value end
    let end_start = value.iter().rposition(|&c| !(c == NL || is_blank(c))).map_or(0, |i| i + 1);
    let mut end = &value[end_start..];
    let end_nl_pos = index_of(end, NL, 0);
    let chomp = if end_nl_pos == -1 {
        "-" // strip
    } else if end_start == 0 || end_nl_pos != end.len() as i64 - 1 {
        call(on_chomp_keep);
        "+" // keep
    } else {
        "" // clip
    };
    value = &value[..end_start];
    if end.last() == Some(&NL) {
        end = &end[..end.len() - 1];
    }
    // the indent goes after each run of newlines that something follows
    let mut end_str = U::new();
    for (i, &c) in end.iter().enumerate() {
        end_str.push(c);
        if c == NL && end.get(i + 1).is_some_and(|&c| c != NL) {
            end_str.spaces(indent);
        }
    }
    // determine indent indicator from whitespace at value start
    let start_end = value.iter().position(|&c| c != SP && c != NL).unwrap_or(value.len());
    let start_with_space = value[..start_end].contains(&SP);
    let start_len = value[..start_end].iter().rposition(|&c| c == NL).map_or(0, |i| i + 1);
    let start = pad_newline_runs(&value[..start_len], "", "", indent);
    value = &value[start_len..];
    // Leading | or > is added later
    let mut header = U::new();
    if start_with_space {
        header.add(if indent > 0 { "2" } else { "1" }); // root is at -1
    }
    header.add(chomp);
    if let Some(comment) = item.comment {
        // comment.replace(/ ?[\r\n]+/g, " ")
        let mut line = String::new();
        let mut chars = comment.chars().peekable();
        while let Some(c) = chars.next() {
            let breaks = |c: Option<&char>| matches!(c, Some('\r' | '\n'));
            if breaks(Some(&c)) || (c == ' ' && breaks(chars.peek())) {
                while breaks(chars.peek()) {
                    chars.next();
                }
                line.push(' ');
            } else {
                line.push(c);
            }
        }
        header.push(SP);
        header.add_u(&stringify_comment(&line));
        call(on_comment);
    }
    let assemble = |indicator: &str, body: &[&[u16]]| {
        let mut out = u(indicator);
        out.add_u(&header);
        out.push(NL);
        out.spaces(indent);
        body.iter().for_each(|part| out.add_u(part));
        out
    };
    if !literal {
        let mut text = start.clone();
        text.add_u(&fold_value(value, indent));
        text.add_u(&end_str);
        let (body, overflow) = fold_flow_lines(text, indent, Mode::Block, &ctx.fold(Some(ctx.indent as i64)));
        let falls_back = options.block_quote != BlockQuote::Folded && item.ty != Some(ScalarType::BlockFolded);
        if !(overflow && falls_back) {
            return assemble(">", &[&body]);
        }
    }
    let value = pad_newline_runs(value, "", "", indent);
    assemble("|", &[&start, &value, &end_str])
}

/// What a plain scalar cannot be:
/// `/^[\n\t ,[\]{}#&*!|>'"%@`]|^[?-]$|^[?-][ \t]|[\n:][ \t]|[ \t]\n|[\n\t ]#|[\n\t :]$/`
fn needs_quotes(v: &[u16]) -> bool {
    let c = |i: i64| at(v, i);
    let last = v.len() as i64 - 1;
    matches!(c(0), '\n' | '\t' | ' ' | ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%' | '@' | '`')
        || (matches!(c(0), '?' | '-') && matches!(c(1), UNDEF | ' ' | '\t'))
        || matches!(c(last), '\n' | '\t' | ' ' | ':')
        || (0..last).any(|i| {
            matches!(
                (c(i), c(i + 1)),
                ('\n' | ':', ' ' | '\t') | (' ' | '\t', '\n') | ('\n' | '\t' | ' ', '#')
            )
        })
}
fn plain_string(item: &StrItem<'_>, ctx: &mut Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> U {
    let value = &item.value[..];
    let has_newline = value.contains(&NL);
    let (implicit_key, in_flow) = (ctx.implicit_key, ctx.flow());
    if (implicit_key && has_newline) || (in_flow && value.iter().any(|&c| matches!(c, 0x5b | 0x5d | 0x7b | 0x7d | 0x2c))) {
        return quoted_string(value, ctx);
    }
    if needs_quotes(value) {
        return if implicit_key || in_flow || !has_newline { quoted_string(value, ctx) } else { block_string(item, ctx, on_comment, on_chomp_keep) };
    }
    if !implicit_key && !in_flow && item.ty != Some(ScalarType::Plain) && has_newline {
        // Where allowed & type not set explicitly, prefer block style for multiline strings
        return block_string(item, ctx, on_comment, on_chomp_keep);
    }
    if contains_document_marker(value) {
        if ctx.indent == 0 {
            ctx.force_block_indent = true;
            return block_string(item, ctx, on_comment, on_chomp_keep);
        } else if implicit_key && ctx.indent == ctx.indent_step {
            return quoted_string(value, ctx);
        }
    }
    let str = pad_newline_runs(value, "", "\n", ctx.indent);
    // Verify that output will be parsed as a string, as e.g. plain numbers and booleans get parsed with those types
    // in v1.2 (e.g. '42', 'true' & '0.9e-3'), and others in v1.1.
    if ctx.actual_string {
        let text = js::s(&str);
        let test = |tag: &Arc<Tag>| tag.is_default() && tag.tag != STR_TAG && tag.tests(&text);
        let schema = &ctx.doc.schema;
        if schema.tags.iter().any(test) || schema.compat.iter().flatten().any(test) {
            return quoted_string(value, ctx);
        }
    }
    if implicit_key { str } else { fold_flow_lines(str, ctx.indent, Mode::Flow, &ctx.fold(ctx.indent_at_start)).0 }
}
fn stringify_string(item: &StrItem<'_>, ctx: &mut Ctx<'_>, on_comment: Call<'_>, on_chomp_keep: Call<'_>) -> Result<U> {
    let mut ty = item.ty;
    // force double quotes on control characters
    if item.value.iter().any(|&c| matches!(c, 0..=8 | 0x0b..=0x1f | 0x7f..=0x9f)) {
        ty = Some(ScalarType::QuoteDouble);
    }
    let ty = ty.unwrap_or_else(|| ctx.options.default_key_type.filter(|_| ctx.implicit_key).unwrap_or(ctx.options.default_string_type));
    Ok(match ty {
        ScalarType::BlockFolded | ScalarType::BlockLiteral => {
            if ctx.implicit_key || ctx.flow() {
                quoted_string(&item.value, ctx) // blocks are not valid inside flow containers
            } else {
                block_string(item, ctx, on_comment, on_chomp_keep)
            }
        }
        ScalarType::QuoteDouble => double_quoted_string(&item.value, ctx),
        ScalarType::QuoteSingle => single_quoted_string(&item.value, ctx),
        ScalarType::Plain => plain_string(item, ctx, on_comment, on_chomp_keep),
    })
}
