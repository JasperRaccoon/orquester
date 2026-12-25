//! Schemas and tags: `core`, `json`, `failsafe`, `yaml-1.1`, and custom scalar tags.
use crate::date;
use crate::js;
use crate::node::Scalar;
use crate::options::{Compat, CustomTags, Options, SortMapEntries};
use crate::value::Value;
use rt_core::{Error, Result};
use std::fmt;
use std::sync::{Arc, LazyLock};

pub(crate) const PREFIX: &str = "tag:yaml.org,2002:";
pub(crate) const MAP_TAG: &str = "tag:yaml.org,2002:map";
pub(crate) const SEQ_TAG: &str = "tag:yaml.org,2002:seq";
pub(crate) const STR_TAG: &str = "tag:yaml.org,2002:str";
pub(crate) const FLOAT_TAG: &str = "tag:yaml.org,2002:float";
pub(crate) const SET_TAG: &str = "tag:yaml.org,2002:set";
pub(crate) const OMAP_TAG: &str = "tag:yaml.org,2002:omap";
pub(crate) const PAIRS_TAG: &str = "tag:yaml.org,2002:pairs";
pub(crate) const MERGE_TAG: &str = "tag:yaml.org,2002:merge";

/// `tag.default`: whether plain scalars resolve to the tag without naming it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TagDefault {
    #[default]
    False,
    True,
    /// `"key"`: only for mapping keys.
    Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coll {
    Map,
    Seq,
}
impl Coll {
    pub fn as_str(self) -> &'static str {
        match self {
            Coll::Map => "map",
            Coll::Seq => "seq",
        }
    }
}

/// `tag.identify`.
pub type Identify = Arc<dyn Fn(&Value) -> bool + Send + Sync>;
/// `tag.test.test`.
pub type Test = Arc<dyn Fn(&str) -> bool + Send + Sync>;
/// `tag.resolve(source, onError)`; an `Err` is a `TAG_RESOLVE_FAILED` too.
pub type Resolve = Arc<dyn Fn(&str, &mut dyn FnMut(String)) -> Result<Value> + Send + Sync>;
/// `tag.stringify(scalar)`.
pub type Stringify = Arc<dyn Fn(&Scalar) -> String + Send + Sync>;

/// A `ScalarTag`: build a custom one with `Tag { default, identify, test, resolve, ..Tag::new("tag:…") }`.
#[derive(Clone)]
pub struct Tag {
    /// The full tag URI.
    pub tag: String,
    pub default: TagDefault,
    /// Tells apart tags of the same URI (`HEX`, `EXP`, …).
    pub format: Option<&'static str>,
    pub identify: Option<Identify>,
    pub test: Option<Test>,
    pub resolve: Option<Resolve>,
    /// Without it the value's `String(value)` is written as a string.
    pub stringify: Option<Stringify>,
    #[doc(hidden)]
    pub kind: Kind,
    /// A known tag added by the document: `test: undefined`.
    #[doc(hidden)]
    pub untested: bool,
}

/// Which built-in tag; public only so that `..Tag::new(…)` works.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Custom,
    Map,
    Seq,
    Str,
    Null,
    Bool,
    IntOct,
    Int,
    IntHex,
    FloatNaN,
    FloatExp,
    Float,
    JsonStr,
    JsonNull,
    JsonBool,
    JsonInt,
    JsonFloat,
    JsonError,
    Binary,
    Merge,
    OMap,
    Pairs,
    Set,
    True11,
    False11,
    IntBin11,
    IntOct11,
    Int11,
    IntHex11,
    FloatExp11,
    Float11,
    IntTime,
    FloatTime,
    Timestamp,
}

