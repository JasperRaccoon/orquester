//! Request bodies: `fast-content-type-parse`, `secure-json-parse` and the choice of a content type parser.
use crate::errors::*;
use crate::request::{Body, Request};
use bytes::Bytes;
use indexmap::IndexMap;
use rt::stream::Readable;
use rt::{Error, LocalBoxFuture, Regex, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// A media type taken apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContentType {
    /// Lower case, without parameters; empty when the header is not a media type.
    pub kind: String,
    pub parameters: IndexMap<String, String>,
}
/// `safeParse(header)`: anything malformed is the empty type.
pub fn parse_content_type(header: &str) -> ContentType {
    let index = header.find(';');
    let kind = rt::str16::trim(&header[..index.unwrap_or(header.len())]);
    if !rt::re!(r"^[!#$%&'*+.^\w|~-]+\/[!#$%&'*+.^\w|~-]+$", "u").test(kind) {
        return ContentType::default();
    }
    let mut out = ContentType { kind: kind.to_lowercase(), parameters: IndexMap::new() };
    let Some(mut index) = index else { return out };
    let param = rt::re!(
        r#"; *([!#$%&'*+.^\w`|~-]+)=("(?:[\v\u0020\u0021\u0023-\u005b\u005d-\u007e\u0080-\u00ff]|\\[\v\u0020-\u00ff])*"|[!#$%&'*+.^\w`|~-]+) *"#,
        "gu"
    );
    while let Some(m) = param.exec_from(header, index) {
        if m.start() != index {
            return ContentType::default();
        }
        index = m.end();
        let mut value = m.str(2).to_string();
        if value.starts_with('"') {
            value = rt::re!(r"\\([\v\u0020-\u00ff])", "gu").replace(&value[1..value.len() - 1], "$1");
        }
        out.parameters.insert(m.str(1).to_lowercase(), value);
    }
    if index == header.len() { out } else { ContentType::default() }
}

/// `secureJson.parse(text)`: `JSON.parse`, refusing keys that would change a prototype.
pub fn secure_json_parse(text: &str) -> Result<Value> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value = rt::json::parse(text)?;
    let suspect = rt::re!(
        r#""(?:_|\\u005[Ff])(?:_|\\u005[Ff])(?:p|\\u0070)(?:r|\\u0072)(?:o|\\u006[Ff])(?:t|\\u0074)(?:o|\\u006[Ff])(?:_|\\u005[Ff])(?:_|\\u005[Ff])"\s*:"#
    )
    .test(text)
        || rt::re!(
            r#""(?:c|\\u0063)(?:o|\\u006[Ff])(?:n|\\u006[Ee])(?:s|\\u0073)(?:t|\\u0074)(?:r|\\u0072)(?:u|\\u0075)(?:c|\\u0063)(?:t|\\u0074)(?:o|\\u006[Ff])(?:r|\\u0072)"\s*:"#
        )
        .test(text);
    if suspect {
        refuse_forbidden(&value)?;
    }
    Ok(value)
}
fn refuse_forbidden(value: &Value) -> Result<()> {
    let mut next = std::collections::VecDeque::from([value]);
    while let Some(v) = next.pop_front() {
        match v {
            Value::Object(o) => {
                let constructor = o.get("constructor");
                if o.contains_key("__proto__") || constructor.is_some_and(|c| c.get("prototype").is_some()) {
                    return Err(Error::named("SyntaxError", "Object contains forbidden prototype property"));
                }
                if constructor.is_some_and(Value::is_null) {
                    return Err(Error::type_error("Cannot convert undefined or null to object"));
                }
                next.extend(o.values());
            }
            Value::Array(a) => next.extend(a),
            _ => {}
        }
    }
    Ok(())
}

/// What a parser is given: the text, the bytes, or the request's stream, as it was declared.
#[derive(Clone, Debug)]
pub enum RawBody {
    Text(String),
    Buffer(Bytes),
    Stream(Readable),
}
pub(crate) type ParserFn = Rc<dyn Fn(Request, RawBody) -> LocalBoxFuture<'static, Result<Body>>>;
/// `{ parseAs }`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ParseAs {
    /// Nothing is read: the parser gets the stream.
    #[default]
    Stream,
    /// The whole body as UTF-8 text.
    String,
    /// The whole body.
    Buffer,
}
pub(crate) struct Parser {
    pub parse_as: ParseAs,
    pub body_limit: i64,
    pub run: ParserFn,
    /// fastify's own, which may be replaced.
    builtin: bool,
}

/// A content type to parse: the type itself, `*` for any other, or a regular expression.
#[derive(Clone, Debug)]
pub enum Pattern {
    Type(String),
    Regex(Regex),
}
impl From<&str> for Pattern {
    fn from(s: &str) -> Self {
        Self::Type(s.into())
    }
}
impl From<String> for Pattern {
    fn from(s: String) -> Self {
        Self::Type(s)
    }
}
impl From<Regex> for Pattern {
    fn from(r: Regex) -> Self {
        Self::Regex(r)
    }
}
impl Pattern {
    /// `contentType.toString()`.
    fn key(&self) -> String {
        match self {
            Self::Type(t) if t == "*" => String::new(),
            Self::Type(t) => t.clone(),
            Self::Regex(r) => format!("/{}/{}", r.source(), r.flags()),
        }
    }
}

