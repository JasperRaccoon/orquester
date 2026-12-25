//! WHATWG `URL` and `URLSearchParams`, and `node:url`'s file helpers.
//! One difference from Node: a host with an `xn--` label that is no valid punycode is `Invalid URL` here, as the
//! standard says; Node lets it through (to a name that cannot resolve).
use rt_core::{Error, Result};
use serde::{Serialize, Serializer};
use std::fmt;

/// A parsed `URL`. `searchParams` is a copy here: change it, then `set_search_params`.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Url(::url::Url);

fn invalid(input: &str, base: Option<&str>) -> Error {
    let e = Error::type_error("Invalid URL").with_code("ERR_INVALID_URL").with_prop("input", input);
    match base {
        Some(b) => e.with_prop("base", b),
        None => e,
    }
}
impl Url {
    /// `new URL(input)`; `TypeError: Invalid URL`, code `ERR_INVALID_URL`, prop `input`.
    pub fn parse(input: &str) -> Result<Url> {
        ::url::Url::parse(input).map(Url).map_err(|_| invalid(input, None))
    }
    /// `new URL(input, base)`.
    pub fn parse_with_base(input: &str, base: &str) -> Result<Url> {
        ::url::Url::parse(base).and_then(|b| b.join(input)).map(Url).map_err(|_| invalid(input, Some(base)))
    }
    /// `new URL(input, base)` with a base already parsed.
    pub fn join(&self, input: &str) -> Result<Url> {
        self.0.join(input).map(Url).map_err(|_| invalid(input, Some(self.href())))
    }
    /// `URL.canParse(input)`.
    pub fn can_parse(input: &str) -> bool {
        ::url::Url::parse(input).is_ok()
    }
    /// `url.href`, `url.toString()`, `${url}`.
    pub fn href(&self) -> &str {
        self.0.as_str()
    }
    /// `url.origin`: `scheme://host[:port]`, or `"null"` for a scheme without one.
    pub fn origin(&self) -> String {
        ::url::quirks::origin(&self.0)
    }
    /// `url.protocol`, colon included.
    pub fn protocol(&self) -> &str {
        ::url::quirks::protocol(&self.0)
    }
    /// `url.username`.
    pub fn username(&self) -> &str {
        self.0.username()
    }
    /// `url.password`, `""` when absent.
    pub fn password(&self) -> &str {
        self.0.password().unwrap_or("")
    }
    /// `url.host`: name and non-default port.
    pub fn host(&self) -> &str {
        ::url::quirks::host(&self.0)
    }
    /// `url.hostname`; IPv6 keeps its brackets.
    pub fn hostname(&self) -> &str {
        ::url::quirks::hostname(&self.0)
    }
    /// `url.port`: `""` when it is the scheme's default.
    pub fn port(&self) -> &str {
        ::url::quirks::port(&self.0)
    }
    /// The port to connect to: the given one, else the scheme's default.
    pub fn port_or_default(&self) -> Option<u16> {
        self.0.port_or_known_default()
    }
    /// `url.pathname`.
    pub fn pathname(&self) -> &str {
        self.0.path()
    }
    /// `url.search`: `""`, or with its `?`.
    pub fn search(&self) -> &str {
        ::url::quirks::search(&self.0)
    }
    /// `url.hash`: `""`, or with its `#`.
    pub fn hash(&self) -> &str {
        ::url::quirks::hash(&self.0)
    }
    /// `url.searchParams`, as a copy.
    pub fn search_params(&self) -> UrlSearchParams {
        UrlSearchParams::parse(self.0.query().unwrap_or(""))
    }
    /// What `url.searchParams.set(..)` and the like do to the URL: writes the changed list back.
    pub fn set_search_params(&mut self, params: &UrlSearchParams) {
        let text = params.to_string();
        self.0.set_query((!text.is_empty()).then_some(&text));
    }
    /// `url.searchParams.set(name, value)`.
    pub fn set_param(&mut self, name: &str, value: &str) {
        let mut p = self.search_params();
        p.set(name, value);
        self.set_search_params(&p);
    }
    /// `url.searchParams.append(name, value)`.
    pub fn append_param(&mut self, name: &str, value: &str) {
        let mut p = self.search_params();
        p.append(name, value);
        self.set_search_params(&p);
    }
    /// `url.searchParams.delete(name)`.
    pub fn delete_param(&mut self, name: &str) {
        let mut p = self.search_params();
        p.delete(name);
        self.set_search_params(&p);
    }
    /// `url.protocol = value`; an unusable value changes nothing, as with every setter here.
    pub fn set_protocol(&mut self, value: &str) {
        let _ = ::url::quirks::set_protocol(&mut self.0, value);
    }
    /// `url.username = value`.
    pub fn set_username(&mut self, value: &str) {
        let _ = ::url::quirks::set_username(&mut self.0, value);
    }
    /// `url.password = value`.
    pub fn set_password(&mut self, value: &str) {
        let _ = ::url::quirks::set_password(&mut self.0, value);
    }
    /// `url.host = value`.
    pub fn set_host(&mut self, value: &str) {
        let _ = ::url::quirks::set_host(&mut self.0, value);
    }
    /// `url.hostname = value`.
    pub fn set_hostname(&mut self, value: &str) {
        let _ = ::url::quirks::set_hostname(&mut self.0, value);
    }
    /// `url.port = value`; `""` drops it.
    pub fn set_port(&mut self, value: &str) {
        let _ = ::url::quirks::set_port(&mut self.0, value);
    }
    /// `url.pathname = value`.
    pub fn set_pathname(&mut self, value: &str) {
        ::url::quirks::set_pathname(&mut self.0, value);
    }
    /// `url.search = value`, with or without its `?`; `""` drops it.
    pub fn set_search(&mut self, value: &str) {
        ::url::quirks::set_search(&mut self.0, value);
    }
    /// `url.hash = value`, with or without its `#`; `""` drops it.
    pub fn set_hash(&mut self, value: &str) {
        ::url::quirks::set_hash(&mut self.0, value);
    }
}
impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.href())
    }
}
impl fmt::Debug for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self.href())
    }
}
impl std::str::FromStr for Url {
    type Err = Error;
    fn from_str(s: &str) -> Result<Url> {
        Url::parse(s)
    }
}
/// `url.toJSON()`.
impl Serialize for Url {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.href())
    }
}

