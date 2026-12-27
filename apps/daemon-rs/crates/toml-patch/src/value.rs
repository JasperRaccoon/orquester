//! The JavaScript values `parse` returns and `stringify`/`patch` take, as data: numbers, bigints, dates and
//! insertion-ordered tables, with conversions from and to JSON.
use crate::date_format::TomlDate;
use crate::js::number_to_string;
use indexmap::IndexMap;
use rt_core::{Error, Result};
use serde_json::{Map, Number, Value};
use std::fmt;
use std::ops::{Deref, Index};

/// Any value a TOML document can hold, plus `Null` (which `stringify` and `patch` reject, as in JS).
#[derive(Clone, Debug, PartialEq)]
pub enum TomlValue {
    Null,
    Bool(bool),
    /// A JS number: a TOML integer within ±(2^53−1), or a float.
    Number(f64),
    /// An integer beyond the safe range (or every integer with `IntegersAsBigInt::Always`).
    BigInt(BigInt),
    String(String),
    Date(TomlDate),
    Array(Vec<TomlValue>),
    Table(TomlTable),
}

/// A JS `bigint`: arbitrary size, held in decimal.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BigInt {
    negative: bool,
    digits: String,
}

impl BigInt {
    /// Parses `[+-]digits` (or an unsigned `0x`/`0o`/`0b` literal); `None` for anything else.
    pub fn parse(text: &str) -> Option<Self> {
        let (sign, body) = match text.as_bytes().first()? {
            b'+' => (Some(false), &text[1..]),
            b'-' => (Some(true), &text[1..]),
            _ => (None, text),
        };
        let lower = body.to_ascii_lowercase();
        for (prefix, radix) in [("0x", 16u32), ("0o", 8), ("0b", 2)] {
            if let Some(digits) = lower.strip_prefix(prefix) {
                // `BigInt("-0x1")` is a SyntaxError.
                return if sign.is_some() { None } else { Self::from_radix(digits, radix) };
            }
        }
        if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self::normal(sign == Some(true), body.trim_start_matches('0')))
    }
    fn normal(negative: bool, digits: &str) -> Self {
        if digits.is_empty() {
            Self { negative: false, digits: "0".into() }
        } else {
            Self { negative, digits: digits.into() }
        }
    }
    fn from_radix(digits: &str, radix: u32) -> Option<Self> {
        if digits.is_empty() {
            return None;
        }
        // Little-endian base 1e9 limbs.
        let mut limbs: Vec<u64> = vec![0];
        for c in digits.chars() {
            let mut carry = u64::from(c.to_digit(radix)?);
            for limb in &mut limbs {
                let v = *limb * u64::from(radix) + carry;
                *limb = v % 1_000_000_000;
                carry = v / 1_000_000_000;
            }
            if carry > 0 {
                limbs.push(carry);
            }
        }
        let text: String = limbs.iter().rev().map(|l| format!("{l:09}")).collect();
        Some(Self::normal(false, text.trim_start_matches('0')))
    }
    /// Below zero.
    pub fn is_negative(&self) -> bool {
        self.negative
    }
    /// `Number(big)`.
    pub fn to_f64(&self) -> f64 {
        self.to_string().parse().unwrap_or(f64::NAN)
    }
    /// The value when it fits.
    pub fn to_i64(&self) -> Option<i64> {
        self.to_string().parse().ok()
    }
    /// Whether it lies within `Number.MIN_SAFE_INTEGER..=Number.MAX_SAFE_INTEGER`.
    pub fn is_safe(&self) -> bool {
        self.to_i64().is_some_and(|v| v.unsigned_abs() <= MAX_SAFE_INTEGER as u64)
    }
    /// `big.toString(radix)` for 2, 8, 10 and 16.
    pub(crate) fn to_radix(&self, radix: u32) -> String {
        if radix == 10 {
            return self.to_string();
        }
        let mut digits: Vec<u32> = self.digits.bytes().map(|b| u32::from(b - b'0')).collect();
        let mut out = Vec::new();
        while !digits.is_empty() {
            let mut rem = 0;
            for d in &mut digits {
                let v = rem * 10 + *d;
                *d = v / radix;
                rem = v % radix;
            }
            out.push(std::char::from_digit(rem, radix).unwrap_or('0'));
            let lead = digits.iter().take_while(|d| **d == 0).count();
            digits.drain(..lead);
        }
        if self.negative {
            out.push('-');
        }
        out.iter().rev().collect()
    }
}

