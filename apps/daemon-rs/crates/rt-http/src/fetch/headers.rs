//! `Headers` (`lib/web/fetch/headers.js`).
use crate::common::{HeaderValue, HeadersInit, HttpHeaders, is_http_token};
use indexmap::IndexMap;
use rt_core::{Error, Result};
use serde::ser::{Serialize, SerializeMap, Serializer};
use std::fmt;

/// `new Headers()`: names without regard to case, a repeated one joined with commas.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Headers {
    /// By lower-case name: the name as first given and its value.
    map: IndexMap<String, (String, String)>,
    cookies: Vec<String>,
    /// Those of an answer of `fetch`.
    pub(super) immutable: bool,
}

/// `webidl.converters.ByteString`.
pub(super) fn byte_string(text: &str) -> Result<()> {
    match text.encode_utf16().enumerate().find(|(_, c)| *c > 255) {
        None => Ok(()),
        Some((i, c)) => Err(Error::type_error(format!(
            "Cannot convert argument to a ByteString because the character at index {i} has a value of {c} which is greater than 255."
        ))),
    }
}
pub(super) fn valid_value(v: &str) -> bool {
    let blank = |c: char| c == '\t' || c == ' ';
    !v.starts_with(blank) && !v.ends_with(blank) && !v.contains(['\n', '\r', '\0'])
}
/// Name and value as they are kept, or what is wrong with them.
fn checked(call: &str, name: &str, value: &str) -> Result<String> {
    byte_string(name)?;
    byte_string(value)?;
    let value = value.trim_matches(['\n', '\r', '\t', ' ']);
    if !is_http_token(name) {
        return Err(Error::type_error(format!("{call}: \"{name}\" is an invalid header name.")));
    }
    if !valid_value(value) {
        return Err(Error::type_error(format!("{call}: \"{value}\" is an invalid header value.")));
    }
    Ok(value.to_string())
}

/// `webidl.converters.HeadersInit`: what is no byte string fails before anything else is looked at.
pub(super) fn byte_strings(init: &HeadersInit) -> Result<()> {
    let check = |(name, value): (&String, &HeaderValue)| byte_string(name).and_then(|()| byte_string(&value.to_string()));
    match init {
        HeadersInit::Object(o) => o.0.iter().try_for_each(check),
        HeadersInit::List(l) => l.iter().map(|(n, v)| (n, v)).try_for_each(check),
    }
}

impl Headers {
    /// `new Headers(init)`: pairs stand for an object, whose names are there once; [`HeadersInit::List`] repeats them.
    pub fn new(init: impl Into<HeadersInit>) -> Result<Self> {
        let (mut this, init) = (Self::default(), init.into());
        byte_strings(&init)?;
        this.fill(init)?;
        Ok(this)
    }
    pub(super) fn fill(&mut self, init: HeadersInit) -> Result<()> {
        for (name, value) in init.entries() {
            match value {
                HeaderValue::Many(all) if name.eq_ignore_ascii_case("set-cookie") => all.iter().try_for_each(|v| self.append(&name, v))?,
                v => self.append(&name, &v.to_string())?,
            }
        }
        Ok(())
    }
    fn writable(&self) -> Result<()> {
        if self.immutable { Err(Error::type_error("immutable")) } else { Ok(()) }
    }
    /// `append(name, value)`.
    pub fn append(&mut self, name: &str, value: &str) -> Result<()> {
        let value = checked("Headers.append", name, value)?;
        self.writable()?;
        self.add(name, &value);
        Ok(())
    }
    /// `set(name, value)`.
    pub fn set(&mut self, name: &str, value: &str) -> Result<()> {
        let value = checked("Headers.set", name, value)?;
        self.writable()?;
        self.put(name, &value);
        Ok(())
    }
    /// `delete(name)`.
    pub fn delete(&mut self, name: &str) -> Result<()> {
        checked("Headers.delete", name, "")?;
        self.writable()?;
        self.take(name);
        Ok(())
    }
    /// `get(name)`: `None` for null. A name that cannot be one is not there either.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.map.get(&name.to_lowercase()).map(|v| v.1.as_str())
    }
    /// `has(name)`.
    pub fn has(&self, name: &str) -> bool {
        self.map.contains_key(&name.to_lowercase())
    }
    /// `getSetCookie()`.
    pub fn get_set_cookie(&self) -> &[String] {
        &self.cookies
    }
    /// `[...headers]`, `headers.forEach`: names in lower case and in order, each `set-cookie` by itself.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        let mut all: Vec<_> = self.map.iter().map(|(k, v)| (k.as_str(), v.1.as_str())).collect();
        all.sort_unstable_by_key(|h| h.0);
        all.into_iter().flat_map(|(name, value)| if name == "set-cookie" { self.cookies.iter().map(|c| ("set-cookie", c.as_str())).collect() } else { vec![(name, value)] })
    }
    /// How many names there are.
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
    /// `HeadersList.append`: nothing is checked.
    pub(super) fn add(&mut self, name: &str, value: &str) {
        let key = name.to_lowercase();
        if key == "set-cookie" {
            self.cookies.push(value.to_string());
        }
        let between = if key == "cookie" { "; " } else { ", " };
        self.map.entry(key).and_modify(|h| h.1 = format!("{}{between}{value}", h.1)).or_insert_with(|| (name.to_string(), value.to_string()));
    }
    /// `HeadersList.set`.
    pub(super) fn put(&mut self, name: &str, value: &str) {
        let key = name.to_lowercase();
        if key == "set-cookie" {
            self.cookies = vec![value.to_string()];
        }
        self.map.insert(key, (name.to_string(), value.to_string()));
    }
    /// `HeadersList.delete`.
    pub(super) fn take(&mut self, name: &str) {
        let key = name.to_lowercase();
        if key == "set-cookie" {
            self.cookies.clear();
        }
        self.map.shift_remove(&key);
    }
    /// `HeadersList.entries`: as they are sent. Node puts them in an object, which has names that are array indexes first
    /// and takes no `__proto__`.
    pub(super) fn sent(&self) -> HeadersInit {
        let all = self.map.values().filter(|(name, _)| name != "__proto__").map(|(name, value)| (name.clone(), value.as_str().into()));
        let mut all: Vec<(String, HeaderValue)> = all.collect();
        all.sort_by_key(|(name, _)| rt_js::json::array_index(name).unwrap_or(u32::MAX));
        HeadersInit::List(all)
    }
}
/// `HeadersList.entriesList`, which `new Headers(headers)`, `fetch(url, { headers })` and `new Response(body, { headers })`
/// read: names as they were given, in the order they were, each `set-cookie` by itself.
impl From<&Headers> for HeadersInit {
    fn from(h: &Headers) -> Self {
        let mut all = vec![];
        for (key, (name, value)) in &h.map {
            if key == "set-cookie" {
                all.extend(h.cookies.iter().map(|c| (name.clone(), c.as_str().into())));
            } else {
                all.push((name.clone(), value.as_str().into()));
            }
        }
        Self::List(all)
    }
}
impl From<Headers> for HeadersInit {
    fn from(h: Headers) -> Self {
        (&h).into()
    }
}
impl fmt::Debug for Headers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.map.values().map(|(k, v)| (k, v))).finish()
    }
}
/// `Object.fromEntries(headers)`.
impl Serialize for Headers {
    fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(None)?;
        let mut all: Vec<_> = self.map.iter().collect();
        all.sort_unstable_by_key(|h| h.0);
        for (name, (_, value)) in all {
            m.serialize_entry(name, if name == "set-cookie" { self.cookies.last().unwrap_or(value) } else { value })?;
        }
        m.end()
    }
}
