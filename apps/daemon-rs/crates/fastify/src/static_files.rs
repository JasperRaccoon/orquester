//! Files from disk: `@fastify/static` 7 over `@fastify/send` 2.
use crate::boot::Registration;
use crate::hooks::handler;
use crate::{Fastify, Payload, Reply, Request, Route, RouteOptions};
use rt::fs::{self, ReadStreamOptions, Stats};
use rt::num::{parse_int};
use rt::stream::PassThrough;
use rt::url::Url;
use rt::{Error, LocalBoxFuture, Result, date, path, re, spawn};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// What a path with a part that starts with a dot answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Dotfiles {
    /// The file.
    #[default]
    Allow,
    /// The not-found handler.
    Ignore,
    /// 403.
    Deny,
}
/// How a file is sent.
#[derive(Clone, Debug)]
pub struct SendOptions {
    /// `accept-ranges`, and `range` requests.
    pub accept_ranges: bool,
    /// `cache-control: public, max-age=…`.
    pub cache_control: bool,
    pub dotfiles: Dotfiles,
    /// `W/"<size>-<mtime>"`, in hexadecimal.
    pub etag: bool,
    /// Tried after a path without one: `html`.
    pub extensions: Vec<String>,
    /// `, immutable` after the `max-age`.
    pub immutable: bool,
    /// What a path that ends with `/` means: `index.html`. Empty: nothing.
    pub index: Vec<String>,
    pub last_modified: bool,
    /// `maxAge`, in milliseconds; a year at most.
    pub max_age: i64,
}
impl Default for SendOptions {
    fn default() -> Self {
        Self {
            accept_ranges: true,
            cache_control: true,
            dotfiles: Dotfiles::Allow,
            etag: true,
            extensions: vec![],
            immutable: false,
            index: vec!["index.html".into()],
            last_modified: true,
            max_age: 0,
        }
    }
}
/// `allowedPath(pathname, root, request)`: false answers with the not-found handler.
pub type AllowedPath = Rc<dyn Fn(&str, &str, &Request) -> bool>;
/// `setHeaders(reply, path, stat)`: for a file that exists, before the headers of its own; those it sets stay.
pub type SetHeaders = Rc<dyn Fn(&Reply, &str, &Stats)>;

/// `app.register(fastifyStatic, options)`'s options.
#[derive(Clone)]
pub struct StaticOptions {
    /// Absolute. A file missing from one is looked for in the next.
    pub root: Vec<String>,
    /// `/` by default; a `/` is added at its end.
    pub prefix: String,
    /// `prefixAvoidTrailingSlash`: it is not.
    pub prefix_avoid_trailing_slash: bool,
    /// False: only `sendFile`, no routes.
    pub serve: bool,
    /// True: `<prefix>*`. False: one route for each file there is at the start.
    pub wildcard: bool,
    /// `serveDotFiles`: without the wildcard, routes for those too.
    pub serve_dot_files: bool,
    /// A directory without its last `/` answers 301.
    pub redirect: bool,
    /// Sends `file.br` or `file.gz` to who takes them.
    pub pre_compressed: bool,
    pub allowed_path: Option<AllowedPath>,
    pub set_headers: Option<SetHeaders>,
    pub send: SendOptions,
}
impl Default for StaticOptions {
    fn default() -> Self {
        Self {
            root: vec![],
            prefix: "/".into(),
            prefix_avoid_trailing_slash: false,
            serve: true,
            wildcard: true,
            serve_dot_files: false,
            redirect: false,
            pre_compressed: false,
            allowed_path: None,
            set_headers: None,
            send: SendOptions::default(),
        }
    }
}

/// `app.register(fastifyStatic, options)`, once it loaded: what `sendFile` needs.
pub(crate) type Statics = RefCell<Option<Rc<StaticOptions>>>;