impl Tag {
    /// A custom scalar tag without any behaviour yet.
    pub fn new(tag: impl Into<String>) -> Self {
        Tag { tag: tag.into(), default: TagDefault::False, format: None, identify: None, test: None, resolve: None, stringify: None, kind: Kind::Custom, untested: false }
    }
    fn builtin(kind: Kind) -> Self {
        use Kind::*;
        let (name, default, format) = match kind {
            Map => ("map", true, None),
            Seq => ("seq", true, None),
            Str | JsonStr => ("str", true, None),
            Null | JsonNull => ("null", true, None),
            Bool | JsonBool | True11 | False11 => ("bool", true, None),
            Int | JsonInt | Int11 => ("int", true, None),
            IntOct | IntOct11 => ("int", true, Some("OCT")),
            IntHex | IntHex11 => ("int", true, Some("HEX")),
            IntBin11 => ("int", true, Some("BIN")),
            IntTime => ("int", true, Some("TIME")),
            FloatNaN | Float | JsonFloat | Float11 => ("float", true, None),
            FloatExp | FloatExp11 => ("float", true, Some("EXP")),
            FloatTime => ("float", true, Some("TIME")),
            Timestamp => ("timestamp", true, None),
            Binary => ("binary", false, None),
            OMap => ("omap", false, None),
            Pairs => ("pairs", false, None),
            Set => ("set", false, None),
            Merge => ("merge", false, None),
            JsonError | Custom => ("", true, None),
        };
        Tag {
            tag: if kind == JsonError { String::new() } else { format!("{PREFIX}{name}") },
            default: if kind == Merge {
                TagDefault::Key
            } else if default {
                TagDefault::True
            } else {
                TagDefault::False
            },
            format,
            kind,
            ..Tag::new("")
        }
    }
    pub(crate) fn is_default(&self) -> bool {
        self.default != TagDefault::False
    }
    pub(crate) fn collection(&self) -> Option<Coll> {
        match self.kind {
            Kind::Map | Kind::Set => Some(Coll::Map),
            Kind::Seq | Kind::OMap | Kind::Pairs => Some(Coll::Seq),
            _ => None,
        }
    }
    /// `tag.identify?.(value)`.
    pub(crate) fn identifies(&self, v: &Value) -> bool {
        use Kind::*;
        let int = || matches!(v, Value::Number(n) if n.is_finite() && n.fract() == 0.0);
        match self.kind {
            Custom => self.identify.as_ref().is_some_and(|f| f(v)),
            Map | Seq | Pairs | JsonError => false,
            Str | JsonStr => matches!(v, Value::String(_)),
            Null | JsonNull => v.is_nullish(),
            Bool | JsonBool => matches!(v, Value::Bool(_)),
            True11 => matches!(v, Value::Bool(true)),
            False11 => matches!(v, Value::Bool(false)),
            IntOct | IntHex => int() && matches!(v, Value::Number(n) if *n >= 0.0),
            Int | JsonInt | IntBin11 | IntOct11 | Int11 | IntHex11 | IntTime => int(),
            FloatNaN | FloatExp | Float | JsonFloat | FloatExp11 | Float11 | FloatTime => matches!(v, Value::Number(_)),
            Binary => matches!(v, Value::Bytes(_)),
            Merge => matches!(v, Value::String(s) if s == "<<"),
            OMap => matches!(v, Value::Map(_)),
            Set => matches!(v, Value::Set(_)),
            Timestamp => matches!(v, Value::Date(_)),
        }
    }
    pub(crate) fn has_test(&self) -> bool {
        match self.kind {
            _ if self.untested => false,
            Kind::Custom => self.test.is_some(),
            Kind::Map | Kind::Seq | Kind::Str | Kind::JsonStr | Kind::Binary | Kind::OMap | Kind::Pairs | Kind::Set => false,
            _ => true,
        }
    }
    /// `tag.test?.test(str)`.
    pub(crate) fn tests(&self, s: &str) -> bool {
        use Kind::*;
        if !self.has_test() {
            return false;
        }
        match self.kind {
            Custom => self.test.as_ref().is_some_and(|f| f(s)),
            Null => is_null_source(s),
            Bool => is_bool_source(s),
            IntOct => s.strip_prefix("0o").is_some_and(|d| some_of(d, |b| matches!(b, b'0'..=b'7'))),
            Int => some_of(unsigned(s), |b| b.is_ascii_digit()),
            IntHex => s.strip_prefix("0x").is_some_and(|d| some_of(d, |b| b.is_ascii_hexdigit())),
            FloatNaN => is_non_finite(s),
            FloatExp => split_exp(unsigned(s)).is_some_and(|m| match m.split_once('.') {
                None => some_of(m, |b| b.is_ascii_digit()),
                Some((i, f)) => digits(i) && digits(f) && !(i.is_empty() && f.is_empty()),
            }),
            Float => unsigned(s).split_once('.').is_some_and(|(i, f)| digits(i) && digits(f) && !(i.is_empty() && f.is_empty())),
            JsonNull => s == "null",
            JsonBool => s == "true" || s == "false",
            JsonInt => is_json_int(s.strip_prefix('-').unwrap_or(s)),
            JsonFloat => {
                let t = s.strip_prefix('-').unwrap_or(s);
                let m = split_exp(t).unwrap_or(t);
                m.split_once('.').map_or(is_json_int(m), |(i, f)| is_json_int(i) && digits(f))
            }
            JsonError => true,
            Merge => s == "<<",
            True11 => is_true11(s),
            False11 => is_false11(s),
            IntBin11 => unsigned(s).strip_prefix("0b").is_some_and(|d| some_of(d, |b| matches!(b, b'0' | b'1' | b'_'))),
            IntOct11 => unsigned(s).strip_prefix('0').is_some_and(|d| some_of(d, |b| matches!(b, b'0'..=b'7' | b'_'))),
            Int11 => is_int11(unsigned(s)),
            IntHex11 => unsigned(s).strip_prefix("0x").is_some_and(|d| some_of(d, |b| b.is_ascii_hexdigit() || b == b'_')),
            FloatExp11 => split_exp(unsigned(s)).is_some_and(|m| match m.split_once('.') {
                None => m.is_empty() || is_int11(m),
                Some((i, f)) => (i.is_empty() || is_int11(i)) && digits_(f),
            }),
            Float11 => unsigned(s).split_once('.').is_some_and(|(i, f)| (i.is_empty() || is_int11(i)) && digits_(f)),
            IntTime => is_sexagesimal(unsigned(s)),
            FloatTime => unsigned(s).split_once('.').is_some_and(|(i, f)| is_sexagesimal(i) && digits_(f)),
            Timestamp => match_timestamp(s).is_some(),
            Map | Seq | Str | JsonStr | Binary | OMap | Pairs | Set => false,
        }
    }
    /// `tag.resolve(str, onError)` of a scalar tag.
    pub(crate) fn resolve_scalar(&self, s: &str, on_error: &mut dyn FnMut(String)) -> Result<Scalar> {
        use Kind::*;
        let strip = || s.replace('_', "");
        let value = match self.kind {
            Custom => match &self.resolve {
                Some(f) => f(s, on_error)?,
                None => return Err(Error::type_error("tag.resolve is not a function")),
            },
            Str | JsonStr => Value::from(s),
            Null | JsonNull => Value::Null,
            Bool => Value::Bool(s.starts_with(['t', 'T'])),
            JsonBool => Value::Bool(s == "true"),
            True11 => Value::Bool(true),
            False11 => Value::Bool(false),
            IntOct => Value::Number(js::parse_int(&s[2..], 8)),
            IntHex => Value::Number(js::parse_int(&s[2..], 16)),
            Int | JsonInt => Value::Number(js::parse_int(s, 10)),
            IntBin11 => Value::Number(int_resolve11(s, 2, 2)),
            IntOct11 => Value::Number(int_resolve11(s, 1, 8)),
            Int11 => Value::Number(int_resolve11(s, 0, 10)),
            IntHex11 => Value::Number(int_resolve11(s, 2, 16)),
            FloatNaN => Value::Number(if s.to_ascii_lowercase().ends_with("nan") {
                f64::NAN
            } else if s.starts_with('-') {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }),
            FloatExp | JsonFloat => Value::Number(js::parse_float(s)),
            FloatExp11 => Value::Number(js::parse_float(&strip())),
            Float => {
                let mut node = Scalar::new(Value::Number(js::parse_float(s)));
                if let Some((_, f)) = s.split_once('.')
                    && f.ends_with('0')
                {
                    node.min_fraction_digits = f.len();
                }
                return Ok(node);
            }
            Float11 => {
                let t = strip();
                let mut node = Scalar::new(Value::Number(js::parse_float(&t)));
                if let Some((_, f)) = t.split_once('.')
                    && f.ends_with('0')
                {
                    node.min_fraction_digits = f.len();
                }
                return Ok(node);
            }
            IntTime | FloatTime => Value::Number(parse_sexagesimal(s)),
            Timestamp => match match_timestamp(s) {
                Some(ms) => Value::date(ms),
                None => return Err(Error::new("!!timestamp expects a date, starting with yyyy-mm-dd")),
            },
            // Node reads the low byte of each UTF-16 unit.
            Binary => Value::Bytes(Arc::new(rt_js::base64::decode(s.encode_utf16().map(|c| c as u8).collect::<Vec<_>>()))),
            Merge => {
                let mut node = Scalar::new(Value::from("<<"));
                node.merge_key = true;
                return Ok(node);
            }
            JsonError => {
                on_error(format!("Unresolved plain scalar {}", js::json_quote_str(s)));
                Value::from(s)
            }
            Map | Seq | OMap | Pairs | Set => return Err(Error::type_error("tag.resolve is not a scalar resolver")),
        };
        Ok(Scalar::new(value))
    }
}
impl fmt::Debug for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Tag({}, {:?})", self.tag, self.kind)
    }
}