impl fmt::Display for BigInt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.negative {
            f.write_str("-")?;
        }
        f.write_str(&self.digits)
    }
}
impl From<i64> for BigInt {
    fn from(v: i64) -> Self {
        Self::normal(v < 0, v.unsigned_abs().to_string().trim_start_matches('0'))
    }
}

pub(crate) const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// A JS object: string keys in JS property order (canonical array indices ascending first, then insertion order).
/// Reads go through `Deref` to `IndexMap`; every insertion goes through [`TomlTable::insert`], which keeps that order.
#[derive(Clone, Debug, Default)]
pub struct TomlTable(IndexMap<String, TomlValue>);

/// `"0"`, `"1"`, … below 2^32−1: the keys JS objects list first.
fn array_index(key: &str) -> Option<u32> {
    let b = key.as_bytes();
    if b.is_empty() || b.len() > 10 || (b[0] == b'0' && b.len() > 1) || !b.iter().all(u8::is_ascii_digit) {
        return None;
    }
    key.parse::<u32>().ok().filter(|v| *v != u32::MAX)
}

impl TomlTable {
    /// `{}`.
    pub fn new() -> Self {
        Self::default()
    }
    /// `table[key] = value`: an existing key keeps its place.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<TomlValue>) -> Option<TomlValue> {
        let (key, value) = (key.into(), value.into());
        if let Some(slot) = self.0.get_mut(&key) {
            return Some(std::mem::replace(slot, value));
        }
        match array_index(&key) {
            Some(n) => {
                let at = self.0.keys().take_while(|k| array_index(k).is_some_and(|m| m < n)).count();
                self.0.shift_insert(at, key, value)
            }
            None => self.0.insert(key, value),
        }
    }
    /// `delete table[key]`, keeping the order of the rest.
    pub fn remove(&mut self, key: &str) -> Option<TomlValue> {
        self.0.shift_remove(key)
    }
    /// The value of `key`, to change in place.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut TomlValue> {
        self.0.get_mut(key)
    }
    /// `Object.entries(table)`, with values to change in place.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&String, &mut TomlValue)> {
        self.0.iter_mut()
    }
    /// Deletes the entries `keep` answers false for.
    pub fn retain(&mut self, keep: impl FnMut(&String, &mut TomlValue) -> bool) {
        self.0.retain(keep);
    }
    /// The value at `path`, `None` when a segment is missing or not a table.
    pub fn get_path<S: AsRef<str>>(&self, path: &[S]) -> Option<&TomlValue> {
        let (first, rest) = path.split_first()?;
        let mut node = self.0.get(first.as_ref())?;
        for segment in rest {
            node = node.as_table()?.get(segment.as_ref())?;
        }
        Some(node)
    }
    /// `JSON.parse(JSON.stringify(table))`: see [`TomlValue::to_json`].
    pub fn to_json(&self) -> Result<Map<String, Value>> {
        self.0.iter().map(|(k, v)| Ok((k.clone(), v.to_json()?))).collect()
    }
}

