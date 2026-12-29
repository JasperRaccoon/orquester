//! `JSON.parse` / `JSON.stringify`, and reading a loosely typed `Value` the way TypeScript does.
//!
//! A parsed number that is a whole number is held as an integer (`1.0`, `1e3`, and past 2^53 the rounded value
//! JS has), any other as `f64`. So `as_i64()` works on every whole number, and a struct field may be `i64`.
use rt_core::{Error, Result};
use serde::Serialize;
use serde::de::{self, DeserializeOwned, DeserializeSeed, IntoDeserializer, Visitor};
use serde::ser;
pub use serde_json::{Map, Number, Value};
use std::borrow::Borrow;
use std::fmt;

pub use serde_json::value::RawValue;

/// Deeper nesting than this is refused with JS's stack overflow error: a thread's 2 MB have to hold the recursion here,
/// in `serde` and in dropping the value. Node goes deeper; no data the daemon reads does.
const MAX_DEPTH: u32 = 512;
const RAW_TOKEN: &str = "$serde_json::private::RawValue";
const TOO_DEEP: &str = "Maximum call stack size exceeded";

// ---------------------------------------------------------------- parse

/// `JSON.parse(text)`. The error is V8's `SyntaxError`, word for word.
pub fn parse(text: &str) -> Result<Value> {
    let mut p = Parser::new(text);
    match p.value(0).and_then(|v| p.end().map(|_| v)) {
        Ok(v) => Ok(v),
        Err(e) => Err(syntax_error(text, e)),
    }
}
/// `JSON.parse(text) as T`: straight into a struct, without a `Value` in between. Text that is not JSON gives
/// V8's `SyntaxError`; JSON of another shape gives a `TypeError` (TS would have cast it unchecked).
pub fn parse_as<T: DeserializeOwned>(text: &str) -> Result<T> {
    let mut p = Parser::new(text);
    if let Ok(v) = T::deserialize(&mut p) {
        if p.end().is_ok() {
            return Ok(v);
        }
    }
    // Not JSON, another shape, or a repeated key (JS keeps the last): the `Value` says which.
    from_value(parse(text)?)
}
/// `JSON.parse(buffer.toString("utf8"))`: malformed UTF-8 reads as U+FFFD.
pub fn parse_bytes(bytes: &[u8]) -> Result<Value> {
    parse(&String::from_utf8_lossy(bytes))
}
/// `parse_as` of a buffer.
pub fn parse_bytes_as<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    parse_as(&String::from_utf8_lossy(bytes))
}

#[derive(Debug)]
struct Fail(String);
impl fmt::Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Fail {}
impl de::Error for Fail {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Fail(msg.to_string())
    }
}
impl ser::Error for Fail {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Fail(msg.to_string())
    }
}
/// Malformed text; which way is worked out afterwards by `v8_message`.
#[cold]
fn bad() -> Fail {
    Fail(String::new())
}
#[cold]
fn too_deep() -> Fail {
    Fail(TOO_DEEP.into())
}
#[cold]
fn syntax_error(text: &str, e: Fail) -> Error {
    if e.0 == TOO_DEEP { Error::range_error(TOO_DEEP) } else { Error::named("SyntaxError", v8_message(text)) }
}

struct Parser<'de> {
    text: &'de str,
    b: &'de [u8],
    at: usize,
    depth: u32,
}

enum Text<'de> {
    Borrowed(&'de str),
    Owned(String),
}
impl<'de> Text<'de> {
    fn into_string(self) -> String {
        match self {
            Text::Borrowed(s) => s.to_owned(),
            Text::Owned(s) => s,
        }
    }
}

impl<'de> Parser<'de> {
    fn new(text: &'de str) -> Self {
        Parser { text, b: text.as_bytes(), at: 0, depth: 0 }
    }
    /// The next byte that is not whitespace, not consumed; 0 at the end.
    #[inline]
    fn peek(&mut self) -> u8 {
        while let Some(&c) = self.b.get(self.at) {
            if !matches!(c, b' ' | b'\n' | b'\r' | b'\t') {
                return c;
            }
            self.at += 1;
        }
        0
    }
    fn end(&mut self) -> Result<(), Fail> {
        self.peek();
        if self.at == self.b.len() { Ok(()) } else { Err(bad()) }
    }
    #[inline]
    fn literal(&mut self, word: &[u8]) -> Result<(), Fail> {
        if self.b[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(())
        } else {
            Err(bad())
        }
    }
    #[inline]
    fn expect(&mut self, c: u8) -> Result<(), Fail> {
        if self.peek() == c {
            self.at += 1;
            Ok(())
        } else {
            Err(bad())
        }
    }