impl Fastify {
    /// `app.register(fastifyStatic, options)`: the files under `root`, and [`Reply::send_file`].
    pub fn register_static(&self, options: StaticOptions) -> Registration {
        self.register_plugin("@fastify/static", move |app| async move { plugin(&app, options) })
    }
}
impl Reply {
    /// `reply.sendFile(path)`: a file of the static plugin's root, or the not-found handler. What `return
    /// reply.sendFile(…)` answers.
    pub fn send_file(&self, file: &str) -> Result<Payload> {
        self.send_file_from(file, None, None)
    }
    /// `reply.sendFile(path, root, options)`.
    pub fn send_file_from(&self, file: &str, root: Option<&str>, options: Option<SendOptions>) -> Result<Payload> {
        let Some(o) = self.server().shared().statics.borrow().clone() else {
            return Err(Error::type_error("reply.sendFile is not a function"));
        };
        let roots = root.map_or_else(|| o.root.clone(), |r| vec![r.to_string()]);
        let send = options.unwrap_or_else(|| o.send.clone());
        let pump = Pump { reply: self.clone(), o, roots, send };
        let file = file.to_string();
        spawn(async move { pump.run(file, 0, vec![], true).await }).detach();
        Ok(Payload::Reply)
    }
}

fn plugin(app: &Fastify, mut o: StaticOptions) -> Result<()> {
    check_roots(app, &o.root)?;
    let given = o.prefix.clone();
    if !o.prefix_avoid_trailing_slash && !o.prefix.ends_with('/') {
        o.prefix.push('/');
    }
    let o = Rc::new(o);
    if app.shared().statics.borrow().is_some() {
        return Err(crate::fst_err_dec_already_present("sendFile"));
    }
    *app.shared().statics.borrow_mut() = Some(o.clone());
    if !o.serve {
        return Ok(());
    }
    let this = app.clone();
    let options = RouteOptions::default().error_handler(move |error, request, reply| {
        let this = this.clone();
        async move {
            if error.code() == Some("ERR_STREAM_PREMATURE_CLOSE") {
                request.raw().destroy();
                return Ok(Payload::Pending);
            }
            (this.error_handler_chain().func)(error, request, reply).await
        }
    });
    let serve = |url: String, file: Option<(String, String)>| {
        let o = o.clone();
        let run = move |request: Request, reply: Reply| {
            let (file, roots) = match &file {
                Some((file, root)) => (file.clone(), vec![root.clone()]),
                None => (format!("/{}", request.param("*")), o.root.clone()),
            };
            let pump = Pump { reply, roots, send: o.send.clone(), o: o.clone() };
            async move {
                pump.run(file, 0, vec![], true).await;
                Ok(Payload::Pending)
            }
        };
        let method = vec!["HEAD".into(), "GET".into()];
        app.try_route(Route { method, url, handler: Some(handler(run)), options: options.clone(), ..Default::default() })
    };
    if o.wildcard {
        serve(format!("{}*", o.prefix), None)?;
        if o.redirect && o.prefix != given {
            app.get_with(&given, options.clone(), |request, reply| async move { reply.redirect_with(&redirect_url(&request.raw().url())?, 301) });
        }
        return Ok(());
    }
    let (mut routes, mut indexes) = (HashSet::new(), indexmap::IndexMap::new());
    for root in &o.root {
        let root = if root.ends_with('/') { root.clone() } else { format!("{root}/") };
        let mut files = vec![];
        list(&root, "", o.serve_dot_files, &mut vec![], &mut files);
        for file in files {
            let route = format!("{}{file}", o.prefix);
            if !routes.insert(route.clone()) {
                continue;
            }
            serve(route.clone(), Some((format!("/{file}"), root.clone())))?;
            let name = path::basename(&route);
            if o.send.index.contains(&name) && !indexes.contains_key(&name) {
                indexes.insert(path::dirname(&route), root.clone());
            }
        }
    }
    for (dir, root) in indexes {
        let pathname = if dir.ends_with('/') { dir } else { format!("{dir}/") };
        let file = format!("/{}", pathname.replacen(&o.prefix, "", 1));
        if o.redirect {
            serve(pathname.trim_end_matches('/').into(), Some((file.trim_end_matches('/').into(), root.clone())))?;
        }
        serve(pathname, Some((file, root)))?;
    }
    Ok(())
}
/// `glob("**/**", { follow: true, nodir: true, dot })`.
fn list(root: &str, dir: &str, dot: bool, above: &mut Vec<String>, files: &mut Vec<String>) {
    let here = format!("{root}{dir}");
    let Ok(real) = fs::sync::realpath(&here) else { return };
    // A link back to a directory it is in.
    if above.contains(&real) {
        return;
    }
    above.push(real);
    let mut names = fs::sync::readdir(&here).unwrap_or_default();
    names.sort();
    for name in names.into_iter().filter(|n| dot || !n.starts_with('.')) {
        let file = format!("{dir}{name}");
        match fs::sync::stat(&format!("{root}{file}")) {
            Ok(s) if s.is_directory() => list(root, &format!("{file}/"), dot, above, files),
            Ok(_) => files.push(file),
            Err(_) => {}
        }
    }
    above.pop();
}
fn check_roots(app: &Fastify, roots: &[String]) -> Result<()> {
    if roots.is_empty() {
        return Err(Error::new("\"root\" option is required"));
    }
    if roots.iter().collect::<HashSet<_>>().len() != roots.len() {
        return Err(Error::new("\"root\" option array contains one or more duplicate paths"));
    }
    for root in roots {
        if !path::is_absolute(root) {
            return Err(Error::new("\"root\" option must be an absolute path"));
        }
        match fs::sync::stat(root) {
            Ok(s) if s.is_directory() => {}
            Ok(_) => return Err(Error::new("\"root\" option must point to a directory")),
            Err(e) if e.code() == Some("ENOENT") => app.log().warn(&format!("\"root\" path \"{root}\" must exist")),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// `pumpSendToReply(request, reply, pathname, rootPath, …)`.
#[derive(Clone)]
struct Pump {
    reply: Reply,
    o: Rc<StaticOptions>,
    roots: Vec<String>,
    send: SendOptions,
}
/// What `send` tells before it answers.
enum Sent {
    /// Answered, or being so.
    Done,
    /// The path is a directory's.
    Directory,
    Failed(Error),
}
impl Pump {
    /// `offset` is the root to look in, `tried` the encodings that had no file.
    fn run(&self, pathname: String, offset: usize, tried: Vec<Option<&'static str>>, own_options: bool) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            let (o, reply) = (&self.o, &self.reply);
            let request = reply.request();
            let root = self.roots.get(offset).cloned().unwrap_or_default();
            // A second try has the plugin's options, not the call's.
            let send = if own_options { &self.send } else { &o.send };
            let not_found = || crate::reply::report(reply.call_not_found().map(|_| ()));
            if o.allowed_path.as_ref().is_some_and(|f| !f(&pathname, &root, request)) {
                return not_found();
            }
            let asked = pathname.clone();
            let (mut pathname, mut file, mut encoding, mut tried) = (pathname.clone(), pathname, None, tried);
            if o.pre_compressed {
                encoding = accepted(request, &tried);
                if let Some(e) = encoding {
                    let ext = match e {
                        "br" => "br",
                        "gzip" => "gz",
                        // `deflate` has none.
                        _ => "undefined",
                    };
                    if pathname.ends_with('/') {
                        let Some(index) = index_file(&pathname, &root, &send.index) else { return not_found() };
                        pathname = index;
                        file = format!("{file}{pathname}.{ext}");
                    } else {
                        file = format!("{pathname}.{ext}");
                    }
                }
            }
            let reads = Reads { pump: self, asked: &pathname, offset, send, encoding: encoding.map(|e| (e, content_type(&pathname))) };
            match reads.pipe(&file, &root).await {
                Sent::Done => {}
                Sent::Directory if o.redirect => {
                    let sent = redirect_url(&request.raw().url()).and_then(|url| reply.redirect_with(&url, 301));
                    crate::reply::report(sent.or_else(|e| reply.send(e)).map(|_| ()));
                }
                Sent::Directory => {
                    if !pathname.ends_with('/') && index_file(&pathname, &root, &send.index).is_some() {
                        return self.run(format!("{pathname}/"), 0, tried, false).await;
                    }
                    not_found();
                }
                Sent::Failed(e) if e.code() == Some("ENOENT") => {
                    if o.pre_compressed && encoding.is_some() && index_file(&pathname, &root, &send.index).is_some() {
                        return self.run(format!("{pathname}/"), 0, tried, false).await;
                    }
                    if offset + 1 < self.roots.len() {
                        return self.run(pathname, offset + 1, vec![], false).await;
                    }
                    if o.pre_compressed && !tried.contains(&encoding) {
                        tried.push(encoding);
                        return self.run(asked, offset, tried, false).await;
                    }
                    not_found();
                }
                Sent::Failed(e) if e.prop("status").and_then(rt::json::num) == Some(404.0) => not_found(),
                Sent::Failed(e) => crate::reply::report(reply.send(e).map(|_| ())),
            }
        })
    }
}

/// `createError(status)` of `http-errors`.
fn http_error(status: i64) -> Error {
    http_error_with(status, Error::named)
}
fn http_error_with(status: i64, new: impl FnOnce(&'static str, &'static str) -> Error) -> Error {
    let (name, message) = match status {
        400 => ("BadRequestError", "Bad Request"),
        403 => ("ForbiddenError", "Forbidden"),
        404 => ("NotFoundError", "Not Found"),
        412 => ("PreconditionFailedError", "Precondition Failed"),
        _ => ("RangeNotSatisfiableError", "Range Not Satisfiable"),
    };
    new(name, message).with_prop("status", status).with_prop("statusCode", status).with_prop("expose", true).inherited()
}
/// `onStatError(error)`: 404 for a path that cannot be one.
fn stat_error(error: Error) -> Error {
    let status = if matches!(error.code(), Some("ENAMETOOLONG" | "ENOTDIR" | "ENOENT")) { 404 } else { 500 };
    error.with_prop("expose", false).with_prop("status", status).with_prop("statusCode", status)
}

/// `SendStream`.
struct Reads<'a> {
    pump: &'a Pump,
    /// The path of the URL, and the root it is looked for in.
    asked: &'a str,
    offset: usize,
    send: &'a SendOptions,
    /// Of a compressed file: its encoding, and the type of the file it stands for.
    encoding: Option<(&'static str, String)>,
}
impl Reads<'_> {
    fn header(&self, name: &str) -> Option<String> {
        self.pump.reply.get_header(name).map(|v| v.to_string())
    }
    fn asked(&self, name: &str) -> Option<String> {
        self.pump.reply.request().header(name)
    }
    async fn pipe(&self, pathname: &str, root: &str) -> Sent {
        if pathname.contains('\0') {
            return Sent::Failed(http_error(400));
        }
        let mut path = pathname.to_string();
        if !path.is_empty() {
            path = path::normalize(&format!("./{path}"));
        }
        if re!(r"(?:^|[\\/])\.\.(?:[\\/]|$)").test(&path) {
            return Sent::Failed(http_error(403));
        }
        let has_dot_file = path.split('/').any(|p| p.starts_with('.') && p.len() != 1);
        let path = path::join(&[&path::resolve(&[root]), &path]);
        match self.send.dotfiles {
            Dotfiles::Deny if has_dot_file => return Sent::Failed(http_error(403)),
            Dotfiles::Ignore if has_dot_file => return Sent::Failed(http_error(404)),
            _ => {}
        }
        let index = !self.send.index.is_empty() && pathname.ends_with('/');
        let mut error = None;
        if !index {
            match fs::stat(&path).await {
                Ok(s) if s.is_directory() => return Sent::Directory,
                Ok(s) => return self.send(&path, &s),
                Err(e) if e.code() == Some("ENOENT") && path::extname(&path).is_empty() && !path.ends_with('/') => error = Some(e),
                Err(e) => return Sent::Failed(stat_error(e)),
            }
        }
        let names: Vec<String> = if index {
            self.send.index.iter().map(|i| path::join(&[&path, i])).collect()
        } else {
            self.send.extensions.iter().map(|e| format!("{path}.{e}")).collect()
        };
        for file in names {
            match fs::stat(&file).await {
                Ok(s) if s.is_directory() => error = None,
                Ok(s) => return self.send(&file, &s),
                Err(e) => error = Some(e),
            }
        }
        Sent::Failed(error.map_or_else(|| http_error(404), stat_error))
    }

    fn send(&self, path: &str, stat: &Stats) -> Sent {
        let reply = &self.pump.reply;
        self.set_headers(path, stat);
        if self.header("content-type").is_none_or(|t| t.is_empty()) {
            reply.header("content-type", content_type(path));
        }
        let conditions = ["if-match", "if-unmodified-since", "if-none-match", "if-modified-since"];
        if conditions.iter().any(|h| self.asked(h).is_some_and(|v| !v.is_empty())) {
            if self.precondition_failed() {
                return Sent::Failed(http_error(412));
            }
            let status = reply.status_code();
            if ((200..300).contains(&status) || status == 304) && self.not_modified() {
                // The headers of the file stay: the plugin's response cannot remove any.
                reply.code(304);
                self.end(Some(""));
                return Sent::Done;
            }
        }
        let (mut offset, mut len) = (0, stat.size);
        let range = self.asked("range").filter(|r| self.send.accept_ranges && re!(r"^ *bytes=").test(r));
        if let Some(range) = range.filter(|_| self.range_is_fresh()) {
            match parse_bytes_range(len, &range).as_slice() {
                [] => {
                    let range = format!("bytes */{len}");
                    reply.header("content-range", range.as_str());
                    return Sent::Failed(http_error_with(416, |name, message| Error::named(name, message).with_prop("headers", serde_json::json!({ "Content-Range": range }))));
                }
                [(start, end)] => {
                    reply.code(206).header("content-range", format!("bytes {start}-{end}/{len}"));
                    offset = *start;
                    len = end - start + 1;
                }
                // Several are answered with the whole file.
                _ => {}
            }
        }
        reply.header("content-length", len);
        if reply.request().method() == "HEAD" {
            self.end(None);
            return Sent::Done;
        }
        self.stream(path, offset, offset.max(offset + len - 1));
        Sent::Done
    }
    /// The answer without a file; `flushed` is what goes first, when it is a 304.
    fn end(&self, flushed: Option<&str>) {
        let reply = &self.pump.reply;
        if let Some(text) = flushed {
            crate::reply::report(reply.send(text).map(|_| ()));
        }
        if reply.request().method() == "HEAD" {
            crate::reply::report(reply.send(()).map(|_| ()));
        }
    }
    fn stream(&self, path: &str, start: i64, end: i64) {
        let reply = &self.pump.reply;
        if let Some((encoding, kind)) = &self.encoding {
            reply.header("content-type", kind.as_str()).header("content-encoding", *encoding);
        }
        let file = fs::create_read_stream(path, ReadStreamOptions { start: Some(start), end: Some(end), ..Default::default() });
        let body = PassThrough::new();
        crate::reply::report(reply.send(Payload::Stream(body.as_readable().clone())).map(|_| ()));
        file.pipe(&*body);
        let open = file.downgrade();
        body.once_close(move || {
            if let Some(f) = open.upgrade() {
                f.destroy();
            }
        });
        let (pump, asked, offset, reply) = (self.pump.clone(), self.asked.to_string(), self.offset, reply.clone());
        file.once_error(move |e| {
            // The file went away since it was looked at: the next root may have it.
            if e.code() == Some("ENOENT") && offset + 1 < pump.roots.len() {
                let (pump, asked) = (pump.clone(), asked.clone());
                return spawn(async move { pump.run(asked, offset + 1, vec![], false).await }).detach();
            }
            let missing = matches!(e.code(), Some("ENAMETOOLONG" | "ENOTDIR" | "ENOENT"));
            crate::reply::report(if missing { reply.call_not_found() } else { reply.send(stat_error(e.clone())) }.map(|_| ()));
        });
    }
    fn set_headers(&self, path: &str, stat: &Stats) {
        let (reply, o) = (&self.pump.reply, self.send);
        if let Some(f) = &self.pump.o.set_headers {
            f(reply, path, stat);
        }
        let set = |on: bool, name: &str, value: &dyn Fn() -> String| {
            if on && self.header(name).is_none_or(|v| v.is_empty()) {
                reply.header(name, value());
            }
        };
        set(o.accept_ranges, "accept-ranges", &|| "bytes".into());
        let age = o.max_age.clamp(0, 60 * 60 * 24 * 365 * 1000) / 1000;
        set(o.cache_control, "cache-control", &|| format!("public, max-age={age}{}", if o.immutable { ", immutable" } else { "" }));
        set(o.last_modified, "last-modified", &|| date::Date::from_ms(stat.mtime.date()).to_utc_string());
        set(o.etag, "etag", &|| format!("W/\"{:x}-{}\"", stat.size, rt::num::to_string_radix(stat.mtime.date() as f64, 16)));
    }

    /// `isNotModifiedFailure`: the client has this very file.
    fn not_modified(&self) -> bool {
        if self.asked("cache-control").is_some_and(|c| c.contains("no-cache")) {
            return false;
        }
        if let Some(tags) = self.asked("if-none-match") {
            return tags == "*" || self.header("etag").is_some_and(|etag| has_tag(&tags, &etag));
        }
        let Some(since) = self.asked("if-modified-since") else { return false };
        self.header("last-modified").is_none_or(|m| date::parse(&m) <= date::parse(&since))
    }
    fn precondition_failed(&self) -> bool {
        if let Some(tags) = self.asked("if-match").filter(|t| !t.is_empty() && t != "*")
            && !self.header("etag").is_some_and(|etag| has_tag(&tags, &etag))
        {
            return true;
        }
        let since = self.asked("if-unmodified-since").map_or(f64::NAN, |s| date::parse(&s));
        let modified = self.header("last-modified").map_or(f64::NAN, |m| date::parse(&m));
        !since.is_nan() && (modified.is_nan() || modified > since)
    }
    fn range_is_fresh(&self) -> bool {
        let Some(range) = self.asked("if-range") else { return true };
        if range.contains('"') {
            return self.header("etag").is_some_and(|etag| !etag.is_empty() && range.contains(&etag));
        }
        let since = date::parse(&range);
        let modified = self.header("last-modified").map_or(f64::NAN, |m| date::parse(&m));
        !since.is_nan() && (modified.is_nan() || modified <= since)
    }
}