impl Deref for TomlTable {
    type Target = IndexMap<String, TomlValue>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
/// Same keys and values, in any order (as `deepEqual` compares).
impl PartialEq for TomlTable {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl IntoIterator for TomlTable {
    type Item = (String, TomlValue);
    type IntoIter = indexmap::map::IntoIter<String, TomlValue>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
impl<'a> IntoIterator for &'a TomlTable {
    type Item = (&'a String, &'a TomlValue);
    type IntoIter = indexmap::map::Iter<'a, String, TomlValue>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
impl<K: Into<String>, V: Into<TomlValue>> FromIterator<(K, V)> for TomlTable {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut t = Self::new();
        t.extend(iter);
        t
    }
}
impl<K: Into<String>, V: Into<TomlValue>> Extend<(K, V)> for TomlTable {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

const NULL: TomlValue = TomlValue::Null;

impl TomlValue {
    /// `JSON.parse(JSON.stringify(value))`: dates become their ISO string, `nan`/`inf` become `null`, and a
    /// bigint fails with JS's `TypeError`.
    pub fn to_json(&self) -> Result<Value> {
        Ok(match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Number(n) => number_to_json(*n),
            Self::BigInt(_) => return Err(Error::type_error("Do not know how to serialize a BigInt")),
            Self::String(s) => Value::String(s.clone()),
            // `Date.prototype.toJSON` answers null for an invalid date.
            Self::Date(d) => {
                if d.get_time().is_nan() {
                    Value::Null
                } else {
                    Value::String(d.to_iso_string()?)
                }
            }
            Self::Array(a) => Value::Array(a.iter().map(Self::to_json).collect::<Result<_>>()?),
            Self::Table(t) => Value::Object(t.to_json()?),
        })
    }
    /// Any `Serialize` value as the plain data JS would hold.
    pub fn from_serialize<T: serde::Serialize + ?Sized>(value: &T) -> Result<Self> {
        Ok(serde_json::to_value(value)?.into())
    }
    /// A plain object: no array, date or scalar.
    pub fn is_table(&self) -> bool {
        matches!(self, Self::Table(_))
    }
    /// The table, if it is one.
    pub fn as_table(&self) -> Option<&TomlTable> {
        if let Self::Table(t) = self { Some(t) } else { None }
    }
    /// The table to change, if it is one.
    pub fn as_table_mut(&mut self) -> Option<&mut TomlTable> {
        if let Self::Table(t) = self { Some(t) } else { None }
    }
    /// The table itself, if it is one.
    pub fn into_table(self) -> Option<TomlTable> {
        if let Self::Table(t) = self { Some(t) } else { None }
    }
    /// The array, if it is one.
    pub fn as_array(&self) -> Option<&Vec<TomlValue>> {
        if let Self::Array(a) = self { Some(a) } else { None }
    }
    /// The array to change, if it is one.
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<TomlValue>> {
        if let Self::Array(a) = self { Some(a) } else { None }
    }
    /// The text, if it is a string.
    pub fn as_str(&self) -> Option<&str> {
        if let Self::String(s) = self { Some(s) } else { None }
    }
    /// The boolean, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        if let Self::Bool(b) = self { Some(*b) } else { None }
    }
    /// The number, if it is one; not a [`BigInt`].
    pub fn as_f64(&self) -> Option<f64> {
        if let Self::Number(n) = self { Some(*n) } else { None }
    }
    /// The number when it is an integer in the safe range.
    pub fn as_i64(&self) -> Option<i64> {
        self.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER).map(|n| n as i64)
    }
    /// The date, if it is one.
    pub fn as_date(&self) -> Option<&TomlDate> {
        if let Self::Date(d) = self { Some(d) } else { None }
    }
    /// `value[key]` of a table, `None` otherwise.
    pub fn get(&self, key: &str) -> Option<&TomlValue> {
        self.as_table()?.get(key)
    }
}

/// `value["key"]`, `Null` when absent.
impl Index<&str> for TomlValue {
    type Output = TomlValue;
    fn index(&self, key: &str) -> &TomlValue {
        self.get(key).unwrap_or(&NULL)
    }
}
/// `value[3]`, `Null` when absent.
impl Index<usize> for TomlValue {
    type Output = TomlValue;
    fn index(&self, index: usize) -> &TomlValue {
        self.as_array().and_then(|a| a.get(index)).unwrap_or(&NULL)
    }
}

/// The number as JSON writes it: integral ones as integers, non-finite ones as `null`.
fn number_to_json(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() <= MAX_SAFE_INTEGER {
        return Value::from(n as i64);
    }
    if !n.is_finite() {
        return Value::Null;
    }
    // Keeps every integral double an integer where the type allows (`1e18`).
    if n.fract() == 0.0
        && n.abs() < 9.2e18
        && let Ok(v) = number_to_string(n).parse::<i64>()
    {
        return Value::from(v);
    }
    Number::from_f64(n).map_or(Value::Null, Value::Number)
}

impl From<Value> for TomlValue {
    fn from(v: Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(b),
            Value::Number(n) => Self::Number(n.as_f64().unwrap_or(f64::NAN)),
            Value::String(s) => Self::String(s),
            Value::Array(a) => Self::Array(a.into_iter().map(Self::from).collect()),
            Value::Object(o) => Self::Table(o.into()),
        }
    }
}
impl From<&Value> for TomlValue {
    fn from(v: &Value) -> Self {
        v.clone().into()
    }
}
impl From<Map<String, Value>> for TomlTable {
    fn from(o: Map<String, Value>) -> Self {
        o.into_iter().collect()
    }
}
impl From<Map<String, Value>> for TomlValue {
    fn from(o: Map<String, Value>) -> Self {
        Self::Table(o.into())
    }
}
impl From<TomlTable> for TomlValue {
    fn from(t: TomlTable) -> Self {
        Self::Table(t)
    }
}
impl From<TomlDate> for TomlValue {
    fn from(d: TomlDate) -> Self {
        Self::Date(d)
    }
}
impl From<BigInt> for TomlValue {
    fn from(b: BigInt) -> Self {
        Self::BigInt(b)
    }
}
impl From<bool> for TomlValue {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}
impl From<&str> for TomlValue {
    fn from(s: &str) -> Self {
        Self::String(s.into())
    }
}
impl From<String> for TomlValue {
    fn from(s: String) -> Self {
        Self::String(s)
    }
}
impl From<&String> for TomlValue {
    fn from(s: &String) -> Self {
        Self::String(s.clone())
    }
}
impl From<f64> for TomlValue {
    fn from(n: f64) -> Self {
        Self::Number(n)
    }
}
impl From<i32> for TomlValue {
    fn from(n: i32) -> Self {
        Self::Number(f64::from(n))
    }
}
impl From<u32> for TomlValue {
    fn from(n: u32) -> Self {
        Self::Number(f64::from(n))
    }
}
/// A JS number, like every count and timestamp the daemon writes.
impl From<i64> for TomlValue {
    fn from(n: i64) -> Self {
        Self::Number(n as f64)
    }
}
impl From<usize> for TomlValue {
    fn from(n: usize) -> Self {
        Self::Number(n as f64)
    }
}
impl<T: Into<TomlValue>> From<Vec<T>> for TomlValue {
    fn from(a: Vec<T>) -> Self {
        Self::Array(a.into_iter().map(Into::into).collect())
    }
}
impl<T: Clone + Into<TomlValue>> From<&[T]> for TomlValue {
    fn from(a: &[T]) -> Self {
        Self::Array(a.iter().cloned().map(Into::into).collect())
    }
}

