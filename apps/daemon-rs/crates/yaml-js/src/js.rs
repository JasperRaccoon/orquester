//! JS string, number and object helpers over UTF-16 code units.
use crate::date;
use crate::value::{Object, Value};

/// Runs `f` with room on the stack: documents nest deeper than the main thread's stack allows.
pub fn grow<R>(f: impl FnOnce() -> R) -> R {
    stacker::maybe_grow(256 * 1024, 4 * 1024 * 1024, f)
}

/// A JS string under construction.
pub type U = Vec<u16>;

pub fn u(s: &str) -> U {
    s.encode_utf16().collect()
}
pub fn s(u: &[u16]) -> String {
    String::from_utf16_lossy(u)
}
pub trait PushStr {
    fn add(&mut self, s: &str);
    fn add_u(&mut self, s: &[u16]);
    fn spaces(&mut self, n: usize);
}
impl PushStr for U {
    fn add(&mut self, s: &str) {
        self.extend(s.encode_utf16());
    }
    fn add_u(&mut self, s: &[u16]) {
        self.extend_from_slice(s);
    }
    fn spaces(&mut self, n: usize) {
        self.resize(self.len() + n, SP);
    }
}

pub const SP: u16 = b' ' as u16;
pub const TAB: u16 = b'\t' as u16;
pub const NL: u16 = b'\n' as u16;
pub const CR: u16 = b'\r' as u16;

/// `str[i]` past the end.
pub const UNDEF: char = '\u{10FFFF}';
/// `str[i]` as a char for matching: [`UNDEF`] when out of range, some other non-BMP char for a surrogate.
pub fn at(s: &[u16], i: i64) -> char {
    match usize::try_from(i).ok().and_then(|i| s.get(i)) {
        None => UNDEF,
        Some(&c) => char::from_u32(u32::from(c)).unwrap_or('\u{10FFFE}'),
    }
}
/// `str.slice(a, b)`.
pub fn slice(s: &[u16], a: i64, b: i64) -> &[u16] {
    let len = s.len() as i64;
    let norm = |i: i64| if i < 0 { (len + i).max(0) } else { i.min(len) } as usize;
    let (a, b) = (norm(a), norm(b));
    if a < b { &s[a..b] } else { &[] }
}
/// `str.substring(a, b)`.
pub fn substring(s: &[u16], a: i64, b: i64) -> &[u16] {
    let clamp = |i: i64| i.clamp(0, s.len() as i64) as usize;
    let (a, b) = (clamp(a), clamp(b));
    &s[a.min(b)..a.max(b)]
}
/// `str.substr(a, n)`, `a` not negative.
pub fn substr(s: &[u16], a: i64, n: i64) -> &[u16] {
    if n <= 0 { &[] } else { slice(s, a.max(0), a.max(0).saturating_add(n)) }
}
/// `str.indexOf(ch, from)`.
pub fn index_of(s: &[u16], ch: u16, from: i64) -> i64 {
    let from = from.clamp(0, s.len() as i64) as usize;
    s[from..].iter().position(|&c| c == ch).map_or(-1, |i| (from + i) as i64)
}
/// `str.startsWith(prefix)` for ASCII.
pub fn starts_with(s: &[u16], prefix: &str) -> bool {
    s.len() >= prefix.len() && prefix.bytes().zip(s).all(|(p, &c)| u16::from(p) == c)
}
/// A line terminator of `^`, `$` and `.` in a regex.
pub fn is_lt(c: u16) -> bool {
    matches!(c, 10 | 13 | 0x2028 | 0x2029)
}
/// `s.replace(/\n+/g, …)`, writing `before`, the run, then `indent` spaces.
pub fn pad_newline_runs(s: &[u16], before: &str, after: &str, indent: usize) -> U {
    let mut out = U::with_capacity(s.len() + 16);
    let mut i = 0;
    while i < s.len() {
        if s[i] != NL {
            out.push(s[i]);
            i += 1;
            continue;
        }
        let end = i + s[i..].iter().take_while(|&&c| c == NL).count();
        out.add(before);
        out.add_u(&s[i..end]);
        out.add(after);
        out.spaces(indent);
        i = end;
    }
    out
}

/// `JSON.stringify(str)`.
pub fn json_quote(s: &[u16]) -> U {
    let mut out = U::with_capacity(s.len() + 2);
    out.push(b'"'.into());
    for (i, &c) in s.iter().enumerate() {
        match c {
            0x22 => out.add("\\\""),
            0x5c => out.add("\\\\"),
            0x08 => out.add("\\b"),
            0x09 => out.add("\\t"),
            0x0a => out.add("\\n"),
            0x0c => out.add("\\f"),
            0x0d => out.add("\\r"),
            0..0x20 => out.add(&format!("\\u{c:04x}")),
            0xd800..=0xdbff if !matches!(s.get(i + 1), Some(0xdc00..=0xdfff)) => out.add(&format!("\\u{c:04x}")),
            0xdc00..=0xdfff if i == 0 || !matches!(s[i - 1], 0xd800..=0xdbff) => out.add(&format!("\\u{c:04x}")),
            _ => out.push(c),
        }
    }
    out.push(b'"'.into());
    out
}
pub use rt_js::json::quote as json_quote_str;
pub use rt_js::num::{number as string_to_number, parse_float, parse_int, to_string as number_to_string, to_string_radix as to_radix};
pub use rt_js::str16::trim;

/// `n.toExponential()` of a finite number.
pub fn to_exponential(n: f64) -> String {
    let t = format!("{:e}", if n == 0.0 { 0.0 } else { n });
    match t.split_once('e') {
        Some((m, e)) if !e.starts_with('-') => format!("{m}e+{e}"),
        _ => t,
    }
}
/// `Number(v)`.
pub fn to_number(v: &Value) -> f64 {
    match v {
        Value::Undefined => f64::NAN,
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::Number(n) => *n,
        Value::Date(ms) => date::time_clip(**ms),
        _ => string_to_number(&to_js_string(v)),
    }
}
/// `String(v)`.
pub fn to_js_string(v: &Value) -> String {
    match v {
        Value::Undefined => "undefined".into(),
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number_to_string(*n),
        Value::String(s) => s.clone(),
        Value::Date(ms) => rt_js::date::Date::new(**ms).to_js_string(),
        Value::Bytes(b) => String::from_utf8_lossy(b).into_owned(),
        Value::Array(a) => a.iter().map(|v| if v.is_nullish() { String::new() } else { to_js_string(v) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Map(_) => "[object Map]".into(),
        Value::Set(_) => "[object Set]".into(),
    }
}
/// `JSON.stringify(v)` of a value that is not `undefined`.
pub fn json_stringify(v: &Value) -> String {
    rt_js::json::stringify(&v.to_json())
}

fn array_index(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 10 || !b.iter().all(u8::is_ascii_digit) || (b[0] == b'0' && b.len() > 1) {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n != u32::MAX)
}
/// `Object.entries(o)`: integer-like keys first, ascending.
pub fn ordered_entries(o: &Object) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = o.iter().collect();
    if entries.iter().any(|(k, _)| array_index(k).is_some()) {
        entries.sort_by_key(|(k, _)| array_index(k).map_or(u64::MAX, u64::from));
    }
    entries
}
/// Puts the keys in the order JS lists them.
pub fn order_keys(o: &mut Object) {
    if o.keys().any(|k| array_index(k).is_some()) {
        o.sort_by_cached_key(|k, _| array_index(k).map_or(u64::MAX, u64::from));
    }
}