#[derive(Clone)]
struct ListItem {
    name: String,
    essence: bool,
    parsed: ContentType,
}
impl ListItem {
    fn new(name: &str) -> Self {
        let mut parsed = parse_content_type(name);
        let essence = !name.contains(';');
        if !essence && parsed.kind.is_empty() {
            let first = name.split(';').next().unwrap_or_default();
            parsed.kind = if first.is_empty() { name.into() } else { first.into() };
        }
        Self { name: name.into(), essence, parsed }
    }
    fn takes(&self, found: &ContentType) -> bool {
        if self.essence {
            return found.kind.contains(&self.name);
        }
        found.kind.contains(&self.parsed.kind) && self.parsed.parameters.iter().all(|(k, v)| found.parameters.get(k) == Some(v))
    }
}

/// `ContentTypeParser`: one per scope, copied from its parent's when the scope begins.
#[derive(Clone)]
pub(crate) struct Parsers {
    custom: IndexMap<String, Rc<Parser>>,
    list: Vec<ListItem>,
    regexes: Vec<Regex>,
}
/// Only a scope's own; contexts share it.
pub(crate) type SharedParsers = Rc<RefCell<Parsers>>;

/// `getDefaultJsonParser("error", "error")`.
pub(crate) fn json_body(text: &str) -> Result<Body> {
    if text.is_empty() {
        return Err(fst_err_ctp_empty_json_body());
    }
    secure_json_parse(text).map(Body::Json).map_err(|e| with_status(e, 400))
}
impl Parsers {
    pub fn new(body_limit: i64) -> Self {
        let text = |run: fn(String) -> Result<Body>| {
            let run: ParserFn = Rc::new(move |_, body| {
                let out = match body {
                    RawBody::Text(t) => run(t),
                    RawBody::Buffer(b) => run(rt::buffer::to_utf8(&b)),
                    RawBody::Stream(_) => run(String::new()),
                };
                Box::pin(async move { out })
            });
            Rc::new(Parser { parse_as: ParseAs::String, body_limit, run, builtin: true })
        };
        let custom = [("application/json".to_string(), text(|t| json_body(&t))), ("text/plain".to_string(), text(|t| Ok(Body::Text(t))))];
        Self { custom: custom.into(), list: vec![ListItem::new("application/json"), ListItem::new("text/plain")], regexes: vec![] }
    }
    pub fn add(&mut self, pattern: Pattern, parse_as: ParseAs, body_limit: i64, run: ParserFn) -> Result<()> {
        if matches!(&pattern, Pattern::Type(t) if t.is_empty()) {
            return Err(fst_err_ctp_empty_type());
        }
        let key = pattern.key();
        if self.custom.get(&key).is_some_and(|p| !p.builtin) {
            return Err(fst_err_ctp_already_present(if key.is_empty() { "*" } else { &key }));
        }
        match pattern {
            Pattern::Type(t) if t != "*" => self.list.insert(0, ListItem::new(&t)),
            Pattern::Type(_) => {}
            Pattern::Regex(r) => self.regexes.insert(0, r),
        }
        self.custom.insert(key, Rc::new(Parser { parse_as, body_limit, run, builtin: false }));
        Ok(())
    }
    pub fn has(&self, pattern: &Pattern) -> bool {
        self.custom.contains_key(&pattern.key())
    }
    pub fn remove(&mut self, pattern: &Pattern) {
        self.custom.shift_remove(&pattern.key());
        match pattern {
            Pattern::Type(t) => {
                if let Some(i) = self.list.iter().position(|l| l.name == *t) {
                    self.list.remove(i);
                }
            }
            Pattern::Regex(r) => {
                if let Some(i) = self.regexes.iter().position(|x| x.source() == r.source() && x.flags() == r.flags()) {
                    self.regexes.remove(i);
                }
            }
        }
    }
    pub fn remove_all(&mut self) {
        *self = Self { custom: IndexMap::new(), list: vec![], regexes: vec![] };
    }
    /// `getParser(contentType)`; an empty type is a body that says none.
    pub fn get(&self, content_type: &str) -> Option<Rc<Parser>> {
        if let Some(p) = self.custom.get(content_type) {
            return Some(p.clone());
        }
        let parsed = parse_content_type(content_type);
        let found = if parsed.kind.is_empty() {
            None
        } else {
            let listed = self.list.iter().find(|l| l.takes(&parsed)).map(|l| l.name.clone());
            listed.or_else(|| {
                let takes = |r: &&Regex| if r.source().contains(';') { r.test(content_type) } else { r.test(&parsed.kind) };
                self.regexes.iter().find(takes).map(|r| Pattern::Regex(r.clone()).key())
            })
        };
        self.custom.get(found.as_deref().unwrap_or("")).cloned()
    }
}
