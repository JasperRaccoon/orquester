//! The router: `find-my-way` 8 without constraints. Static segments win over parameters, those over the wildcard.
use indexmap::IndexMap;
use rt::{Error, Regex, Result, str16, uri};

/// What the router is made with (`FindMyWay(options)`).
#[derive(Clone, Debug)]
pub struct RouterOptions {
    pub ignore_trailing_slash: bool,
    pub ignore_duplicate_slashes: bool,
    /// UTF-16 units of one parameter; a longer one does not match. The wildcard has no limit.
    pub max_param_length: usize,
    pub case_sensitive: bool,
    /// `;` ends the path as `?` does.
    pub use_semicolon_delimiter: bool,
}
impl Default for RouterOptions {
    fn default() -> Self {
        Self { ignore_trailing_slash: false, ignore_duplicate_slashes: false, max_param_length: 100, case_sensitive: true, use_semicolon_delimiter: false }
    }
}

/// `httpMethods`: what a route may be declared for.
pub const HTTP_METHODS: [&str; 34] = [
    "ACL", "BIND", "CHECKOUT", "CONNECT", "COPY", "DELETE", "GET", "HEAD", "LINK", "LOCK", "M-SEARCH", "MERGE", "MKACTIVITY", "MKCALENDAR", "MKCOL",
    "MOVE", "NOTIFY", "OPTIONS", "PATCH", "POST", "PROPFIND", "PROPPATCH", "PURGE", "PUT", "REBIND", "REPORT", "SEARCH", "SOURCE", "SUBSCRIBE",
    "TRACE", "UNBIND", "UNLINK", "UNLOCK", "UNSUBSCRIBE",
];

#[derive(Clone)]
struct Route<T> {
    method: String,
    path: String,
    pattern: String,
    params: Vec<String>,
    store: T,
}
enum Kind {
    Static(String),
    Param { regex: Option<Box<Regex>>, suffix: Option<String> },
    Wildcard,
}
struct Node {
    kind: Kind,
    /// Where the route is in `routes`.
    route: Option<usize>,
    statics: Vec<(char, usize)>,
    params: Vec<usize>,
    wildcard: Option<usize>,
}
impl Node {
    fn new(kind: Kind) -> Self {
        Self { kind, route: None, statics: vec![], params: vec![], wildcard: None }
    }
    fn prefix(&self) -> &str {
        if let Kind::Static(p) = &self.kind { p } else { "" }
    }
}

/// A node still to try, and where the search was when it was passed over.
struct Brother {
    params: usize,
    index: usize,
    node: usize,
}

/// One segment of a declared path.
enum Part {
    Static(String),
    Param { regex: Option<Box<Regex>>, suffix: Option<String> },
    Wildcard,
}
struct Compiled {
    parts: Vec<Part>,
    params: Vec<String>,
    pattern: String,
}

/// What a lookup found.
#[derive(Clone, Debug, PartialEq)]
pub enum Found<T> {
    Route {
        store: T,
        /// Decoded parameters by name; the wildcard is `*`.
        params: IndexMap<String, String>,
        /// What came after `?` (or `#`), undecoded.
        querystring: String,
    },
    /// The url, as received: it is not valid percent-encoding.
    BadUrl(String),
    NotFound,
}

/// `FindMyWay`.
pub struct Router<T> {
    options: RouterOptions,
    nodes: Vec<Node>,
    trees: IndexMap<String, usize>,
    routes: Vec<Route<T>>,
}

fn assertion(message: &str) -> Error {
    Error::named("AssertionError", message).with_code("ERR_ASSERTION")
}

impl<T: Clone> Router<T> {
    pub fn new(options: RouterOptions) -> Self {
        Self { options, nodes: vec![], trees: IndexMap::new(), routes: vec![] }
    }