/// `parseTokenList`, looking for a tag, weak or not.
fn has_tag(list: &str, etag: &str) -> bool {
    list.split(',').map(|t| t.trim_matches(' ')).any(|t| !t.is_empty() && (t == etag || etag.strip_prefix("W/") == Some(t)))
}
/// `parseBytesRange(size, header)`: `(start, end)`, those that touch in one.
fn parse_bytes_range(size: i64, header: &str) -> Vec<(i64, i64)> {
    let mut ranges: Vec<(i64, i64, usize)> = vec![];
    let list = header.split_once('=').map_or(header, |(_, l)| l);
    let index_of = |c: char, from: usize| list.get(from..).and_then(|rest| rest.find(c)).map(|i| i + from);
    let mut from = 0;
    while from <= list.len() {
        // Without a dash of its own a part has the next one's, and the last part what `slice(…, -1)` makes of it.
        let (dash, comma) = (index_of('-', from), index_of(',', from).unwrap_or(list.len()));
        let start = list.get(from..dash.unwrap_or(list.len().saturating_sub(1))).unwrap_or_default();
        let end = list.get(dash.map_or(0, |d| d + 1)..comma).unwrap_or_default();
        from = comma + 1;
        let (start, end) = (parse_int(start, 10), parse_int(end, 10));
        let last = size as f64 - 1.0;
        let (start, end) = if start.is_nan() { (size as f64 - end, last) } else if end.is_nan() { (start, last) } else { (start, end.min(last)) };
        if start > -1.0 && start <= end {
            ranges.push((start as i64, end as i64, ranges.len()));
        }
    }
    ranges.sort_by_key(|r| r.0);
    let mut merged: Vec<(i64, i64, usize)> = vec![];
    for r in ranges {
        match merged.last_mut() {
            Some(current) if r.0 <= current.1 + 1 => {
                if r.1 > current.1 {
                    current.1 = r.1;
                    current.2 = current.2.min(r.2);
                }
            }
            _ => merged.push(r),
        }
    }
    merged.sort_by_key(|r| r.2);
    merged.into_iter().map(|(s, e, _)| (s, e)).collect()
}