    fn value(&mut self, depth: u32) -> Result<Value, Fail> {
        if depth > MAX_DEPTH {
            return Err(too_deep());
        }
        match self.peek() {
            b'"' => Ok(Value::String(self.string()?.into_string())),
            b'{' => {
                self.at += 1;
                let mut map = Map::new();
                if self.peek() == b'}' {
                    self.at += 1;
                    return Ok(Value::Object(map));
                }
                let mut indexes = false;
                loop {
                    if self.peek() != b'"' {
                        return Err(bad());
                    }
                    let key = self.string()?.into_string();
                    self.expect(b':')?;
                    let v = self.value(depth + 1)?;
                    indexes |= array_index(&key).is_some();
                    map.insert(key, v);
                    match self.peek() {
                        b',' => self.at += 1,
                        b'}' => {
                            self.at += 1;
                            break;
                        }
                        _ => return Err(bad()),
                    }
                }
                Ok(Value::Object(if indexes { js_order(map) } else { map }))
            }
            b'[' => {
                self.at += 1;
                let mut list = Vec::new();
                if self.peek() == b']' {
                    self.at += 1;
                    return Ok(Value::Array(list));
                }
                loop {
                    list.push(self.value(depth + 1)?);
                    match self.peek() {
                        b',' => self.at += 1,
                        b']' => {
                            self.at += 1;
                            return Ok(Value::Array(list));
                        }
                        _ => return Err(bad()),
                    }
                }
            }
            b't' => self.literal(b"true").map(|_| Value::Bool(true)),
            b'f' => self.literal(b"false").map(|_| Value::Bool(false)),
            b'n' => self.literal(b"null").map(|_| Value::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => Err(bad()),
        }
    }

    fn number(&mut self) -> Result<Value, Fail> {
        let start = self.at;
        let b = self.b;
        let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
        let mut i = start + (b[start] == b'-') as usize;
        let first = i;
        let mut n: i64 = 0;
        while digit(i) {
            n = n.wrapping_mul(10).wrapping_add((b[i] - b'0') as i64);
            i += 1;
        }
        if i == first || (b[first] == b'0' && i > first + 1) {
            return Err(bad());
        }
        if i - first <= 15 && !matches!(b.get(i), Some(b'.' | b'e' | b'E')) {
            self.at = i;
            return Ok(Value::Number(if first > start { -n } else { n }.into()));
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            if !digit(i) {
                return Err(bad());
            }
            while digit(i) {
                i += 1;
            }
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            if !digit(i) {
                return Err(bad());
            }
            while digit(i) {
                i += 1;
            }
        }
        self.at = i;
        Ok(number(self.text[start..i].parse().unwrap_or(f64::NAN)))
    }

    /// The string at the cursor, which is on its opening quote.
    fn string(&mut self) -> Result<Text<'de>, Fail> {
        self.at += 1;
        let start = self.at;
        let mut i = plain(self.b, start);
        match self.b.get(i) {
            Some(b'"') => {
                self.at = i + 1;
                return Ok(Text::Borrowed(&self.text[start..i]));
            }
            Some(b'\\') => {}
            _ => return Err(bad()),
        }
        let mut out = String::with_capacity(i - start + 32);
        let mut from = start;
        loop {
            out.push_str(&self.text[from..i]);
            match self.b.get(i) {
                Some(b'"') => {
                    self.at = i + 1;
                    return Ok(Text::Owned(out));
                }
                Some(b'\\') => {
                    i += 1;
                    match self.b.get(i) {
                        Some(c @ (b'"' | b'\\' | b'/')) => out.push(*c as char),
                        Some(b'b') => out.push('\u{8}'),
                        Some(b'f') => out.push('\u{c}'),
                        Some(b'n') => out.push('\n'),
                        Some(b'r') => out.push('\r'),
                        Some(b't') => out.push('\t'),
                        Some(b'u') => {
                            let hi = self.hex4(i + 1)?;
                            i += 4;
                            let mut c = char::from_u32(hi);
                            if (0xD800..0xDC00).contains(&hi) && self.b[i + 1..].starts_with(b"\\u") {
                                let lo = self.hex4(i + 3)?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    c = char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00));
                                    i += 6;
                                }
                            }
                            out.push(c.unwrap_or('\u{FFFD}'));
                        }
                        _ => return Err(bad()),
                    }
                    i += 1;
                }
                _ => return Err(bad()),
            }
            from = i;
            i = plain(self.b, i);
        }
    }
    fn hex4(&self, at: usize) -> Result<u32, Fail> {
        let mut n = 0;
        for i in at..at + 4 {
            n = n * 16 + self.b.get(i).and_then(|c| (*c as char).to_digit(16)).ok_or_else(bad)?;
        }
        Ok(n)
    }
    /// Checks and passes over one value.
    fn skip(&mut self, depth: u32) -> Result<(), Fail> {
        if depth > MAX_DEPTH {
            return Err(too_deep());
        }
        match self.peek() {
            b'"' => self.string().map(drop),
            open @ (b'{' | b'[') => {
                let close = open + 2;
                self.at += 1;
                if self.peek() == close {
                    self.at += 1;
                    return Ok(());
                }
                loop {
                    if open == b'{' {
                        if self.peek() != b'"' {
                            return Err(bad());
                        }
                        self.string()?;
                        self.expect(b':')?;
                    }
                    self.skip(depth + 1)?;
                    match self.peek() {
                        b',' => self.at += 1,
                        c if c == close => {
                            self.at += 1;
                            return Ok(());
                        }
                        _ => return Err(bad()),
                    }
                }
            }
            _ => self.value(depth).map(drop),
        }
    }
    fn deeper(&mut self) -> Result<(), Fail> {
        self.at += 1;
        self.depth += 1;
        if self.depth > MAX_DEPTH { Err(too_deep()) } else { Ok(()) }
    }
}

/// The first index from `i` holding a quote, a backslash or a control character (or the end).
#[inline]
fn plain(b: &[u8], mut i: usize) -> usize {
    const ONES: u64 = u64::MAX / 255;
    const HIGH: u64 = ONES << 7;
    while let Some(chunk) = b.get(i..i + 8) {
        let w = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
        let quote = w ^ (ONES * b'"' as u64);
        let slash = w ^ (ONES * b'\\' as u64);
        let hit = (quote.wrapping_sub(ONES) & !quote | slash.wrapping_sub(ONES) & !slash | w.wrapping_sub(ONES * 0x20) & !w) & HIGH;
        if hit != 0 {
            return i + hit.trailing_zeros() as usize / 8;
        }
        i += 8;
    }
    while i < b.len() && b[i] >= 0x20 && b[i] != b'"' && b[i] != b'\\' {
        i += 1;
    }
    i
}