    /// `router.on(method, path, store)`: fails for a path that is not one, or for one already declared.
    pub fn on(&mut self, method: &str, path: &str, store: T) -> Result<()> {
        if let Some((full, short)) = optional_param(path)? {
            self.on(method, &full, store.clone())?;
            return self.on(method, if short.is_empty() { "/" } else { &short }, store);
        }
        self.add(method, &self.normalize(path), store)
    }
    /// `router.off(method, path)`.
    pub fn off(&mut self, method: &str, path: &str) -> Result<()> {
        if let Some((full, short)) = optional_param(path)? {
            self.off(method, &full)?;
            return self.off(method, &short);
        }
        let path = self.normalize(path);
        let routes = std::mem::take(&mut self.routes);
        self.nodes.clear();
        self.trees.clear();
        for r in routes.into_iter().filter(|r| r.method != method || r.path != path) {
            self.add(&r.method, &r.path, r.store)?;
        }
        Ok(())
    }
    /// `router.findRoute(method, path)`: the store of the route declared with this very pattern.
    pub fn find_route(&self, method: &str, path: &str) -> Option<&T> {
        let pattern = self.compile(path).ok()?.pattern;
        self.routes.iter().find(|r| r.method == method && r.pattern == pattern).map(|r| &r.store)
    }
    /// Every declared route: method and path.
    pub fn routes(&self) -> impl Iterator<Item = (&str, &str)> {
        self.routes.iter().map(|r| (r.method.as_str(), r.path.as_str()))
    }

    fn normalize(&self, path: &str) -> String {
        let mut path = path.to_string();
        if self.options.ignore_duplicate_slashes {
            path = remove_duplicate_slashes(&path);
        }
        if self.options.ignore_trailing_slash {
            path = trim_last_slash(&path).into();
        }
        path
    }
    fn node(&mut self, kind: Kind) -> usize {
        self.nodes.push(Node::new(kind));
        self.nodes.len() - 1
    }

