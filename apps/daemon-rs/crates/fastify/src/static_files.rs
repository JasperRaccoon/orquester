//! Files from disk: `@fastify/static` 7 over `@fastify/send` 2.
use crate::boot::Registration;
use crate::hooks::handler;
use crate::{Fastify, Payload, Reply, Request, Route, RouteOptions};
use rt::fs::{self, ReadStreamOptions, Stats};
use rt::num::parse_int;
use rt::stream::PassThrough;
use rt::{Error, LocalBoxFuture, Result, date, path, re, spawn};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// What a path that ends with `/` means.
const INDEX: &str = "index.html";

/// `allowedPath(pathname, root, request)`: false answers with the not-found handler.
pub type AllowedPath = Rc<dyn Fn(&str, &str, &Request) -> bool>;
/// `setHeaders(reply, path, stat)`: for a file that exists, before the headers of its own; those it sets stay.
pub type SetHeaders = Rc<dyn Fn(&Reply, &str, &Stats)>;

/// `app.register(fastifyStatic, options)`'s options. The files are under `/`, and a path that ends with `/` is its `index.html`.
#[derive(Clone, Default)]
pub struct StaticOptions {
    /// Absolute. A file missing from one is looked for in the next.
    pub root: Vec<String>,
    pub allowed_path: Option<AllowedPath>,
    pub set_headers: Option<SetHeaders>,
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
        let Some(o) = self.server().shared().statics.borrow().clone() else {
            return Err(Error::type_error("reply.sendFile is not a function"));
        };
        let pump = Pump { reply: self.clone(), o };
        let file = file.to_string();
        spawn(async move { pump.run(file, 0).await }).detach();
        Ok(Payload::Reply)
    }
}

fn plugin(app: &Fastify, o: StaticOptions) -> Result<()> {
    check_roots(app, &o.root)?;
    let o = Rc::new(o);
    if app.shared().statics.borrow().is_some() {
        return Err(crate::fst_err_dec_already_present("sendFile"));
    }
    *app.shared().statics.borrow_mut() = Some(o.clone());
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
    let run = move |request: Request, reply: Reply| {
        let pump = Pump { reply, o: o.clone() };
        async move {
            pump.run(format!("/{}", request.param("*")), 0).await;
            Ok(Payload::Pending)
        }
    };
    let method = vec!["HEAD".into(), "GET".into()];
    app.try_route(Route { method, url: "/*".into(), handler: Some(handler(run)), options, ..Default::default() })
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
    /// `offset` is the root to look in.
    fn run(&self, pathname: String, offset: usize) -> LocalBoxFuture<'_, ()> {
        Box::pin(async move {
            let (o, reply) = (&self.o, &self.reply);
            let root = o.root.get(offset).cloned().unwrap_or_default();
            let not_found = || crate::reply::report(reply.call_not_found().map(|_| ()));
            if o.allowed_path.as_ref().is_some_and(|f| !f(&pathname, &root, reply.request())) {
                return not_found();
            }
            let reads = Reads { pump: self, pathname: &pathname, offset };
            match reads.pipe(&root).await {
                Sent::Done => {}
                Sent::Directory => {
                    if has_index(&pathname, &root) {
                        return self.run(format!("{pathname}/"), 0).await;
                    }
                    not_found();
                }
                Sent::Failed(e) if e.code() == Some("ENOENT") && offset + 1 < o.root.len() => self.run(pathname, offset + 1).await,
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
    pathname: &'a str,
    offset: usize,
}
impl Reads<'_> {
    fn header(&self, name: &str) -> Option<String> {
        self.pump.reply.get_header(name).map(|v| v.to_string())
    }
    fn asked(&self, name: &str) -> Option<String> {
        self.pump.reply.request().header(name)
    }
    async fn pipe(&self, root: &str) -> Sent {
        let pathname = self.pathname;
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
        let mut path = path::join(&[&path::resolve(&[root]), &path]);
        let index = pathname.ends_with('/');
        if index {
            path = path::join(&[&path, INDEX]);
        }
        match fs::stat(&path).await {
            Ok(s) if s.is_directory() => if index { Sent::Failed(http_error(404)) } else { Sent::Directory },
            Ok(s) => self.send(&path, &s),
            Err(e) => Sent::Failed(stat_error(e)),
        }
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
        let range = self.asked("range").filter(|r| re!(r"^ *bytes=").test(r));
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
        let (pump, pathname, offset, reply) = (self.pump.clone(), self.pathname.to_string(), self.offset, reply.clone());
        file.once_error(move |e| {
            // The file went away since it was looked at: the next root may have it.
            if e.code() == Some("ENOENT") && offset + 1 < pump.o.root.len() {
                let (pump, pathname) = (pump.clone(), pathname.clone());
                return spawn(async move { pump.run(pathname, offset + 1).await }).detach();
            }
            let missing = matches!(e.code(), Some("ENAMETOOLONG" | "ENOTDIR" | "ENOENT"));
            crate::reply::report(if missing { reply.call_not_found() } else { reply.send(stat_error(e.clone())) }.map(|_| ()));
        });
    }
    fn set_headers(&self, path: &str, stat: &Stats) {
        let reply = &self.pump.reply;
        if let Some(f) = &self.pump.o.set_headers {
            f(reply, path, stat);
        }
        let set = |name: &str, value: String| {
            if self.header(name).is_none_or(|v| v.is_empty()) {
                reply.header(name, value);
            }
        };
        set("accept-ranges", "bytes".into());
        set("cache-control", "public, max-age=0".into());
        set("last-modified", date::Date::from_ms(stat.mtime.date()).to_utc_string());
        set("etag", format!("W/\"{:x}-{}\"", stat.size, rt::num::to_string_radix(stat.mtime.date() as f64, 16)));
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
fn has_index(pathname: &str, root: &str) -> bool {
    fs::sync::stat(&path::join(&[root, pathname, INDEX])).is_ok_and(|s| !s.is_directory())
}