struct Entries<'a, 'de> {
    p: &'a mut Parser<'de>,
    first: bool,
}
impl<'de> de::MapAccess<'de> for Entries<'_, 'de> {
    type Error = Fail;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Fail> {
        match self.p.peek() {
            b'}' if self.first => return Ok(None),
            b',' if !self.first => {
                self.p.at += 1;
                self.p.peek();
            }
            b'}' => return Ok(None),
            _ if self.first => {}
            _ => return Err(bad()),
        }
        self.first = false;
        if self.p.b.get(self.p.at) != Some(&b'"') {
            return Err(bad());
        }
        let key = self.p.string()?;
        self.p.expect(b':')?;
        match key {
            Text::Borrowed(s) => seed.deserialize(Key(s)).map(Some),
            Text::Owned(s) => seed.deserialize(s.into_deserializer()).map(Some),
        }
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Fail> {
        seed.deserialize(&mut *self.p)
    }
}
impl<'de> de::SeqAccess<'de> for Entries<'_, 'de> {
    type Error = Fail;
    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Fail> {
        match self.p.peek() {
            b']' => return Ok(None),
            b',' if !self.first => {
                self.p.at += 1;
                if self.p.peek() == b']' {
                    return Err(bad());
                }
            }
            _ if self.first => {}
            _ => return Err(bad()),
        }
        self.first = false;
        seed.deserialize(&mut *self.p).map(Some)
    }
}
/// An object key borrowed from the text; a numeric key type reads it as a number.
struct Key<'de>(&'de str);
macro_rules! key_number {
    ($($f:ident $visit:ident $t:ty;)*) => {$(
        fn $f<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
            match self.0.parse::<$t>() { Ok(n) => v.$visit(n), Err(_) => v.visit_borrowed_str(self.0) }
        }
    )*};
}
impl<'de> de::Deserializer<'de> for Key<'de> {
    type Error = Fail;
    fn deserialize_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
        v.visit_borrowed_str(self.0)
    }
    fn deserialize_enum<V: Visitor<'de>>(self, _: &'static str, _: &'static [&'static str], v: V) -> Result<V::Value, Fail> {
        v.visit_enum(self.0.into_deserializer())
    }
    fn deserialize_option<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
        v.visit_some(self)
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, v: V) -> Result<V::Value, Fail> {
        v.visit_newtype_struct(self)
    }
    key_number! {
        deserialize_i8 visit_i8 i8; deserialize_i16 visit_i16 i16; deserialize_i32 visit_i32 i32; deserialize_i64 visit_i64 i64;
        deserialize_u8 visit_u8 u8; deserialize_u16 visit_u16 u16; deserialize_u32 visit_u32 u32; deserialize_u64 visit_u64 u64;
        deserialize_f64 visit_f64 f64;
    }
    serde::forward_to_deserialize_any! {
        bool i128 u128 f32 char str string bytes byte_buf unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

struct Raw<'de>(Option<&'de str>);
impl<'de> de::MapAccess<'de> for Raw<'de> {
    type Error = Fail;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>, Fail> {
        if self.0.is_none() { Ok(None) } else { seed.deserialize(Key(RAW_TOKEN)).map(Some) }
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Fail> {
        seed.deserialize(Key(self.0.take().ok_or_else(bad)?))
    }
}

struct Variant<'a, 'de>(&'a mut Parser<'de>);
impl<'de> de::EnumAccess<'de> for Variant<'_, 'de> {
    type Error = Fail;
    type Variant = Self;
    fn variant_seed<V: DeserializeSeed<'de>>(self, seed: V) -> Result<(V::Value, Self), Fail> {
        if self.0.peek() != b'"' {
            return Err(bad());
        }
        let name = match self.0.string()? {
            Text::Borrowed(s) => seed.deserialize(Key(s))?,
            Text::Owned(s) => seed.deserialize(IntoDeserializer::<Fail>::into_deserializer(s))?,
        };
        self.0.expect(b':')?;
        Ok((name, self))
    }
}
impl<'de> de::VariantAccess<'de> for Variant<'_, 'de> {
    type Error = Fail;
    fn unit_variant(self) -> Result<(), Fail> {
        de::Deserialize::deserialize(self.0)
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Fail> {
        seed.deserialize(self.0)
    }
    fn tuple_variant<V: Visitor<'de>>(self, _: usize, v: V) -> Result<V::Value, Fail> {
        de::Deserializer::deserialize_any(self.0, v)
    }
    fn struct_variant<V: Visitor<'de>>(self, _: &'static [&'static str], v: V) -> Result<V::Value, Fail> {
        de::Deserializer::deserialize_any(self.0, v)
    }
}

impl<'de> de::Deserializer<'de> for &mut Parser<'de> {
    type Error = Fail;
    fn deserialize_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
        match self.peek() {
            b'"' => match self.string()? {
                Text::Borrowed(s) => v.visit_borrowed_str(s),
                Text::Owned(s) => v.visit_string(s),
            },
            b'{' => {
                self.deeper()?;
                let out = v.visit_map(Entries { p: self, first: true })?;
                self.depth -= 1;
                self.expect(b'}')?;
                Ok(out)
            }
            b'[' => {
                self.deeper()?;
                let out = v.visit_seq(Entries { p: self, first: true })?;
                self.depth -= 1;
                self.expect(b']')?;
                Ok(out)
            }
            b'-' | b'0'..=b'9' => match self.number()? {
                Value::Number(n) => match (n.as_i64(), n.as_u64()) {
                    (Some(i), _) => v.visit_i64(i),
                    (_, Some(u)) => v.visit_u64(u),
                    _ => v.visit_f64(n.as_f64().unwrap_or(0.0)),
                },
                _ => v.visit_unit(),
            },
            b't' => self.literal(b"true").and_then(|_| v.visit_bool(true)),
            b'f' => self.literal(b"false").and_then(|_| v.visit_bool(false)),
            b'n' => self.literal(b"null").and_then(|_| v.visit_unit()),
            _ => Err(bad()),
        }
    }
    fn deserialize_option<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
        if self.peek() == b'n' {
            self.literal(b"null")?;
            v.visit_none()
        } else {
            v.visit_some(self)
        }
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(self, name: &'static str, v: V) -> Result<V::Value, Fail> {
        if name != RAW_TOKEN {
            return v.visit_newtype_struct(self);
        }
        self.peek();
        let start = self.at;
        self.skip(self.depth)?;
        v.visit_map(Raw(Some(&self.text[start..self.at])))
    }
    fn deserialize_enum<V: Visitor<'de>>(self, _: &'static str, _: &'static [&'static str], v: V) -> Result<V::Value, Fail> {
        match self.peek() {
            b'"' => match self.string()? {
                Text::Borrowed(s) => v.visit_enum(s.into_deserializer()),
                Text::Owned(s) => v.visit_enum(s.into_deserializer()),
            },
            b'{' => {
                self.deeper()?;
                let out = v.visit_enum(Variant(self))?;
                self.depth -= 1;
                self.expect(b'}')?;
                Ok(out)
            }
            _ => Err(bad()),
        }
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Fail> {
        self.skip(self.depth)?;
        v.visit_unit()
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf unit unit_struct seq tuple
        tuple_struct map struct identifier
    }
}

// ---------------------------------------------------------------- V8's error text