/// An item of a tag list: a tag object, or the name of a built-in one (`"timestamp"`, `"intHex"`, …).
#[derive(Clone, Debug)]
pub enum TagSpec {
    Name(String),
    Tag(Arc<Tag>),
}
impl TagSpec {
    /// `tag.tag` of a tag object, `None` for a name.
    pub fn tag(&self) -> Option<&str> {
        if let TagSpec::Tag(t) = self { Some(&t.tag) } else { None }
    }
}
impl From<Tag> for TagSpec {
    fn from(t: Tag) -> Self {
        TagSpec::Tag(Arc::new(t))
    }
}
impl From<&str> for TagSpec {
    fn from(name: &str) -> Self {
        TagSpec::Name(name.into())
    }
}

/// The tags a document resolves and writes with.
#[derive(Clone, Debug)]
pub struct Schema {
    /// `core`, `failsafe`, `json`, `yaml-1.1` or the custom name.
    pub name: String,
    pub tags: Vec<Arc<Tag>>,
    pub compat: Option<Vec<Arc<Tag>>>,
    pub(crate) known_tags: bool,
}

static BUILTIN: LazyLock<Vec<Arc<Tag>>> = LazyLock::new(|| {
    use Kind::*;
    [
        Map, Seq, Str, Null, Bool, IntOct, Int, IntHex, FloatNaN, FloatExp, Float, JsonStr, JsonNull, JsonBool, JsonInt, JsonFloat, JsonError, Binary, Merge,
        OMap, Pairs, Set, True11, False11, IntBin11, IntOct11, Int11, IntHex11, FloatExp11, Float11, IntTime, FloatTime, Timestamp,
    ]
    .into_iter()
    .map(|k| Arc::new(Tag::builtin(k)))
    .collect()
});
static STRING: LazyLock<Arc<Tag>> = LazyLock::new(|| builtin(Kind::Str));
static MAP: LazyLock<Arc<Tag>> = LazyLock::new(|| builtin(Kind::Map));
static SEQ: LazyLock<Arc<Tag>> = LazyLock::new(|| builtin(Kind::Seq));