    fn compile(&self, path: &str) -> Result<Compiled> {
        let at = |i: usize| path.as_bytes().get(i).copied();
        let fold = |text: &str| if self.options.case_sensitive { text.to_string() } else { text.to_lowercase() };
        let encode = |text: &str| text.replace("::", ":").replace('%', "%25");
        let (mut parts, mut params, mut pattern) = (vec![], vec![], String::new());
        let (mut start, mut i) = (0, 0);
        while i < path.len() {
            match (at(i), at(i + 1)) {
                (Some(b':'), Some(b':')) => {
                    i += 2;
                    continue;
                }
                (Some(b':'), _) => {}
                (Some(b'*'), _) => {
                    parts.push(Part::Static(encode(&fold(&path[start..i]))));
                    if i + 1 != path.len() {
                        return Err(Error::new("Wildcard must be the last character in the route"));
                    }
                    parts.push(Part::Wildcard);
                    params.push("*".into());
                    pattern.push_str(&path[start..]);
                    start = path.len();
                    break;
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
            parts.push(Part::Static(encode(&fold(&path[start..i]))));
            pattern.push_str(&path[start..=i]);
            // One node: `:name`, or several names with fixed text between them (`:file.:ext`, `:id(^\d+)`).
            let (mut is_regex, mut is_safe, mut backtrack, mut regexps) = (false, true, String::new(), String::new());
            let mut name_start = i + 1;
            let mut j = name_start;
            let suffix = loop {
                let c = at(j);
                let ends = matches!(c, None | Some(b'/'));
                let is_group = c == Some(b'(');
                let is_fixed = matches!(c, Some(b'-' | b'.'));
                if !(ends || is_group || is_fixed) {
                    j += 1;
                    continue;
                }
                params.push(path[name_start..j].to_string());
                is_regex |= is_group || is_fixed;
                if is_group {
                    let end = closing_parenthesis(path, j)?;
                    regexps.push_str(&trim_anchors(&path[j..=end]));
                    j = end + 1;
                    is_safe = true;
                } else {
                    if is_safe {
                        regexps.push_str("(.*?)");
                    } else {
                        regexps.push_str(&format!("({backtrack}|(?:(?!{backtrack}).)*)"));
                    }
                    is_safe = false;
                }
                let fixed_start = j;
                while let Some(c) = at(j) {
                    if c == b'/' {
                        break;
                    }
                    if c == b':' {
                        if at(j + 1) != Some(b':') {
                            break;
                        }
                        j += 1;
                    }
                    j += 1;
                }
                let fixed = encode(&path[fixed_start..j]);
                if !fixed.is_empty() {
                    backtrack = rt::regex::escape(&fixed);
                    regexps.push_str(&backtrack);
                }
                name_start = j + 1;
                if ends || matches!(at(j), None | Some(b'/')) {
                    break fixed;
                }
                j += 1;
            };
            if is_regex {
                pattern.push_str("()");
            }
            pattern.push_str(&suffix);
            let regex = is_regex.then(|| Regex::new(&format!("^{regexps}$"), "").map(Box::new)).transpose()?;
            parts.push(Part::Param { regex, suffix: (!suffix.is_empty()).then_some(suffix) });
            start = j;
            i = j;
        }
        if start < path.len() {
            parts.push(Part::Static(encode(&fold(&path[start..]))));
            pattern.push_str(&path[start..]);
        }
        let pattern = if pattern == "*" { "/*".into() } else { fold(&pattern) };
        Ok(Compiled { parts, params, pattern })
    }

    fn add(&mut self, method: &str, path: &str, store: T) -> Result<()> {
        if path.is_empty() {
            return Err(assertion("The path could not be empty"));
        }
        if !path.starts_with(['/', '*']) {
            return Err(assertion("The first character of a path should be `/` or `*`"));
        }
        if !HTTP_METHODS.contains(&method) {
            return Err(assertion(&format!("Method '{method}' is not an http method.")));
        }
        // Even a path that fails leaves its method known: from then on a bad url is told from an unknown one.
        let mut current = match self.trees.get(method) {
            Some(root) => *root,
            None => {
                let root = self.node(Kind::Static("/".into()));
                self.trees.insert(method.into(), root);
                root
            }
        };
        let compiled = self.compile(path)?;
        if self.routes.iter().any(|r| r.method == method && r.pattern == compiled.pattern) {
            return Err(Error::new(format!("Method '{method}' already declared for route '{}' with constraints '{{}}'", compiled.pattern)));
        }
        if path == "*" && !self.nodes[current].prefix().is_empty() {
            let root = self.node(Kind::Static(String::new()));
            self.nodes[root].statics.push(('/', current));
            self.trees.insert(method.into(), root);
            current = root;
        }
        // The root's own prefix is already behind.
        let mut skip = self.nodes[current].prefix().len();
        for part in compiled.parts {
            match part {
                Part::Static(text) => current = self.static_child(current, &text[std::mem::take(&mut skip).min(text.len())..]),
                Part::Param { regex, suffix } => current = self.param_child(current, regex, suffix),
                Part::Wildcard => {
                    current = match self.nodes[current].wildcard {
                        Some(w) => w,
                        None => {
                            let w = self.node(Kind::Wildcard);
                            self.nodes[current].wildcard = Some(w);
                            w
                        }
                    };
                }
            }
        }
        self.nodes[current].route = Some(self.routes.len());
        self.routes.push(Route { method: method.into(), path: path.into(), pattern: compiled.pattern, params: compiled.params, store });
        Ok(())
    }
    fn static_child(&mut self, parent: usize, path: &str) -> usize {
        let Some(label) = path.chars().next() else { return parent };
        let found = self.nodes[parent].statics.iter().position(|(c, _)| *c == label);
        let Some(at) = found else {
            let made = self.node(Kind::Static(path.into()));
            self.nodes[parent].statics.push((label, made));
            return made;
        };
        let child = self.nodes[parent].statics[at].1;
        let prefix = self.nodes[child].prefix().to_string();
        let common = prefix.char_indices().zip(path.chars()).find(|((_, a), b)| a != b).map_or(prefix.len().min(path.len()), |((i, _), _)| i);
        if common == prefix.len() {
            return self.static_child(child, &path[common..]);
        }
        let upper = self.node(Kind::Static(prefix[..common].into()));
        let rest = &prefix[common..];
        self.nodes[upper].statics.extend(rest.chars().next().map(|c| (c, child)));
        self.nodes[child].kind = Kind::Static(rest.into());
        self.nodes[parent].statics[at].1 = upper;
        self.static_child(upper, &path[common..])
    }
    fn param_child(&mut self, parent: usize, regex: Option<Box<Regex>>, suffix: Option<String>) -> usize {
        let same = |n: &Node| matches!(&n.kind, Kind::Param { regex: r, .. } if r.as_ref().map(|r| r.source()) == regex.as_ref().map(|r| r.source()));
        if let Some(p) = self.nodes[parent].params.iter().find(|p| same(&self.nodes[**p])) {
            return *p;
        }
        let made = self.node(Kind::Param { regex, suffix });
        let mut params = std::mem::take(&mut self.nodes[parent].params);
        params.push(made);
        // The plain parameter comes last; among the others, the longer fixed ending first.
        params.sort_by(|a, b| {
            use std::cmp::Ordering::{Equal, Greater, Less};
            let of = |n: usize| match &self.nodes[n].kind {
                Kind::Param { regex, suffix } => (regex.is_some(), suffix.as_deref()),
                _ => (false, None),
            };
            match (of(*a), of(*b)) {
                ((false, _), _) => Greater,
                (_, (false, _)) => Less,
                ((_, None), _) => Greater,
                (_, (_, None)) => Less,
                ((_, Some(a)), (_, Some(b))) if b.ends_with(a) => Greater,
                ((_, Some(a)), (_, Some(b))) if a.ends_with(b) => Less,
                _ => Equal,
            }
        });
        self.nodes[parent].params = params;
        made
    }

    fn static_match(&self, node: &Node, path: &str, index: usize) -> Option<usize> {
        let rest = path.get(index..)?;
        let label = rest.chars().next()?;
        let child = node.statics.iter().find(|(c, _)| *c == label)?.1;
        rest.starts_with(self.nodes[child].prefix()).then_some(child)
    }
    fn next_node(&self, node: usize, path: &str, index: usize, stack: &mut Vec<Brother>, params: usize) -> Option<usize> {
        let n = &self.nodes[node];
        match n.kind {
            Kind::Wildcard => None,
            Kind::Param { .. } => self.static_match(n, path, index),
            Kind::Static(_) => {
                let mut first_brother = 0;
                let next = match self.static_match(n, path, index) {
                    Some(s) => s,
                    None => {
                        first_brother = 1;
                        match n.params.first() {
                            Some(p) => *p,
                            None => return n.wildcard,
                        }
                    }
                };
                stack.extend(n.wildcard.map(|node| Brother { params, index, node }));
                stack.extend(n.params.iter().skip(first_brother).rev().map(|node| Brother { params, index, node: *node }));
                Some(next)
            }
        }
    }

    /// `router.find(method, url)`: `url` as received, query included.
    pub fn find(&self, method: &str, url: &str) -> Found<T> {
        let Some(root) = self.trees.get(method) else { return Found::NotFound };
        let mut path = if url.starts_with('/') { url.to_string() } else { rt::re!(r"^https?:\/\/.*?\/").replace(url, "/") };
        if self.options.ignore_duplicate_slashes {
            path = remove_duplicate_slashes(&path);
        }
        let Ok(Sanitized { path: decoded, querystring, decode_params }) = safe_decode_uri(&path, self.options.use_semicolon_delimiter) else {
            return Found::BadUrl(path);
        };
        let origin = if self.options.ignore_trailing_slash { trim_last_slash(&decoded).to_string() } else { decoded };
        let path = if self.options.case_sensitive { origin.clone() } else { origin.to_lowercase() };
        // Positions are bytes of `path`; one that folds to another length has none in `origin`.
        let origin = if origin.len() == path.len() { &origin } else { &path };
        let decode = |text: &str| if decode_params { safe_decode_uri_component(text) } else { text.to_string() };

        let mut current = *root;
        let mut index = self.nodes[current].prefix().len();
        let mut params: Vec<String> = vec![];
        let mut stack = vec![];
        loop {
            if let (true, Some(route)) = (index == path.len(), self.nodes[current].route) {
                let route = &self.routes[route];
                // A name without a value hides what an earlier parameter of that name got.
                let mut values = params.into_iter();
                let mut params = IndexMap::new();
                for name in &route.params {
                    match values.next() {
                        Some(value) => params.insert(name.clone(), value),
                        None => params.shift_remove(name),
                    };
                }
                return Found::Route { store: route.store.clone(), params, querystring };
            }
            let next = match self.next_node(current, &path, index, &mut stack, params.len()) {
                Some(n) => n,
                None => {
                    let Some(b) = stack.pop() else { return Found::NotFound };
                    index = b.index;
                    params.truncate(b.params);
                    b.node
                }
            };
            current = next;
            let regex = match &self.nodes[current].kind {
                Kind::Static(prefix) => {
                    index += prefix.len();
                    continue;
                }
                Kind::Wildcard => {
                    params.push(decode(origin.get(index..).unwrap_or_default()));
                    index = path.len();
                    continue;
                }
                Kind::Param { regex, .. } => regex,
            };
            let rest = origin.get(index..).unwrap_or_default();
            let end = rest.find('/').map_or(path.len(), |i| index + i);
            let param = decode(origin.get(index..end).unwrap_or_default());
            match regex {
                Some(regex) => {
                    let Some(m) = regex.exec(&param) else { continue };
                    for i in 1..m.len() {
                        let value = m.str(i);
                        if str16::len(value) > self.options.max_param_length {
                            return Found::NotFound;
                        }
                        params.push(value.into());
                    }
                }
                None if str16::len(&param) > self.options.max_param_length => return Found::NotFound,
                None => params.push(param),
            }
            index = end;
        }
    }
}

/// `/a/:id?` is two routes: with the parameter and without it.
fn optional_param(path: &str) -> Result<Option<(String, String)>> {
    let regex = rt::re!(r"(\/:[^\/()]*?)\?(\/?)");
    let Some(m) = regex.exec(path) else { return Ok(None) };
    if m.end() != path.len() {
        return Err(assertion("Optional Parameter needs to be the last parameter of the path"));
    }
    Ok(Some((regex.replace(path, "$1$2"), regex.replace(path, "$2"))))
}
fn trim_last_slash(path: &str) -> &str {
    if path.len() > 1 { path.strip_suffix('/').unwrap_or(path) } else { path }
}
fn remove_duplicate_slashes(path: &str) -> String {
    rt::re!(r"\/\/+", "g").replace(path, "/")
}
fn closing_parenthesis(path: &str, start: usize) -> Result<usize> {
    let bytes = path.as_bytes();
    let (mut depth, mut i) = (1, start + 1);
    while i < bytes.len() {
        match bytes[i] {
            // An escaped character counts for nothing.
            b'\\' => i += 1,
            b')' => depth -= 1,
            b'(' => depth += 1,
            _ => {}
        }
        if depth == 0 {
            return Ok(i);
        }
        i += 1;
    }
    Err(Error::type_error(format!("Invalid regexp expression in \"{path}\"")))
}
/// `trimRegExpStartAndEnd`: `^` after the opening parenthesis and `$` before the closing one go.
fn trim_anchors(group: &str) -> String {
    let inner = group.strip_prefix("(^").map_or_else(|| group.to_string(), |rest| format!("({rest}"));
    inner.strip_suffix("$)").map_or(inner.clone(), |rest| format!("{rest})"))
}

struct Sanitized {
    path: String,
    querystring: String,
    decode_params: bool,
}
/// What `decodeURIComponent` decodes and `decodeURI` leaves: `# $ & + , / : ; = ? @` and `%`.
fn component_char(high: Option<u8>, low: Option<u8>) -> Option<char> {
    Some(match (high?, low?.to_ascii_uppercase()) {
        (b'2', b'5') => '%',
        (b'2', b'3') => '#',
        (b'2', b'4') => '$',
        (b'2', b'6') => '&',
        (b'2', b'B') => '+',
        (b'2', b'C') => ',',
        (b'2', b'F') => '/',
        (b'3', b'A') => ':',
        (b'3', b'B') => ';',
        (b'3', b'D') => '=',
        (b'3', b'F') => '?',
        (b'4', b'0') => '@',
        _ => return None,
    })
}
/// Splits the query off and decodes the path, except the characters a parameter may hold encoded: a `%2F` does not
/// separate segments.
fn safe_decode_uri(url: &str, semicolon: bool) -> Result<Sanitized> {
    let mut path = url.to_string();
    let (mut querystring, mut decode, mut decode_params) = (String::new(), false, false);
    let mut i = 1;
    while let Some(c) = path.as_bytes().get(i).copied() {
        if c == b'%' {
            let (high, low) = (path.as_bytes().get(i + 1).copied(), path.as_bytes().get(i + 2).copied());
            match component_char(high, low) {
                None => decode = true,
                Some(c) => {
                    decode_params = true;
                    // `%25` is encoded once more, or it would be decoded twice.
                    if c == '%' {
                        decode = true;
                        path.insert_str(i + 1, "25");
                        i += 2;
                    }
                    i += 2;
                }
            }
        } else if c == b'?' || c == b'#' || (c == b';' && semicolon) {
            querystring = path.split_off(i + 1);
            path.truncate(i);
            break;
        }
        i += 1;
    }
    if decode {
        path = uri::decode_uri(&path)?;
    }
    Ok(Sanitized { path, querystring, decode_params })
}
fn safe_decode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let b = rest.as_bytes();
        match component_char(b.get(i + 1).copied(), b.get(i + 2).copied()) {
            Some(c) => {
                out.push(c);
                rest = &rest[i + 3..];
            }
            None => {
                out.push('%');
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}