/// The message V8's `JSON.parse` throws for `text`, which is known to be malformed.
fn v8_message(text: &str) -> String {
    let mut s = Scan { u: text.encode_utf16().collect(), at: 0 };
    match s.run() {
        Err(m) => m,
        Ok(()) => "Unexpected end of JSON input".into(),
    }
}
const NOT_LATIN1: u8 = 0xFF;
struct Scan {
    u: Vec<u16>,
    at: usize,
}
impl Scan {
    /// The unit at the cursor; `NOT_LATIN1` for any past U+00FF.
    fn cur(&self) -> Option<u8> {
        self.u.get(self.at).map(|c| u8::try_from(*c).unwrap_or(NOT_LATIN1))
    }
    fn next(&mut self) -> Option<u8> {
        self.at += 1;
        self.cur()
    }
    fn peek(&mut self) -> Option<u8> {
        while matches!(self.cur(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.at += 1;
        }
        self.cur()
    }
    fn fail<T>(&self, what: &str) -> Result<T, String> {
        let (mut line, mut line_start, mut i) = (1, 0, 0);
        while i < self.at.min(self.u.len()) {
            let c = self.u[i];
            i += 1;
            if c == 13 && i < self.at && self.u.get(i) == Some(&10) {
                i += 1;
            }
            if c == 13 || c == 10 {
                line += 1;
                line_start = i;
            }
        }
        Err(format!("{what} in JSON at position {} (line {line} column {})", self.at, self.at + 1 - line_start))
    }
    fn unexpected<T>(&self) -> Result<T, String> {
        const CONTEXT: usize = 10;
        let Some(c) = self.cur() else { return Err("Unexpected end of JSON input".into()) };
        match c {
            b'"' => return self.fail("Unexpected string"),
            b'-' | b'0'..=b'9' => return self.fail("Unexpected number"),
            _ => {}
        }
        let (n, pos) = (self.u.len(), self.at);
        let show = |r: std::ops::Range<usize>| String::from_utf16_lossy(&self.u[r]);
        let whole = show(0..n);
        if matches!(whole.as_str(), "NaN" | "Infinity" | "undefined" | "[object Object]") {
            return Err(format!("\"{whole}\" is not valid JSON"));
        }
        let token = show(pos..pos + 1);
        let quoted = if n < CONTEXT * 2 + 1 {
            format!("\"{whole}\"")
        } else if pos < CONTEXT {
            format!("\"{}\"...", show(0..pos + CONTEXT))
        } else if pos < n - CONTEXT {
            format!("...\"{}\"...", show(pos - CONTEXT..pos + CONTEXT))
        } else {
            format!("...\"{}\"", show(pos - CONTEXT..n))
        };
        Err(format!("Unexpected token '{token}', {quoted} is not valid JSON"))
    }
    fn run(&mut self) -> Result<(), String> {
        // One entry per open container: true for an object.
        let mut open: Vec<bool> = Vec::new();
        loop {
            match self.peek() {
                Some(b'"') => self.string()?,
                Some(b'-' | b'0'..=b'9') => self.number()?,
                Some(b't') => self.literal(b"true")?,
                Some(b'f') => self.literal(b"false")?,
                Some(b'n') => self.literal(b"null")?,
                Some(b'{') => {
                    self.at += 1;
                    if self.peek() != Some(b'}') {
                        self.key("Expected property name or '}'")?;
                        open.push(true);
                        continue;
                    }
                    self.at += 1;
                }
                Some(b'[') => {
                    self.at += 1;
                    if self.peek() != Some(b']') {
                        open.push(false);
                        continue;
                    }
                    self.at += 1;
                }
                _ => return self.unexpected(),
            }
            loop {
                let next = self.peek();
                match open.last() {
                    None => return if next.is_none() { Ok(()) } else { self.fail("Unexpected non-whitespace character after JSON").map_err(|m: String| m.replacen(" in JSON at", " at", 1)) },
                    Some(true) => match next {
                        Some(b',') => {
                            self.at += 1;
                            self.key("Expected double-quoted property name")?;
                            break;
                        }
                        Some(b'}') => {}
                        _ => return self.fail("Expected ',' or '}' after property value"),
                    },
                    Some(false) => match next {
                        Some(b',') => {
                            self.at += 1;
                            break;
                        }
                        Some(b']') => {}
                        _ => return self.fail("Expected ',' or ']' after array element"),
                    },
                }
                self.at += 1;
                open.pop();
            }
        }
    }
    fn key(&mut self, missing: &str) -> Result<(), String> {
        if self.peek() != Some(b'"') {
            return self.fail(missing);
        }
        self.string()?;
        if self.peek() != Some(b':') {
            return self.fail("Expected ':' after property name");
        }
        self.at += 1;
        Ok(())
    }
    fn literal(&mut self, word: &[u8]) -> Result<(), String> {
        for c in word {
            if self.cur() != Some(*c) {
                return self.unexpected();
            }
            self.at += 1;
        }
        Ok(())
    }
    fn number(&mut self) -> Result<(), String> {
        let digit = |c: Option<u8>| c.is_some_and(|c| c.is_ascii_digit());
        if self.cur() == Some(b'-') && !digit(self.next()) {
            return self.fail("No number after minus sign");
        }
        if self.cur() == Some(b'0') {
            if digit(self.next()) {
                return self.fail("Unexpected number");
            }
        } else {
            while digit(self.cur()) {
                self.at += 1;
            }
        }
        if self.cur() == Some(b'.') {
            if !digit(self.next()) {
                return self.fail("Unterminated fractional number");
            }
            while digit(self.cur()) {
                self.at += 1;
            }
        }
        if matches!(self.cur(), Some(b'e' | b'E')) {
            if matches!(self.next(), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !digit(self.cur()) {
                return self.fail("Exponent part is missing a number");
            }
            while digit(self.cur()) {
                self.at += 1;
            }
        }
        Ok(())
    }
    fn string(&mut self) -> Result<(), String> {
        loop {
            match self.next() {
                None => return self.fail("Unterminated string"),
                Some(b'"') => {
                    self.at += 1;
                    return Ok(());
                }
                Some(b'\\') => match self.next() {
                    None => return self.unexpected(),
                    // V8 looks these up in a table that ends there; U+00FF is no letter of JSON either way.
                    Some(NOT_LATIN1) if self.u[self.at] > 0xFF => return self.unexpected(),
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => {}
                    Some(b'u') => {
                        for _ in 0..4 {
                            if !self.next().is_some_and(|c| c.is_ascii_hexdigit()) {
                                return self.fail("Bad Unicode escape");
                            }
                        }
                    }
                    Some(_) => return self.fail("Bad escaped character"),
                },
                Some(c) if c < 0x20 => return self.fail("Bad control character in string literal"),
                Some(_) => {}
            }
        }
    }
}

// ---------------------------------------------------------------- stringify

/// `JSON.stringify(value)`: numbers as JS prints them, `NaN` and infinities as `null`, integer-like map keys first.
/// A `Serialize` impl that fails gives `"null"`; `try_stringify` reports it.
pub fn stringify<T: Serialize + ?Sized>(value: &T) -> String {
    try_stringify(value, "").unwrap_or_else(|_| "null".into())
}
/// `JSON.stringify(value, null, indent)`.
pub fn stringify_pretty<T: Serialize + ?Sized>(value: &T, indent: usize) -> String {
    try_stringify(value, &" ".repeat(indent.min(10))).unwrap_or_else(|_| "null".into())
}
/// `JSON.stringify(value, null, "\t")` and any other indent text (`""`: compact); fails where the value's `Serialize` does.
pub fn try_stringify<T: Serialize + ?Sized>(value: &T, indent: &str) -> Result<String> {
    let mut w = Writer { out: Vec::with_capacity(128), indent: crate::str16::slice(indent, 0, 10).into_owned(), depth: 0 };
    value.serialize(&mut w).map_err(|e| if e.0 == TOO_DEEP { Error::range_error(e.0) } else { Error::type_error(e.0) })?;
    // Only whole `str`s and ASCII are ever written.
    Ok(String::from_utf8(w.out)?)
}
/// `JSON.stringify(string)`.
pub fn quote(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len() + 2);
    write_string(&mut out, s);
    String::from_utf8(out).unwrap_or_default()
}

struct Writer {
    out: Vec<u8>,
    indent: String,
    depth: u32,
}
fn write_string(out: &mut Vec<u8>, s: &str) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let b = s.as_bytes();
    out.push(b'"');
    let mut from = 0;
    loop {
        let i = plain(b, from);
        out.extend_from_slice(&b[from..i]);
        let Some(&c) = b.get(i) else { break };
        let short = match c {
            b'"' => b'"',
            b'\\' => b'\\',
            8 => b'b',
            9 => b't',
            10 => b'n',
            12 => b'f',
            13 => b'r',
            _ => {
                out.extend_from_slice(&[b'\\', b'u', b'0', b'0', HEX[(c >> 4) as usize], HEX[(c & 15) as usize]]);
                from = i + 1;
                continue;
            }
        };
        out.extend_from_slice(&[b'\\', short]);
        from = i + 1;
    }
    out.push(b'"');
}
fn write_i64(out: &mut Vec<u8>, n: i64) {
    if n.unsigned_abs() > crate::num::MAX_SAFE_INTEGER as u64 {
        return write_f64(out, n as f64);
    }
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    let mut m = n.unsigned_abs();
    loop {
        at -= 1;
        buf[at] = b'0' + (m % 10) as u8;
        m /= 10;
        if m == 0 {
            break;
        }
    }
    if n < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    out.extend_from_slice(&buf[at..]);
}
fn write_f64(out: &mut Vec<u8>, n: f64) {
    if !n.is_finite() {
        out.extend_from_slice(b"null");
    } else if n.trunc() == n && n.abs() <= crate::num::MAX_SAFE_INTEGER as f64 {
        write_i64(out, n as i64);
    } else {
        out.extend_from_slice(ryu_js::Buffer::new().format_finite(n).as_bytes());
    }
}
impl Writer {
    fn line(&mut self) {
        if !self.indent.is_empty() {
            self.out.push(b'\n');
            for _ in 0..self.depth {
                self.out.extend_from_slice(self.indent.as_bytes());
            }
        }
    }
    fn open(&mut self, c: u8, close: u8) -> Result<Items<'_>, Fail> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(too_deep());
        }
        self.out.push(c);
        let start = self.out.len();
        Ok(Items { w: self, close, start, empty: true, extra: 0, segments: Vec::new(), last_index: None, disorder: false })
    }
}
/// The key as an array index (`"0"`..`"4294967294"`): JS objects list those first, ascending.
pub fn array_index(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if !b.first()?.is_ascii_digit() || b.len() > 10 || (b[0] == b'0' && b.len() > 1) {
        return None;
    }
    key.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

struct Items<'a> {
    w: &'a mut Writer,
    close: u8,
    start: usize,
    empty: bool,
    /// Closing braces an enum variant's wrapper still needs.
    extra: u32,
    /// Each entry's index key and byte range, kept from the first index key on (what precedes it is one segment).
    segments: Vec<(Option<u32>, usize, usize)>,
    last_index: Option<u32>,
    disorder: bool,
}
impl Items<'_> {
    fn next(&mut self) -> usize {
        if !std::mem::replace(&mut self.empty, false) {
            self.w.out.push(b',');
        }
        let at = self.w.out.len();
        self.w.line();
        at
    }
    fn colon(&mut self) {
        self.w.out.extend_from_slice(if self.w.indent.is_empty() { b":" } else { b": " });
    }
    fn field<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), Fail> {
        self.next();
        write_string(&mut self.w.out, key);
        self.colon();
        value.serialize(&mut *self.w)
    }
    fn reorder(&mut self) {
        let old = self.w.out.split_off(self.start);
        let mut segments = std::mem::take(&mut self.segments);
        segments.sort_by_key(|s| s.0.map_or(u64::MAX, u64::from));
        for (i, (_, a, b)) in segments.into_iter().enumerate() {
            if i > 0 {
                self.w.out.push(b',');
            }
            self.w.out.extend_from_slice(&old[a - self.start..b - self.start]);
        }
    }
    fn finish(mut self) -> Result<(), Fail> {
        if self.disorder {
            self.reorder();
        }
        self.w.depth -= 1;
        if !self.empty {
            self.w.line();
        }
        self.w.out.push(self.close);
        for _ in 0..self.extra {
            self.w.depth -= 1;
            self.w.line();
            self.w.out.push(b'}');
        }
        Ok(())
    }
}
impl ser::SerializeSeq for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Fail> {
        self.next();
        v.serialize(&mut *self.w)
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
impl ser::SerializeTuple for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_element<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Fail> {
        ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
impl ser::SerializeTupleStruct for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Fail> {
        ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
impl ser::SerializeTupleVariant for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Fail> {
        ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
impl ser::SerializeMap for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Fail> {
        let before = self.w.out.len();
        let first = self.empty;
        let entry = self.next();
        let quote = self.w.out.len();
        key.serialize(KeyWriter(&mut self.w.out))?;
        let index = match self.w.out.get(quote + 1) {
            Some(b'0'..=b'9') => std::str::from_utf8(&self.w.out[quote + 1..self.w.out.len() - 1]).ok().and_then(array_index),
            _ => None,
        };
        if index.is_some() || !self.segments.is_empty() {
            if self.segments.is_empty() && !first {
                self.segments.push((None, self.start, before));
                self.disorder = true;
            }
            if let Some(i) = index {
                self.disorder |= self.last_index.is_some_and(|l| i < l) || self.segments.last().is_some_and(|s| s.0.is_none());
                self.last_index = Some(i);
            }
            self.segments.push((index, entry, 0));
        }
        self.colon();
        Ok(())
    }
    fn serialize_value<T: Serialize + ?Sized>(&mut self, v: &T) -> Result<(), Fail> {
        v.serialize(&mut *self.w)?;
        let end = self.w.out.len();
        if let Some(s) = self.segments.last_mut() {
            s.2 = end;
        }
        Ok(())
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
impl ser::SerializeStructVariant for Items<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), Fail> {
        self.field(key, v)
    }
    fn end(self) -> Result<(), Fail> {
        self.finish()
    }
}
enum Fields<'a> {
    Items(Items<'a>),
    Raw(&'a mut Writer),
}
impl ser::SerializeStruct for Fields<'_> {
    type Ok = ();
    type Error = Fail;
    fn serialize_field<T: Serialize + ?Sized>(&mut self, key: &'static str, v: &T) -> Result<(), Fail> {
        match self {
            Fields::Items(i) => i.field(key, v),
            Fields::Raw(w) => v.serialize(RawWriter(&mut w.out)),
        }
    }
    fn end(self) -> Result<(), Fail> {
        match self {
            Fields::Items(i) => i.finish(),
            Fields::Raw(_) => Ok(()),
        }
    }
}

impl<'a> ser::Serializer for &'a mut Writer {
    type Ok = ();
    type Error = Fail;
    type SerializeSeq = Items<'a>;
    type SerializeTuple = Items<'a>;
    type SerializeTupleStruct = Items<'a>;
    type SerializeTupleVariant = Items<'a>;
    type SerializeMap = Items<'a>;
    type SerializeStruct = Fields<'a>;
    type SerializeStructVariant = Items<'a>;
    fn serialize_bool(self, v: bool) -> Result<(), Fail> {
        self.out.extend_from_slice(if v { b"true" } else { b"false" });
        Ok(())
    }
    fn serialize_i8(self, v: i8) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_i16(self, v: i16) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_i32(self, v: i32) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_i64(self, v: i64) -> Result<(), Fail> {
        write_i64(&mut self.out, v);
        Ok(())
    }
    fn serialize_i128(self, v: i128) -> Result<(), Fail> {
        self.serialize_f64(v as f64)
    }
    fn serialize_u8(self, v: u8) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_u16(self, v: u16) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_u32(self, v: u32) -> Result<(), Fail> {
        self.serialize_i64(v.into())
    }
    fn serialize_u64(self, v: u64) -> Result<(), Fail> {
        match i64::try_from(v) {
            Ok(n) => self.serialize_i64(n),
            Err(_) => self.serialize_f64(v as f64),
        }
    }
    fn serialize_u128(self, v: u128) -> Result<(), Fail> {
        self.serialize_f64(v as f64)
    }
    fn serialize_f32(self, v: f32) -> Result<(), Fail> {
        self.serialize_f64(v.into())
    }
    fn serialize_f64(self, v: f64) -> Result<(), Fail> {
        write_f64(&mut self.out, v);
        Ok(())
    }
    fn serialize_char(self, v: char) -> Result<(), Fail> {
        self.serialize_str(v.encode_utf8(&mut [0; 4]))
    }
    fn serialize_str(self, v: &str) -> Result<(), Fail> {
        write_string(&mut self.out, v);
        Ok(())
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<(), Fail> {
        self.collect_seq(v)
    }
    fn serialize_none(self) -> Result<(), Fail> {
        self.serialize_unit()
    }
    fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<(), Fail> {
        v.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), Fail> {
        self.out.extend_from_slice(b"null");
        Ok(())
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), Fail> {
        self.serialize_unit()
    }
    fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> Result<(), Fail> {
        self.serialize_str(variant)
    }
    fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, v: &T) -> Result<(), Fail> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: Serialize + ?Sized>(self, _: &'static str, _: u32, variant: &'static str, v: &T) -> Result<(), Fail> {
        let mut o = self.open(b'{', b'}')?;
        o.field(variant, v)?;
        o.finish()
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Items<'a>, Fail> {
        self.open(b'[', b']')
    }
    fn serialize_tuple(self, _: usize) -> Result<Items<'a>, Fail> {
        self.open(b'[', b']')
    }
    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Items<'a>, Fail> {
        self.open(b'[', b']')
    }
    fn serialize_tuple_variant(self, _: &'static str, _: u32, variant: &'static str, _: usize) -> Result<Items<'a>, Fail> {
        self.wrapped(variant, b'[', b']')
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Items<'a>, Fail> {
        self.open(b'{', b'}')
    }
    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Fields<'a>, Fail> {
        if name == RAW_TOKEN { Ok(Fields::Raw(self)) } else { self.open(b'{', b'}').map(Fields::Items) }
    }
    fn serialize_struct_variant(self, _: &'static str, _: u32, variant: &'static str, _: usize) -> Result<Items<'a>, Fail> {
        self.wrapped(variant, b'{', b'}')
    }
}
impl Writer {
    fn wrapped(&mut self, variant: &str, open: u8, close: u8) -> Result<Items<'_>, Fail> {
        let mut outer = self.open(b'{', b'}')?;
        outer.next();
        write_string(&mut outer.w.out, variant);
        outer.colon();
        let mut inner = self.open(open, close)?;
        inner.extra = 1;
        Ok(inner)
    }
}