fn builtin(kind: Kind) -> Arc<Tag> {
    BUILTIN.iter().find(|t| t.kind == kind).cloned().unwrap_or_else(|| Arc::new(Tag::builtin(kind)))
}
pub(crate) fn string_tag() -> &'static Arc<Tag> {
    &STRING
}
pub(crate) fn map_tag() -> &'static Arc<Tag> {
    &MAP
}
pub(crate) fn seq_tag() -> &'static Arc<Tag> {
    &SEQ
}

fn schema_tags(name: &str) -> Option<Vec<Arc<Tag>>> {
    use Kind::*;
    let kinds: &[Kind] = match name {
        "core" => &[Map, Seq, Str, Null, Bool, IntOct, Int, IntHex, FloatNaN, FloatExp, Float],
        "failsafe" => &[Map, Seq, Str],
        "json" => &[Map, Seq, JsonStr, JsonNull, JsonBool, JsonInt, JsonFloat, JsonError],
        "yaml11" | "yaml-1.1" => &[
            Map, Seq, Str, Null, True11, False11, IntBin11, IntOct11, Int11, IntHex11, FloatNaN, FloatExp11, Float11, Binary, Merge, OMap, Pairs, Set, IntTime,
            FloatTime, Timestamp,
        ],
        _ => return None,
    };
    Some(kinds.iter().map(|&k| builtin(k)).collect())
}

const TAGS_BY_NAME: [(&str, Kind); 18] = [
    ("binary", Kind::Binary),
    ("bool", Kind::Bool),
    ("float", Kind::Float),
    ("floatExp", Kind::FloatExp),
    ("floatNaN", Kind::FloatNaN),
    ("floatTime", Kind::FloatTime),
    ("int", Kind::Int),
    ("intHex", Kind::IntHex),
    ("intOct", Kind::IntOct),
    ("intTime", Kind::IntTime),
    ("map", Kind::Map),
    ("merge", Kind::Merge),
    ("null", Kind::Null),
    ("omap", Kind::OMap),
    ("pairs", Kind::Pairs),
    ("seq", Kind::Seq),
    ("set", Kind::Set),
    ("timestamp", Kind::Timestamp),
];