/// `mime.getType(path)`.
fn mime_type(path: &str) -> Option<&'static str> {
    thread_local!(static TYPES: HashMap<&'static str, &'static str> =
        include_str!("mime.txt").lines().filter_map(|l| l.split_once(' ')).collect());
    let last = path.rsplit(['/', '\\']).next().unwrap_or(path).to_lowercase();
    let ext = last.rsplit('.').next().unwrap_or(&last);
    let (has_path, has_dot) = (last.len() < path.len(), ext.len() + 1 < last.len());
    TYPES.with(|t| t.get(ext).copied()).filter(|_| has_dot || !has_path)
}
/// `getContentType(path)`.
fn content_type(path: &str) -> String {
    let kind = mime_type(path).unwrap_or("application/octet-stream");
    let is_text = (kind.len() > 21 && kind.starts_with("application/javascript"))
        || (kind.len() > 14 && kind.starts_with("application/json"))
        || (kind.len() > 5 && kind.starts_with("text/"));
    if is_text { format!("{kind}; charset=UTF-8") } else { kind.into() }
}
/// `findIndexFile(pathname, root, indexFiles)`.
fn index_file(pathname: &str, root: &str, names: &[String]) -> Option<String> {
    names.iter().find(|n| fs::sync::stat(&path::join(&[root, pathname, n])).is_ok_and(|s| !s.is_directory())).cloned()
}
/// `getRedirectUrl(url)`: the path with one leading and one trailing `/`.
fn redirect_url(url: &str) -> Result<String> {
    let url = format!("/{}", url.trim_start_matches(['/', '\\']));
    let Ok(parsed) = Url::parse_with_base(&url, "http://localhost.com/") else {
        return Err(Error::new(format!("Invalid redirect URL: {url}")).with_prop("statusCode", 400));
    };
    let path = parsed.pathname();
    Ok(format!("{path}{}{}", if path.ends_with('/') { "" } else { "/" }, parsed.search()))
}