/// Map keys, quoted: a string, or a scalar as `String(key)` prints it.
struct KeyWriter<'a>(&'a mut Vec<u8>);
/// The text of a `RawValue`, as is.
struct RawWriter<'a>(&'a mut Vec<u8>);
type Never = ser::Impossible<(), Fail>;
macro_rules! only_scalars {
    ($what:literal; $($f:ident $t:ty;)*) => {
        type Ok = ();
        type Error = Fail;
        type SerializeSeq = Never;
        type SerializeTuple = Never;
        type SerializeTupleStruct = Never;
        type SerializeTupleVariant = Never;
        type SerializeMap = Never;
        type SerializeStruct = Never;
        type SerializeStructVariant = Never;
        $(fn $f(self, v: $t) -> Result<(), Fail> { self.serialize_str(&v.to_string()) })*
        fn serialize_f32(self, v: f32) -> Result<(), Fail> { self.serialize_f64(v.into()) }
        fn serialize_f64(self, v: f64) -> Result<(), Fail> { self.serialize_str(&crate::num::to_string(v)) }
        fn serialize_bytes(self, _: &[u8]) -> Result<(), Fail> { Err(Fail($what.into())) }
        fn serialize_none(self) -> Result<(), Fail> { self.serialize_str("null") }
        fn serialize_some<T: Serialize + ?Sized>(self, v: &T) -> Result<(), Fail> { v.serialize(self) }
        fn serialize_unit(self) -> Result<(), Fail> { self.serialize_str("null") }
        fn serialize_unit_struct(self, _: &'static str) -> Result<(), Fail> { self.serialize_str("null") }
        fn serialize_unit_variant(self, _: &'static str, _: u32, v: &'static str) -> Result<(), Fail> { self.serialize_str(v) }
        fn serialize_newtype_struct<T: Serialize + ?Sized>(self, _: &'static str, v: &T) -> Result<(), Fail> { v.serialize(self) }
        fn serialize_newtype_variant<T: Serialize + ?Sized>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> Result<(), Fail> { Err(Fail($what.into())) }
        fn serialize_seq(self, _: Option<usize>) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_tuple(self, _: usize) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_map(self, _: Option<usize>) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_struct(self, _: &'static str, _: usize) -> Result<Never, Fail> { Err(Fail($what.into())) }
        fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> Result<Never, Fail> { Err(Fail($what.into())) }
    };
}
impl ser::Serializer for KeyWriter<'_> {
    fn serialize_str(self, v: &str) -> Result<(), Fail> {
        write_string(self.0, v);
        Ok(())
    }
    only_scalars! { "key must be a string";
        serialize_bool bool; serialize_i8 i8; serialize_i16 i16; serialize_i32 i32; serialize_i64 i64; serialize_i128 i128;
        serialize_u8 u8; serialize_u16 u16; serialize_u32 u32; serialize_u64 u64; serialize_u128 u128; serialize_char char;
    }
}
impl ser::Serializer for RawWriter<'_> {
    fn serialize_str(self, v: &str) -> Result<(), Fail> {
        self.0.extend_from_slice(v.as_bytes());
        Ok(())
    }
    only_scalars! { "expected raw JSON";
        serialize_bool bool; serialize_i8 i8; serialize_i16 i16; serialize_i32 i32; serialize_i64 i64; serialize_i128 i128;
        serialize_u8 u8; serialize_u16 u16; serialize_u32 u32; serialize_u64 u64; serialize_u128 u128; serialize_char char;
    }
}

// ---------------------------------------------------------------- Value helpers

/// A JS number as a `Value`: whole numbers as integers, `NaN` and infinities as `null` (what they stringify to).
pub fn number(n: f64) -> Value {
    if !n.is_finite() {
        return Value::Null;
    }
    if n.trunc() == n {
        if (-9223372036854775808.0..9223372036854775808.0).contains(&n) {
            return Value::Number((n as i64).into());
        }
        if (0.0..18446744073709551616.0).contains(&n) {
            return Value::Number((n as u64).into());
        }
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}
/// A struct as the object TS would hold, numbers as `parse` gives them. A failing `Serialize` gives `null`.
pub fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    let mut v = serde_json::to_value(value).unwrap_or(Value::Null);
    normalize(&mut v);
    v
}
/// `value as T`; a `TypeError` naming the field when the shape differs.
pub fn from_value<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|e| Error::type_error(e.to_string()))
}
/// `from_value` that leaves the original in place.
pub fn from_ref<T: DeserializeOwned>(value: &Value) -> Result<T> {
    T::deserialize(value).map_err(|e| Error::type_error(e.to_string()))
}
/// Gives a `Value` built elsewhere (`json!`, serde) the forms `parse` gives: `1.0` becomes `1`, index keys come first.
pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => *value = number(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(list) => list.iter_mut().for_each(normalize),
        Value::Object(map) => {
            map.values_mut().for_each(normalize);
            order_keys(map);
        }
        _ => {}
    }
}
/// Puts integer-like keys first, as `Object.keys` has them, after keys were inserted in another order.
pub fn order_keys(map: &mut Map<String, Value>) {
    if map.keys().any(|k| array_index(k).is_some()) {
        *map = js_order(std::mem::take(map));
    }
}
/// Puts these keys first, in this order; the others follow as they were.
pub fn keys_first<'a>(map: &mut Map<String, Value>, keys: impl IntoIterator<Item = &'a str>) {
    let first: Vec<_> = keys.into_iter().filter_map(|key| map.shift_remove_entry(key)).collect();
    let rest = std::mem::take(map);
    map.extend(first.into_iter().chain(rest));
}
fn js_order(map: Map<String, Value>) -> Map<String, Value> {
    let (mut index, rest): (Vec<_>, Vec<_>) = map.into_iter().partition(|(k, _)| array_index(k).is_some());
    index.sort_by_key(|(k, _)| array_index(k));
    index.into_iter().chain(rest).collect()
}
/// `Object.keys(map)`: integer-like keys first. A map from `parse` already iterates so.
pub fn keys(map: &Map<String, Value>) -> Vec<&str> {
    let mut index: Vec<(u32, &str)> = map.keys().filter_map(|k| Some((array_index(k)?, k.as_str()))).collect();
    index.sort_unstable();
    index.into_iter().map(|(_, k)| k).chain(map.keys().map(String::as_str).filter(|k| array_index(k).is_none())).collect()
}