/// `schema.knownTags[tagName]` of a schema that resolves them.
pub(crate) fn core_known_tag(tag: &str) -> Option<Arc<Tag>> {
    [Kind::Binary, Kind::Merge, Kind::OMap, Kind::Pairs, Kind::Set, Kind::Timestamp].into_iter().map(builtin).find(|t| t.tag == tag)
}

fn get_tags(custom: Option<&CustomTags>, name: &str, merge: bool) -> Result<Vec<Arc<Tag>>> {
    let schema = schema_tags(name);
    let mut tags: Vec<TagSpec> = match (&schema, custom) {
        (Some(t), _) => t.iter().cloned().map(TagSpec::Tag).collect(),
        (None, Some(CustomTags::List(_))) => Vec::new(),
        (None, _) => {
            return Err(Error::new(format!(
                "Unknown schema \"{name}\"; use one of \"core\", \"failsafe\", \"json\", \"yaml-1.1\" or define customTags array"
            )));
        }
    };
    match custom {
        None => {}
        Some(CustomTags::List(list)) => tags.extend(list.iter().cloned()),
        Some(CustomTags::Map(f)) => tags = f(tags),
    }
    if merge {
        tags.push(TagSpec::Tag(builtin(Kind::Merge)));
    }
    let mut out: Vec<Arc<Tag>> = Vec::with_capacity(tags.len());
    for tag in tags {
        let tag = match tag {
            TagSpec::Tag(t) => t,
            TagSpec::Name(n) => match TAGS_BY_NAME.iter().find(|(k, _)| *k == n) {
                Some((_, kind)) => builtin(*kind),
                None => {
                    let keys = TAGS_BY_NAME.iter().map(|(k, _)| format!("\"{k}\"")).collect::<Vec<_>>().join(", ");
                    return Err(Error::new(format!("Unknown custom tag {}; use one of {keys}", js::json_quote_str(&n))));
                }
            },
        };
        if !out.iter().any(|t| Arc::ptr_eq(t, &tag)) {
            out.push(tag);
        }
    }
    Ok(out)
}

impl Schema {
    /// `new Schema(options)`, with the version's defaults.
    pub(crate) fn new(options: &Options, default_name: &str, default_known: bool) -> Result<Self> {
        let name = options.schema.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| default_name.into());
        Ok(Schema {
            compat: match &options.compat {
                None => None,
                Some(Compat::Schema(s)) if s.is_empty() => None,
                Some(Compat::Schema(s)) => Some(get_tags(None, s, false)?),
                Some(Compat::Tags(t)) => Some(get_tags(Some(&CustomTags::List(t.clone())), "compat", false)?),
            },
            tags: get_tags(options.custom_tags.as_ref(), &name, options.merge)?,
            known_tags: options.resolve_known_tags.unwrap_or(default_known),
            name,
        })
    }
    pub(crate) fn known_tag(&self, tag: &str) -> Option<Arc<Tag>> {
        if self.known_tags { core_known_tag(tag) } else { None }
    }
}

// The `test` patterns.