/// `URLSearchParams`: an ordered list of pairs. `to_string()` is the `application/x-www-form-urlencoded` text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UrlSearchParams(Vec<(String, String)>);
impl UrlSearchParams {
    /// `new URLSearchParams()`.
    pub fn new() -> Self {
        Self::default()
    }
    /// `new URLSearchParams(text)`, with or without a leading `?`.
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('?').unwrap_or(text);
        Self(::url::form_urlencoded::parse(text.as_bytes()).into_owned().collect())
    }
    /// `new URLSearchParams({ a: "1" })` and `new URLSearchParams([["a", "1"]])`.
    pub fn from_pairs<K: Into<String>, V: Into<String>>(pairs: impl IntoIterator<Item = (K, V)>) -> Self {
        Self(pairs.into_iter().map(|(k, v)| (k.into(), v.into())).collect())
    }
    /// `params.get(name)`: the first value, `None` for `null`.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }
    /// `params.getAll(name)`.
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.0.iter().filter(|(k, _)| k == name).map(|(_, v)| v.as_str()).collect()
    }
    /// `params.has(name)`.
    pub fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
    /// `params.set(name, value)`: replaces the first in place and drops the others, or appends.
    pub fn set(&mut self, name: &str, value: impl Into<String>) {
        match self.0.iter().position(|(k, _)| k == name) {
            None => self.append(name, value),
            Some(at) => {
                self.0[at].1 = value.into();
                let mut i = 0;
                self.0.retain(|(k, _)| {
                    i += 1;
                    i - 1 <= at || k != name
                });
            }
        }
    }
    /// `params.append(name, value)`.
    pub fn append(&mut self, name: &str, value: impl Into<String>) {
        self.0.push((name.to_owned(), value.into()));
    }
    /// `params.delete(name)`.
    pub fn delete(&mut self, name: &str) {
        self.0.retain(|(k, _)| k != name);
    }
    /// `params.sort()`: by name, stable.
    pub fn sort(&mut self) {
        self.0.sort_by(|a, b| crate::str16::compare(&a.0, &b.0));
    }
    /// `params.size`.
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    /// `for (const [name, value] of params)`.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }
}
impl fmt::Display for UrlSearchParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, (k, v)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str("&")?;
            }
            for part in ::url::form_urlencoded::byte_serialize(k.as_bytes()) {
                f.write_str(part)?;
            }
            f.write_str("=")?;
            for part in ::url::form_urlencoded::byte_serialize(v.as_bytes()) {
                f.write_str(part)?;
            }
        }
        Ok(())
    }
}

/// `fileURLToPath(url)` on POSIX, with Node's errors.
pub fn file_url_to_path(url: &str) -> Result<String> {
    let url = Url::parse(url)?;
    if url.protocol() != "file:" {
        return Err(Error::type_error("The URL must be of scheme file").with_code("ERR_INVALID_URL_SCHEME"));
    }
    if !url.hostname().is_empty() {
        return Err(Error::type_error(r#"File URL host must be "localhost" or empty on linux"#).with_code("ERR_INVALID_FILE_URL_HOST"));
    }
    if crate::re!("%2f", "i").test(url.pathname()) {
        return Err(Error::type_error("File URL path must not include encoded / characters").with_code("ERR_INVALID_FILE_URL_PATH").with_prop("input", url.href()));
    }
    crate::uri::decode_uri_component(url.pathname())
}
/// `pathToFileURL(path)` on POSIX: the absolute path as a `file:` URL (a relative one is resolved against the working directory).
pub fn path_to_file_url(path: &str) -> Url {
    let mut absolute = if path.starts_with('/') { String::new() } else { std::env::current_dir().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default() + "/" };
    absolute.push_str(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in absolute.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            p => parts.push(p),
        }
    }
    let mut out = String::from("file://");
    for p in &parts {
        out.push('/');
        for c in p.chars() {
            match c {
                '%' | '\\' | '\n' | '\r' | '\t' | '?' | '#' | '|' | '^' | '[' | ']' => out.push_str(&crate::uri::encode_uri_component(c.encode_utf8(&mut [0; 4]))),
                '~' => out.push_str("%7E"),
                _ => out.push(c),
            }
        }
    }
    if parts.is_empty() || path.ends_with('/') {
        out.push('/');
    }
    // Every byte that could make this fail has been escaped.
    Url::parse(&out).unwrap_or_else(|_| Url(::url::Url::from_directory_path("/").unwrap_or_else(|_| unreachable!())))
}