/// `Boolean(value)`: null, false, 0 and `""` are false; every array and object is true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
/// `truthy` of a value that may be `undefined`.
pub fn truthy_opt(value: Option<&Value>) -> bool {
    value.is_some_and(truthy)
}
/// `a || undefined` for a string: `None` when absent or empty.
pub fn non_empty(s: Option<&str>) -> Option<&str> {
    s.filter(|s| !s.is_empty())
}
/// `typeof value` (`null` is `"object"`).
pub fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        _ => "object",
    }
}
/// Node's error for an argument (`paths[0]`) that has to be a string and is `value`.
pub fn not_a_string(argument: &str, value: Option<&Value>) -> Error {
    let received = match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Array(_)) => "an instance of Array".to_owned(),
        Some(Value::Object(_)) => "an instance of Object".to_owned(),
        Some(value) => format!("type {} ({})", type_of(value), string(value)),
    };
    Error::node("TypeError", "ERR_INVALID_ARG_TYPE", format!("The \"{argument}\" argument must be of type string. Received {received}"))
}
/// `String(value)` and `${value}`: arrays join with commas, objects are `[object Object]`.
pub fn string(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_i64() {
            Some(i) if i.unsigned_abs() <= crate::num::MAX_SAFE_INTEGER as u64 => i.to_string(),
            _ => crate::num::to_string(n.as_f64().unwrap_or(f64::NAN)),
        },
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().map(|v| if v.is_null() { String::new() } else { string(v) }).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// `typeof v === "object" && v !== null && !Array.isArray(v)`.
pub fn is_record(value: &Value) -> bool {
    value.is_object()
}
/// The object `value` is, else `None` (the usual `isRecord(v) ? v : undefined`).
pub fn record(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value?.as_object()
}
/// `value?.a?.b`: each step an object key or an array index; `None` is `undefined`. A `null` leaf is `Some(Null)`.
pub fn get<'v>(value: &'v Value, path: &[&str]) -> Option<&'v Value> {
    path.iter().try_fold(value, |v, key| match v {
        Value::Object(m) => m.get(*key),
        Value::Array(a) => a.get(array_index(key)? as usize),
        _ => None,
    })
}
/// The string at `path`, `None` when it is not one.
pub fn get_str<'v>(value: &'v Value, path: &[&str]) -> Option<&'v str> {
    get(value, path)?.as_str()
}
/// The number at `path`, `None` when it is not one.
pub fn get_num(value: &Value, path: &[&str]) -> Option<f64> {
    get(value, path)?.as_f64()
}
/// The whole number at `path` (`Number.isInteger`), `None` otherwise.
pub fn get_int(value: &Value, path: &[&str]) -> Option<i64> {
    int(get(value, path)?)
}
/// The boolean at `path`, `None` when it is not one.
pub fn get_bool(value: &Value, path: &[&str]) -> Option<bool> {
    get(value, path)?.as_bool()
}
/// The array at `path`, `None` when it is not one.
pub fn get_array<'v>(value: &'v Value, path: &[&str]) -> Option<&'v Vec<Value>> {
    get(value, path)?.as_array()
}
/// The object at `path`, `None` when it is not one.
pub fn get_object<'v>(value: &'v Value, path: &[&str]) -> Option<&'v Map<String, Value>> {
    get(value, path)?.as_object()
}
/// The number `value` is, `None` when it is not one (`typeof v === "number"`; JSON has no `NaN`).
pub fn num(value: &Value) -> Option<f64> {
    value.as_f64()
}
/// The whole number `value` is, `None` when it is not one (also for `1.0` from `json!`).
pub fn int(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_f64().filter(|n| crate::num::is_integer(*n)).map(|n| n as i64))
}