fn unsigned(s: &str) -> &str {
    s.strip_prefix(['-', '+']).unwrap_or(s)
}
fn some_of(s: &str, f: impl Fn(u8) -> bool) -> bool {
    !s.is_empty() && s.bytes().all(f)
}
fn digits(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit())
}
fn digits_(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit() || b == b'_')
}
/// The mantissa when `s` ends in `[eE][-+]?[0-9]+`.
fn split_exp(s: &str) -> Option<&str> {
    let i = s.find(['e', 'E'])?;
    some_of(unsigned(&s[i + 1..]), |b| b.is_ascii_digit()).then(|| &s[..i])
}
fn is_int11(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_digit()) && digits_(s)
}
fn is_json_int(s: &str) -> bool {
    s == "0" || (some_of(s, |b| b.is_ascii_digit()) && !s.starts_with('0'))
}
pub(crate) fn is_null_source(s: &str) -> bool {
    matches!(s, "" | "~" | "null" | "Null" | "NULL")
}
pub(crate) fn is_bool_source(s: &str) -> bool {
    matches!(s, "true" | "True" | "TRUE" | "false" | "False" | "FALSE")
}
pub(crate) fn is_true11(s: &str) -> bool {
    matches!(s, "Y" | "y" | "yes" | "Yes" | "YES" | "true" | "True" | "TRUE" | "on" | "On" | "ON")
}
pub(crate) fn is_false11(s: &str) -> bool {
    matches!(s, "N" | "n" | "no" | "No" | "NO" | "false" | "False" | "FALSE" | "off" | "Off" | "OFF")
}
fn is_non_finite(s: &str) -> bool {
    matches!(unsigned(s), ".inf" | ".Inf" | ".INF") || matches!(s, ".nan" | ".NaN" | ".NAN")
}
/// `[0-9][0-9_]*(?::[0-5]?[0-9])+`
fn is_sexagesimal(s: &str) -> bool {
    let mut parts = s.split(':');
    parts.next().is_some_and(is_int11)
        && s.contains(':')
        && parts.all(|p| match p.as_bytes() {
            [d] => d.is_ascii_digit(),
            [t, d] => matches!(t, b'0'..=b'5') && d.is_ascii_digit(),
            _ => false,
        })
}

fn int_resolve11(s: &str, mut offset: usize, radix: u32) -> f64 {
    let neg = s.starts_with('-');
    if neg || s.starts_with('+') {
        offset += 1;
    }
    let n = js::parse_int(&s[offset..].replace('_', ""), radix);
    if neg { -n } else { n }
}
fn parse_sexagesimal(s: &str) -> f64 {
    let res = unsigned(s).replace('_', "").split(':').fold(0.0, |res, p| res * 60.0 + js::string_to_number(p));
    if s.starts_with('-') { -res } else { res }
}

/// The `!!timestamp` pattern and its value.
fn match_timestamp(s: &str) -> Option<f64> {
    fn num(s: &mut &str, min: usize, max: usize) -> Option<i64> {
        let n = s.bytes().take(max).take_while(u8::is_ascii_digit).count();
        if n < min {
            return None;
        }
        let v = s[..n].parse().ok()?;
        *s = &s[n..];
        Some(v)
    }
    let mut r = s;
    let year = num(&mut r, 4, 4)?;
    r = r.strip_prefix('-')?;
    let month = num(&mut r, 1, 2)?;
    r = r.strip_prefix('-')?;
    let day = num(&mut r, 1, 2)?;
    if r.is_empty() {
        return Some(date::utc(year, month - 1, day, 0, 0, 0, 0));
    }
    r = match r.strip_prefix(['t', 'T']) {
        Some(r) => r,
        None => {
            let t = r.trim_start_matches([' ', '\t']);
            if t.len() == r.len() {
                return None;
            }
            t
        }
    };
    let hour = num(&mut r, 1, 2)?;
    r = r.strip_prefix(':')?;
    let minute = num(&mut r, 1, 2)?;
    r = r.strip_prefix(':')?;
    let second = num(&mut r, 1, 2)?;
    let mut ms = 0;
    if let Some(f) = r.strip_prefix('.') {
        let n = f.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return None;
        }
        ms = format!("{}00", &f[..n])[..3].parse().ok()?;
        r = &f[n..];
    }
    let mut out = date::utc(year, month - 1, day, hour, minute, second, ms);
    if r.is_empty() {
        return Some(out);
    }
    let tz = r.trim_start_matches([' ', '\t']);
    if tz == "Z" {
        return Some(out);
    }
    let t = tz.strip_prefix(['-', '+'])?;
    let (h, m) = t.split_once(':').map_or((t, None), |(h, m)| (h, Some(m)));
    let hour_ok = match h.as_bytes() {
        [d] => d.is_ascii_digit(),
        [a, d] => matches!(a, b'0'..=b'2') && d.is_ascii_digit(),
        _ => false,
    };
    if !hour_ok || m.is_some_and(|m| m.len() != 2 || !digits(m)) {
        return None;
    }
    let mut d = parse_sexagesimal(tz);
    if d.abs() < 30.0 {
        d *= 60.0;
    }
    out -= 60_000.0 * d;
    Some(date::time_clip(out))
}

pub(crate) fn sorts(options: &Options) -> bool {
    !matches!(options.sort_map_entries, SortMapEntries::No)
}