/// What `stringify` and `patch` take: a table, or JSON-like data that holds one. As with `Object.keys`, an array
/// counts as a table of its indices, a string as one of its characters, any other scalar as an empty one, and `null` is a
/// `TypeError`.
pub trait ToTomlTable {
    /// The table to write.
    fn to_toml_table(&self) -> Result<std::borrow::Cow<'_, TomlTable>>;
}
impl ToTomlTable for TomlTable {
    fn to_toml_table(&self) -> Result<std::borrow::Cow<'_, TomlTable>> {
        Ok(std::borrow::Cow::Borrowed(self))
    }
}
impl ToTomlTable for TomlValue {
    fn to_toml_table(&self) -> Result<std::borrow::Cow<'_, TomlTable>> {
        use std::borrow::Cow;
        Ok(match self {
            Self::Table(table) => Cow::Borrowed(table),
            Self::Null => return Err(Error::type_error("Cannot convert undefined or null to object")),
            Self::Array(items) => {
                Cow::Owned(items.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect())
            }
            Self::String(text) => {
                // Spread into UTF-16 units: half a pair cannot be written.
                if let Some(c) = text.chars().find(|c| c.len_utf16() == 2) {
                    let unit = c.encode_utf16(&mut [0; 2])[0];
                    return Err(Error::new(format!(
                        "String value contains a lone surrogate (U+{unit:04X}) at index 0. Unpaired surrogates are not \
                         Unicode scalar values and cannot be encoded as TOML."
                    )));
                }
                Cow::Owned(text.chars().enumerate().map(|(i, c)| (i.to_string(), c.to_string())).collect())
            }
            Self::Date(date) => Cow::Owned(date.own_properties()),
            _ => Cow::Owned(TomlTable::new()),
        })
    }
}
impl ToTomlTable for Map<String, Value> {
    fn to_toml_table(&self) -> Result<std::borrow::Cow<'_, TomlTable>> {
        Ok(std::borrow::Cow::Owned(self.clone().into()))
    }
}
impl ToTomlTable for Value {
    fn to_toml_table(&self) -> Result<std::borrow::Cow<'_, TomlTable>> {
        Ok(std::borrow::Cow::Owned(TomlValue::from(self).to_toml_table()?.into_owned()))
    }
}