/// `isDeepStrictEqual(a, b)` / `assert.deepEqual`: numbers by value, object keys in any order.
pub fn deep_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => x == y || x.as_f64() == y.as_f64(),
        (Value::Array(x), Value::Array(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| deep_equal(p, q)),
        (Value::Object(x), Value::Object(y)) => x.len() == y.len() && x.iter().all(|(k, p)| y.get(k).is_some_and(|q| deep_equal(p, q))),
        _ => a == b,
    }
}
/// `object[key] = value`.
pub fn set(object: &mut Map<String, Value>, key: &str, value: impl Serialize) {
    object.insert(key.to_owned(), to_value(&value));
}
/// `if (value) object[key] = value`.
pub fn set_text(object: &mut Map<String, Value>, key: &str, value: Option<&str>) {
    if let Some(value) = non_empty(value) {
        set(object, key, value);
    }
}
/// `{ ...value }` of something that serialises to an object; anything else spreads to nothing.
pub fn object_of(value: &(impl Serialize + ?Sized)) -> Map<String, Value> {
    match to_value(value) {
        Value::Object(object) => object,
        _ => Map::new(),
    }
}
/// `{ ...target, ...source }` / `Object.assign(target, source)`: a key already there keeps its place. A source that is no object adds nothing.
pub fn spread(target: &mut Map<String, Value>, source: &Value) {
    if let Value::Object(m) = source {
        for (k, v) in m {
            target.insert(k.clone(), v.clone());
        }
    }
}
/// `{ ...base, ...over }`, a new object. `base` must be one; an `over` that is none adds nothing.
pub fn with(base: impl Borrow<Value>, over: impl Borrow<Value>) -> Value {
    let mut merged = base.borrow().clone();
    spread(merged.as_object_mut().expect("an object"), over.borrow());
    merged
}
/// `delete map[key]`, keeping the order of the rest (`Map::remove` does not); returns the value.
pub fn delete(map: &mut Map<String, Value>, key: &str) -> Option<Value> {
    map.shift_remove(key)
}