/// `getEncodingHeader`: the best of `br`, `gzip` and `deflate` not tried yet.
fn accepted(request: &Request, tried: &[Option<&'static str>]) -> Option<&'static str> {
    let header = request.header("accept-encoding")?.to_lowercase().replace('*', "gzip");
    let left: Vec<&'static str> = ["br", "gzip", "deflate"].into_iter().filter(|e| !tried.contains(&Some(e))).collect();
    negotiate(&header, &left)
}
/// `negotiate(header, supportedValues)` of `@fastify/accept-negotiator`.
pub(crate) fn negotiate(header: &str, supported: &[&'static str]) -> Option<&'static str> {
    #[derive(PartialEq)]
    enum State {
        Begin,
        Token,
        Quality,
    }
    let mut best: Option<&'static str> = None;
    let (mut best_priority, mut best_quality) = (usize::MAX, 0.0);
    let mut matched = |name: &str, quality: f64| {
        if quality == 0.0 || best_quality > quality {
            return false;
        }
        let Some(priority) = supported.iter().position(|s| *s == name) else { return false };
        if priority == 0 && quality == 1.0 || best_quality < quality || best_priority > priority {
            best = supported.get(priority).copied();
            (best_priority, best_quality) = (priority, quality);
        }
        priority == 0 && quality == 1.0
    };
    let of = |q: &str| Some(rt::num::parse_float(q)).filter(|n| !n.is_nan()).unwrap_or(0.0);
    let (mut name, mut quality, mut state, mut before) = (String::new(), String::new(), State::Begin, '\0');
    for c in header.chars() {
        let last = std::mem::replace(&mut before, c);
        match c {
            ' ' | '\t' => {}
            ';' => {
                if state == State::Token {
                    state = State::Quality;
                    quality.clear();
                }
            }
            ',' => {
                let q = if state == State::Token { 1.0 } else { of(&quality) };
                if state != State::Begin && matched(&name, q) {
                    return best;
                }
                if state != State::Begin {
                    state = State::Begin;
                    name.clear();
                    quality.clear();
                }
            }
            'q' | '=' if state == State::Quality => {}
            '.' | '0'..='9' if state == State::Quality => quality.push(c),
            _ if state == State::Begin => {
                state = State::Token;
                name.push(c);
            }
            _ if state == State::Token => {
                if last == ' ' || last == '\t' {
                    name.clear();
                }
                name.push(c);
            }
            _ => {
                if matched(&name, of(&quality)) {
                    return best;
                }
                state = State::Begin;
                name = c.into();
                quality.clear();
            }
        }
    }
    match state {
        State::Token => matched(&name, 1.0),
        State::Quality => matched(&name, of(&quality)),
        State::Begin => false,
    };
    best
}
