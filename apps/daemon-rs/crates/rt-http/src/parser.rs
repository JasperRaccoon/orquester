//! llhttp as Node builds it (9.4, no leniency) with Node's own limits on top (`node_http_parser.cc`):
//! an incremental HTTP/1 parser that answers one [`Event`] at a time. Error codes, texts and positions are llhttp's.
use bytes::Bytes;
use rt_core::Error;

/// Every method the parser knows, in llhttp's order; the last ones only for `RTSP/` and `ICE/`.
pub const ALL_METHODS: [&str; 47] = [
    "DELETE", "GET", "HEAD", "POST", "PUT", "CONNECT", "OPTIONS", "TRACE", "COPY", "LOCK", "MKCOL", "MOVE", "PROPFIND", "PROPPATCH", "SEARCH",
    "UNLOCK", "BIND", "REBIND", "UNBIND", "ACL", "REPORT", "MKACTIVITY", "CHECKOUT", "MERGE", "M-SEARCH", "NOTIFY", "SUBSCRIBE", "UNSUBSCRIBE",
    "PATCH", "PURGE", "MKCALENDAR", "LINK", "UNLINK", "SOURCE", "PRI", "DESCRIBE", "ANNOUNCE", "SETUP", "PLAY", "PAUSE", "TEARDOWN",
    "GET_PARAMETER", "SET_PARAMETER", "REDIRECT", "RECORD", "FLUSH", "QUERY",
];
/// `http.maxHeaderSize`: 16 KiB.
pub const MAX_HEADER_SIZE: usize = 16 * 1024;
const MAX_CHUNK_EXTENSIONS: usize = 16 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Request,
    Response,
}

/// What `kOnHeadersComplete` receives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Head {
    pub major: u8,
    pub minor: u8,
    /// Name, value, name, value…, as they came (Latin-1 decoded).
    pub headers: Vec<String>,
    /// `None` in a response.
    pub method: Option<&'static str>,
    pub url: String,
    pub status: u16,
    pub status_message: String,
    pub upgrade: bool,
    pub should_keep_alive: bool,
}

/// What the message's head decided about its body: the answer of `kOnHeadersComplete`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Skip {
    #[default]
    None,
    /// 1: the message has no body whatever its headers say (a response to HEAD).
    Body,
    /// 2: what follows is another protocol (a response to CONNECT, an accepted upgrade).
    Upgrade,
}

#[derive(Debug)]
pub enum Event {
    Begin,
    /// Answer with [`Parser::skip`] before the next call when it is not `Skip::None`.
    Head(Box<Head>),
    Body(Bytes),
    /// The trailers, name and value in turn.
    Complete(Vec<String>),
    /// Everything given was read.
    Done,
    /// The message was an upgrade: the bytes from this offset on belong to the other protocol.
    Upgrade(usize),
    Error(ParseError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub code: &'static str,
    pub reason: &'static str,
    /// Bytes of this chunk read before it.
    pub bytes_parsed: usize,
}
impl ParseError {
    /// `prepareError(err, parser, rawPacket)`: `Parse Error: <reason>` with `code`, `reason`, `bytesParsed`.
    pub fn error(&self) -> Error {
        Error::new(format!("Parse Error: {}", self.reason)).with_code(self.code).with_prop("reason", self.reason).with_prop("bytesParsed", self.bytes_parsed)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum S {
    Start,
    // Request line.
    Method,
    SpaceBeforeUrl,
    SpacesBeforeUrl,
    UrlStart,
    UrlSchema,
    UrlSchemaDelim(u8),
    UrlServer,
    UrlServerAt,
    UrlPath,
    UrlQuery,
    UrlFragment,
    Http09Lf,
    Http09Start,
    HttpStart,
    HttpStartSpaces,
    Protocol(u8),
    ProtocolEnd,
    // Both.
    Major,
    Dot,
    Minor,
    VersionEnd,
    RequestLf,
    Preface(u8),
    // Status line.
    Status(u8),
    StatusEnd,
    StatusText,
    StatusLf,
    // Headers.
    HeadersStart,
    FieldStart,
    Field,
    FieldColon,
    ValueSkip,
    ValueSkipLf,
    ValueSkipLws,
    ValueStart,
    Value,
    ValueLf,
    ValueLws,
    EndLf,
    // Body.
    Identity,
    IdentityEof,
    ChunkSizeStart,
    ChunkSize,
    ChunkSizeSpace,
    ChunkExtensions,
    ChunkExtName,
    ChunkExtValue,
    ChunkExtQuoted,
    ChunkExtQuotedPair,
    ChunkExtQuotedDone,
    ChunkSizeLf,
    ChunkData,
    ChunkDataCr,
    ChunkDataLf,
    // Between calls.
    AfterHead,
    MessageDone,
    UpgradeDone,
    Closed,
    Upgraded,
    Failed,
}

/// `header_state`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum H {
    General,
    Connection,
    ConnectionKeepAlive,
    ConnectionClose,
    ConnectionUpgrade,
    ContentLength,
    TransferEncoding,
    TransferEncodingChunked,
    Upgrade,
}
/// Where in a `Connection`, `Content-Length` or `Transfer-Encoding` value it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum V {
    Text,
    /// At the start of a list item.
    Item,
    /// `n` bytes into one of the words that mean something.
    Word(&'static [u8], usize),
    /// After such a word.
    After,
    Token,
    Digits,
    DigitsSpace,
}

const F_KEEP_ALIVE: u16 = 1;
const F_CLOSE: u16 = 2;
const F_CONNECTION_UPGRADE: u16 = 4;
const F_CHUNKED: u16 = 8;
const F_UPGRADE: u16 = 16;
const F_CONTENT_LENGTH: u16 = 32;
const F_SKIP_BODY: u16 = 64;
const F_TRAILING: u16 = 128;
const F_TRANSFER_ENCODING: u16 = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Finish {
    Safe,
    /// The body ends with the connection.
    SafeWithComplete,
    Unsafe,
}

/// A span the callbacks would receive, and what it fills.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Span {
    Url,
    Status,
    Field,
    Value,
}

pub struct Parser {
    kind: Kind,
    max_header_size: usize,
    /// `maxHeaderPairs`: names and values kept, 0 for all.
    max_header_pairs: usize,
    s: S,
    failed: Option<Fail>,
    span: Option<Span>,
    /// Bytes of the open span seen before this chunk count already.
    buf: Vec<u8>,
    header: H,
    v: V,
    flags: u16,
    method: usize,
    major: u8,
    minor: u8,
    status: u16,
    content_length: u64,
    upgrade: bool,
    /// Another message may follow the one that just ended.
    keep: bool,
    finish: Finish,
    url: String,
    status_message: String,
    headers: Vec<String>,
    header_nread: usize,
    extensions_nread: usize,
    protocol: &'static [u8],
    /// Header values keep the spaces after them: llhttp gives them, Node's own parser cuts them, undici's does not.
    keep_spaces: bool,
}

fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}
/// `isHttpToken` for one byte.
pub(crate) fn is_token(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}
fn is_header_char(c: u8) -> bool {
    c == b'\t' || (c >= 32 && c != 127)
}
fn is_url_char(c: u8) -> bool {
    (c > 32 && c < 127 && c != b'?' && c != b'#')
}
fn is_user_info(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"-_.!~*'()%;:&=+$,".contains(&c)
}

type Fail = (&'static str, &'static str);

impl Parser {
    /// `new HTTPParser(); parser.initialize(kind, …, maxHeaderSize)`; 0 is `http.maxHeaderSize`.
    pub fn new(kind: Kind, max_header_size: usize) -> Self {
        Self {
            kind,
            max_header_size: if max_header_size == 0 { MAX_HEADER_SIZE } else { max_header_size },
            max_header_pairs: 2000,
            s: S::Start,
            failed: None,
            span: None,
            buf: vec![],
            header: H::General,
            v: V::Text,
            flags: 0,
            method: 0,
            major: 0,
            minor: 0,
            status: 0,
            content_length: 0,
            upgrade: false,
            keep: true,
            finish: Finish::Safe,
            url: String::new(),
            status_message: String::new(),
            headers: vec![],
            header_nread: 0,
            extensions_nread: 0,
            protocol: b"",
            keep_spaces: false,
        }
    }
    /// Header values keep the spaces after them, as undici has them.
    pub fn keep_trailing_spaces(&mut self) {
        self.keep_spaces = true;
    }
    /// `parser.maxHeaderPairs`: twice `maxHeadersCount`; 0 keeps every header.
    pub fn set_max_header_pairs(&mut self, n: usize) {
        self.max_header_pairs = n;
    }
    /// The headers read so far of a message whose head is not whole yet.
    pub fn partial_headers(&self) -> &[String] {
        &self.headers
    }
    fn has(&self, f: u16) -> bool {
        self.flags & f != 0
    }
    fn trailing(&self) -> bool {
        self.has(F_TRAILING)
    }
    /// What `kOnHeadersComplete` returned.
    pub fn skip(&mut self, skip: Skip) {
        match skip {
            Skip::None => {}
            Skip::Body => self.flags |= F_SKIP_BODY,
            Skip::Upgrade => {
                self.flags |= F_SKIP_BODY;
                self.upgrade = true;
            }
        }
    }
    fn needs_eof(&self) -> bool {
        if self.kind == Kind::Request || self.status / 100 == 1 || self.status == 204 || self.status == 304 || self.has(F_SKIP_BODY) {
            return false;
        }
        if self.has(F_TRANSFER_ENCODING) && !self.has(F_CHUNKED) {
            return true;
        }
        !self.has(F_CHUNKED | F_CONTENT_LENGTH)
    }
    fn should_keep_alive(&self) -> bool {
        let wanted = if self.major > 0 && self.minor > 0 { !self.has(F_CLOSE) } else { self.has(F_KEEP_ALIVE) };
        wanted && !self.needs_eof()
    }

    /// `llhttp_finish`: the connection ended. `Some(Complete)` ends a body that only the close could end.
    pub fn finish(&mut self) -> Option<Event> {
        if self.s == S::Failed {
            return None;
        }
        match self.finish {
            Finish::Safe => None,
            Finish::SafeWithComplete => {
                self.finish = Finish::Safe;
                Some(Event::Complete(vec![]))
            }
            Finish::Unsafe if self.upgrade => None,
            Finish::Unsafe => Some(Event::Error(ParseError { code: "HPE_INVALID_EOF_STATE", reason: "Invalid EOF state", bytes_parsed: 0 })),
        }
    }

    fn open(&mut self, span: Span) {
        self.span = Some(span);
        self.buf.clear();
    }
    /// Ends the open span: `n` of its bytes were in this chunk.
    fn close(&mut self, n: usize) -> Result<(), Fail> {
        let Some(span) = self.span.take() else { return Ok(()) };
        self.track(span, n)?;
        let text = std::mem::take(&mut self.buf);
        match span {
            Span::Url => self.url = latin1(&text),
            Span::Status => self.status_message = latin1(&text),
            Span::Field => self.push(latin1(&text)),
            Span::Value if self.keep_spaces => self.push(latin1(&text)),
            Span::Value => {
                let end = text.iter().rposition(|c| !matches!(c, b' ' | b'\t')).map_or(0, |i| i + 1);
                self.push(latin1(&text[..end]));
            }
        }
        self.buf = text;
        Ok(())
    }
    fn push(&mut self, text: String) {
        if self.max_header_pairs == 0 || self.headers.len() < self.max_header_pairs {
            self.headers.push(text);
        }
    }
    fn track(&mut self, _span: Span, n: usize) -> Result<(), Fail> {
        self.header_nread += n;
        if self.header_nread >= self.max_header_size { Err(("HPE_HEADER_OVERFLOW", "Header overflow")) } else { Ok(()) }
    }
    fn fail(&mut self, (code, reason): Fail, at: usize) -> Event {
        self.s = S::Failed;
        self.failed = Some((code, reason));
        // Node does not tell of an error in what an upgrade request sent along.
        if self.upgrade {
            return Event::Upgrade(at);
        }
        Event::Error(ParseError { code, reason, bytes_parsed: at })
    }

    /// The next thing in `data` from `*pos` on; `pos` moves past what was read.
    pub fn next(&mut self, data: &Bytes, pos: &mut usize) -> Event {
        let started = *pos;
        // Where in this chunk the open span goes on.
        let mut from = started;
        loop {
            match self.s {
                S::AfterHead => {
                    if let Some(e) = self.after_head() {
                        return self.fail(e, *pos);
                    }
                    continue;
                }
                S::MessageDone => return self.complete(),
                S::UpgradeDone => {
                    self.s = S::Upgraded;
                    self.keep = self.should_keep_alive();
                    return Event::Complete(std::mem::take(&mut self.headers));
                }
                S::Upgraded => {
                    self.s = if self.keep { S::Start } else { S::Closed };
                    return Event::Upgrade(*pos);
                }
                S::Identity if self.content_length == 0 => {
                    self.s = S::MessageDone;
                    continue;
                }
                S::ChunkData if self.content_length == 0 => {
                    self.s = S::ChunkDataCr;
                    continue;
                }
                _ => {}
            }
            let Some(&c) = data.get(*pos) else {
                if let Some(span) = self.span
                    && let Err(e) = self.track(span, *pos - from)
                {
                    return self.fail(e, *pos);
                }
                return Event::Done;
            };
            match self.s {
                S::Identity | S::ChunkData => {
                    let n = self.content_length.min((data.len() - *pos) as u64) as usize;
                    let body = data.slice(*pos..*pos + n);
                    *pos += n;
                    self.content_length -= n as u64;
                    return Event::Body(body);
                }
                S::IdentityEof => {
                    let body = data.slice(*pos..);
                    *pos = data.len();
                    return Event::Body(body);
                }
                S::Start if matches!(c, b'\r' | b'\n') => {
                    *pos += 1;
                    continue;
                }
                S::Start => {
                    self.begin();
                    return Event::Begin;
                }
                S::Failed => {
                    let (code, reason) = self.failed.unwrap_or(("HPE_INTERNAL", ""));
                    if self.upgrade {
                        return Event::Upgrade(*pos);
                    }
                    return Event::Error(ParseError { code, reason, bytes_parsed: *pos });
                }
                _ => {}
            }
            let had = self.span;
            match self.step(c, *pos - from) {
                Ok(consumed) => {
                    if consumed {
                        if self.span.is_some() && self.span == had {
                            self.buf.push(c);
                        }
                        *pos += 1;
                    }
                    if self.span != had {
                        from = *pos;
                    }
                }
                Err((e, ahead)) => return self.fail(e, *pos + ahead),
            }
            if self.s == S::AfterHead {
                return Event::Head(Box::new(self.head()));
            }
        }
    }

    fn begin(&mut self) {
        self.flags = 0;
        self.content_length = 0;
        self.method = 0;
        self.status = 0;
        self.finish = Finish::Unsafe;
        self.header_nread = 0;
        self.extensions_nread = 0;
        self.url.clear();
        self.status_message.clear();
        self.headers.clear();
        self.buf.clear();
        match self.kind {
            Kind::Request => self.s = S::Method,
            Kind::Response => self.start_protocol(),
        }
    }
    fn start_protocol(&mut self) {
        self.protocol = b"";
        self.s = S::Protocol(0);
    }
    fn head(&mut self) -> Head {
        self.header_nread = 0;
        self.upgrade = if self.has(F_UPGRADE) && self.has(F_CONNECTION_UPGRADE) {
            self.kind == Kind::Request || self.status == 101
        } else {
            self.kind == Kind::Request && ALL_METHODS[self.method] == "CONNECT"
        };
        Head {
            major: self.major,
            minor: self.minor,
            headers: std::mem::take(&mut self.headers),
            method: (self.kind == Kind::Request).then(|| ALL_METHODS[self.method]),
            url: std::mem::take(&mut self.url),
            status: self.status,
            status_message: std::mem::take(&mut self.status_message),
            upgrade: self.upgrade,
            should_keep_alive: self.should_keep_alive(),
        }
    }
    fn after_head(&mut self) -> Option<Fail> {
        let has_body = self.has(F_CHUNKED) || self.content_length > 0;
        let connect = self.kind == Kind::Request && ALL_METHODS[self.method] == "CONNECT";
        self.s = if (self.upgrade && (connect || self.has(F_SKIP_BODY) || !has_body)) || (self.kind == Kind::Response && self.status == 101) {
            S::UpgradeDone
        } else if (self.kind == Kind::Response && matches!(self.status, 100..=103 | 204 | 304)) || self.has(F_SKIP_BODY) {
            S::MessageDone
        } else if self.has(F_CHUNKED) {
            S::ChunkSizeStart
        } else if self.has(F_TRANSFER_ENCODING) {
            if self.kind == Kind::Request {
                return Some(("HPE_INVALID_TRANSFER_ENCODING", "Request has invalid `Transfer-Encoding`"));
            }
            self.finish = Finish::SafeWithComplete;
            S::IdentityEof
        } else if !self.has(F_CONTENT_LENGTH) {
            if self.needs_eof() {
                self.finish = Finish::SafeWithComplete;
                S::IdentityEof
            } else {
                S::MessageDone
            }
        } else if self.content_length == 0 {
            S::MessageDone
        } else {
            S::Identity
        };
        None
    }
    fn complete(&mut self) -> Event {
        self.keep = self.should_keep_alive();
        self.flags = 0;
        self.finish = Finish::Safe;
        self.s = if self.upgrade {
            S::Upgraded
        } else if self.keep {
            S::Start
        } else {
            S::Closed
        };
        Event::Complete(std::mem::take(&mut self.headers))
    }

    /// One byte: whether it was consumed, or the error and how far past this byte llhttp says it is.
    /// `n` is how many bytes of the open span this chunk holds before `c`.
    fn step(&mut self, c: u8, n: usize) -> Result<bool, (Fail, usize)> {
        if matches!(c, b'\t' | 12) && self.s != S::UrlSchemaDelim(1) && (self.span == Some(Span::Url) || matches!(self.s, S::HttpStart | S::Http09Start)) {
            return Err((("HPE_INVALID_URL", "Invalid characters in url"), 1));
        }
        macro_rules! go {
            ($s:expr) => {{
                self.s = $s;
                return Ok(true);
            }};
        }
        macro_rules! at {
            ($s:expr) => {{
                self.s = $s;
                return Ok(false);
            }};
        }
        macro_rules! no {
            ($code:literal, $reason:literal) => {
                no!($code, $reason, 0)
            };
            ($code:literal, $reason:literal, $ahead:expr) => {
                return Err((($code, $reason), $ahead))
            };
        }
        macro_rules! close {
            () => {
                self.close(n).map_err(|e| (e, 1))?
            };
        }
        match self.s {
            S::Method => {
                self.buf.push(c);
                let seen = &self.buf;
                if let Some(at) = ALL_METHODS.iter().position(|m| m.as_bytes() == seen.as_slice()) {
                    let longer = ALL_METHODS.iter().any(|m| m.len() > seen.len() && m.as_bytes().starts_with(seen));
                    self.method = at;
                    if !longer {
                        go!(S::SpaceBeforeUrl);
                    }
                    return Ok(true);
                }
                if ALL_METHODS.iter().any(|m| m.as_bytes().starts_with(seen)) {
                    return Ok(true);
                }
                let before = &seen[..seen.len() - 1];
                if ALL_METHODS.iter().any(|m| m.as_bytes() == before) {
                    at!(S::SpaceBeforeUrl);
                }
                no!("HPE_INVALID_METHOD", "Invalid method encountered")
            }
            S::SpaceBeforeUrl => {
                if c == b' ' {
                    go!(S::SpacesBeforeUrl);
                }
                no!("HPE_INVALID_METHOD", "Expected space after method")
            }
            S::SpacesBeforeUrl => {
                if c == b' ' {
                    return Ok(true);
                }
                self.open(Span::Url);
                at!(if ALL_METHODS[self.method] == "CONNECT" { S::UrlServer } else { S::UrlStart })
            }
            S::UrlStart => match c {
                b' ' | b'\r' | b'\n' => no!("HPE_INVALID_URL", "Invalid characters in url", 1),
                b'/' | b'*' => go!(S::UrlPath),
                _ if c.is_ascii_alphabetic() => go!(S::UrlSchema),
                _ => no!("HPE_INVALID_URL", "Unexpected start char in url"),
            },
            S::UrlSchema => match c {
                b' ' | b'\r' | b'\n' => no!("HPE_INVALID_URL", "Invalid characters in url", 1),
                b':' => go!(S::UrlSchemaDelim(0)),
                _ if c.is_ascii_alphabetic() => Ok(true),
                _ => no!("HPE_INVALID_URL", "Unexpected char in url schema"),
            },
            S::UrlSchemaDelim(i) => match c {
                b' ' | b'\r' | b'\n' if i == 0 => no!("HPE_INVALID_URL", "Invalid characters in url", 1),
                b'/' if i == 0 => go!(S::UrlSchemaDelim(1)),
                b'/' => go!(S::UrlServer),
                _ => no!("HPE_INVALID_URL", "Unexpected char in url schema"),
            },
            S::UrlServer | S::UrlServerAt => match c {
                b' ' | b'\r' | b'\n' => self.url_end(c, n),
                b'/' => go!(S::UrlPath),
                b'?' => go!(S::UrlQuery),
                b'@' if self.s == S::UrlServerAt => no!("HPE_INVALID_URL", "Double @ in url", 1),
                b'@' => go!(S::UrlServerAt),
                _ if is_user_info(c) || matches!(c, b'[' | b']') => go!(S::UrlServer),
                _ => no!("HPE_INVALID_URL", "Unexpected char in url server"),
            },
            S::UrlPath => match c {
                b' ' | b'\r' | b'\n' => self.url_end(c, n),
                b'?' => go!(S::UrlQuery),
                b'#' => go!(S::UrlFragment),
                _ if is_url_char(c) => Ok(true),
                _ => no!("HPE_INVALID_URL", "Invalid char in url path"),
            },
            S::UrlQuery => match c {
                b' ' | b'\r' | b'\n' => self.url_end(c, n),
                b'#' => go!(S::UrlFragment),
                _ if is_url_char(c) || c == b'?' => Ok(true),
                _ => no!("HPE_INVALID_URL", "Invalid char in url query"),
            },
            S::UrlFragment => match c {
                b' ' | b'\r' | b'\n' => self.url_end(c, n),
                _ if is_url_char(c) || matches!(c, b'?' | b'#') => Ok(true),
                _ => no!("HPE_INVALID_URL", "Invalid char in url fragment start"),
            },
            S::Http09Lf => {
                if c == b'\n' {
                    go!(S::Http09Start);
                }
                no!("HPE_INVALID_URL", "Expected CRLF")
            }
            S::Http09Start => at!(S::HeadersStart),
            S::HttpStart | S::HttpStartSpaces => {
                if c == b' ' {
                    go!(S::HttpStartSpaces);
                }
                self.start_protocol();
                Ok(false)
            }
            S::Protocol(i) => {
                if i == 0 {
                    self.protocol = match c {
                        b'H' => b"HTTP",
                        b'R' => b"RTSP",
                        b'I' => b"ICE",
                        _ => b"",
                    };
                }
                if self.protocol.get(i as usize) != Some(&c) {
                    no!("HPE_INVALID_CONSTANT", "Expected HTTP/, RTSP/ or ICE/")
                }
                if i as usize + 1 < self.protocol.len() {
                    go!(S::Protocol(i + 1));
                }
                if self.kind == Kind::Request {
                    let m = self.method;
                    match self.protocol {
                        b"HTTP" if m > 34 && m != 46 => no!("HPE_INVALID_CONSTANT", "Invalid method for HTTP/x.x request", 1),
                        b"RTSP" if !matches!(m, 1 | 3 | 6 | 35..=45) => no!("HPE_INVALID_CONSTANT", "Invalid method for RTSP/x.x request", 1),
                        b"ICE" if m != 33 => no!("HPE_INVALID_CONSTANT", "Expected SOURCE method for ICE/x.x request", 1),
                        _ => {}
                    }
                }
                go!(S::ProtocolEnd)
            }
            S::ProtocolEnd => {
                if c != b'/' {
                    no!("HPE_INVALID_CONSTANT", "Expected HTTP/, RTSP/ or ICE/")
                }
                go!(S::Major)
            }
            S::Major => {
                if !c.is_ascii_digit() {
                    no!("HPE_INVALID_VERSION", "Invalid major version")
                }
                self.major = c - b'0';
                go!(S::Dot)
            }
            S::Dot => {
                if c != b'.' {
                    no!("HPE_INVALID_VERSION", "Expected dot")
                }
                go!(S::Minor)
            }
            S::Minor => {
                if !c.is_ascii_digit() {
                    no!("HPE_INVALID_VERSION", "Invalid minor version")
                }
                self.minor = c - b'0';
                if !matches!((self.major, self.minor), (0, 9) | (1, 0) | (1, 1) | (2, 0)) {
                    no!("HPE_INVALID_VERSION", "Invalid HTTP version", 1)
                }
                go!(S::VersionEnd)
            }
            S::VersionEnd if self.kind == Kind::Request => {
                if ALL_METHODS[self.method] == "PRI" {
                    self.s = S::Preface(0);
                    return Ok(false);
                }
                match c {
                    b'\r' => go!(S::RequestLf),
                    b'\n' => no!("HPE_INVALID_VERSION", "Expected CRLF after version", 1),
                    _ => no!("HPE_INVALID_VERSION", "Expected CRLF after version"),
                }
            }
            S::RequestLf => {
                if c == b'\n' {
                    go!(S::HeadersStart);
                }
                no!("HPE_STRICT", "Expected CRLF after version")
            }
            S::Preface(i) => {
                const PREFACE: &[u8] = b"\r\n\r\nSM\r\n\r\n";
                if PREFACE.get(i as usize) != Some(&c) {
                    no!("HPE_INVALID_VERSION", "Expected HTTP/2 Connection Preface")
                }
                if i as usize + 1 < PREFACE.len() {
                    go!(S::Preface(i + 1));
                }
                no!("HPE_PAUSED_H2_UPGRADE", "Pause on PRI/Upgrade", 1)
            }
            S::VersionEnd => {
                if c != b' ' {
                    no!("HPE_INVALID_VERSION", "Expected space after version")
                }
                self.status = 0;
                go!(S::Status(0))
            }
            S::Status(i) => {
                if !c.is_ascii_digit() {
                    no!("HPE_INVALID_STATUS", "Invalid status code")
                }
                self.status = self.status * 10 + (c - b'0') as u16;
                go!(if i < 2 { S::Status(i + 1) } else { S::StatusEnd })
            }
            S::StatusEnd => match c {
                b' ' => {
                    self.open(Span::Status);
                    go!(S::StatusText)
                }
                b'\r' => go!(S::StatusLf),
                b'\n' => no!("HPE_INVALID_STATUS", "Invalid response status", 1),
                _ => no!("HPE_INVALID_STATUS", "Invalid response status"),
            },
            S::StatusText => match c {
                b'\r' => {
                    close!();
                    go!(S::StatusLf)
                }
                b'\n' => {
                    close!();
                    no!("HPE_CR_EXPECTED", "Missing expected CR after response line", 1)
                }
                _ => Ok(true),
            },
            S::StatusLf => {
                if c == b'\n' {
                    go!(S::HeadersStart);
                }
                no!("HPE_STRICT", "Expected LF after CR")
            }

            S::HeadersStart => {
                if c == b' ' {
                    no!("HPE_UNEXPECTED_SPACE", "Unexpected space after start line", 1)
                }
                at!(S::FieldStart)
            }
            S::FieldStart => match c {
                b'\r' => go!(S::EndLf),
                b'\n' => no!("HPE_INVALID_HEADER_TOKEN", "Invalid header field char", 1),
                b':' => no!("HPE_INVALID_HEADER_TOKEN", "Invalid header token"),
                _ => {
                    self.open(Span::Field);
                    at!(S::Field)
                }
            },
            S::Field => {
                if is_token(c) {
                    return Ok(true);
                }
                let header = match self.buf.to_ascii_lowercase().as_slice() {
                    b"connection" | b"proxy-connection" => H::Connection,
                    b"content-length" => H::ContentLength,
                    b"transfer-encoding" => H::TransferEncoding,
                    b"upgrade" => H::Upgrade,
                    _ => H::General,
                };
                if c == b' ' && header != H::General {
                    no!("HPE_INVALID_HEADER_TOKEN", "Invalid header field char", 1)
                }
                if c != b':' {
                    no!("HPE_INVALID_HEADER_TOKEN", "Invalid header token")
                }
                self.header = header;
                close!();
                at!(S::FieldColon)
            }
            S::FieldColon => {
                if self.header == H::ContentLength && self.has(F_TRANSFER_ENCODING) {
                    no!("HPE_INVALID_CONTENT_LENGTH", "Content-Length can't be present with Transfer-Encoding", 1)
                }
                if self.header == H::TransferEncoding && self.has(F_CONTENT_LENGTH) {
                    no!("HPE_INVALID_TRANSFER_ENCODING", "Transfer-Encoding can't be present with Content-Length", 1)
                }
                go!(S::ValueSkip)
            }
            S::ValueSkip => match c {
                b' ' | b'\t' => Ok(true),
                b'\r' => go!(S::ValueSkipLf),
                b'\n' => no!("HPE_INVALID_HEADER_TOKEN", "Invalid header value char", 1),
                _ => at!(S::ValueStart),
            },
            S::ValueSkipLf => {
                if c == b'\n' {
                    go!(S::ValueSkipLws);
                }
                no!("HPE_STRICT", "Expected LF after CR")
            }
            S::ValueSkipLws => match c {
                b' ' | b'\t' => no!("HPE_INVALID_HEADER_TOKEN", "Invalid header value char", 1),
                _ => {
                    match self.header {
                        H::ContentLength => no!("HPE_INVALID_CONTENT_LENGTH", "Empty Content-Length"),
                        H::TransferEncoding => no!("HPE_INVALID_TRANSFER_ENCODING", "Empty Transfer-Encoding"),
                        _ => {}
                    }
                    self.open(Span::Value);
                    self.close(0).map_err(|e| (e, 0))?;
                    at!(S::FieldStart)
                }
            },
            S::ValueStart => {
                self.v = V::Text;
                match self.header {
                    H::Upgrade => {
                        self.flags |= F_UPGRADE;
                        self.header = H::General;
                    }
                    H::Connection => self.v = V::Item,
                    H::ContentLength => {
                        if self.has(F_CONTENT_LENGTH) {
                            no!("HPE_UNEXPECTED_CONTENT_LENGTH", "Duplicate Content-Length")
                        }
                        self.v = V::Digits;
                        self.content_length = 0;
                    }
                    H::TransferEncoding => {
                        if self.has(F_CHUNKED) && self.kind == Kind::Request {
                            no!("HPE_INVALID_TRANSFER_ENCODING", "Invalid `Transfer-Encoding` header value", 1)
                        }
                        self.flags = (self.flags | F_TRANSFER_ENCODING) & !F_CHUNKED;
                        self.v = V::Item;
                    }
                    _ => {}
                }
                self.open(Span::Value);
                at!(S::Value)
            }
            S::Value => {
                if matches!(self.header, H::ContentLength) {
                    match (self.v, c) {
                        (V::Digits, b'0'..=b'9') => {
                            let next = self.content_length.checked_mul(10).and_then(|n| n.checked_add((c - b'0') as u64));
                            let Some(next) = next else { no!("HPE_INVALID_CONTENT_LENGTH", "Content-Length overflow", 1) };
                            self.content_length = next;
                            return Ok(true);
                        }
                        (_, b' ' | b'\t') => {
                            self.v = V::DigitsSpace;
                            return Ok(true);
                        }
                        (_, b'\r' | b'\n') => self.flags |= F_CONTENT_LENGTH,
                        _ => no!("HPE_INVALID_CONTENT_LENGTH", "Invalid character in Content-Length"),
                    }
                }
                match c {
                    b'\r' => {
                        close!();
                        go!(S::ValueLf)
                    }
                    b'\n' => {
                        close!();
                        no!("HPE_CR_EXPECTED", "Missing expected CR after header value")
                    }
                    _ if !is_header_char(c) => no!("HPE_INVALID_HEADER_TOKEN", "Invalid header value char"),
                    _ => {
                        if self.v != V::Text {
                            self.item(c)?;
                        }
                        Ok(true)
                    }
                }
            }
            S::ValueLf => {
                if c == b'\n' {
                    go!(S::ValueLws);
                }
                no!("HPE_LF_EXPECTED", "Missing expected LF after header value")
            }
            S::ValueLws => match c {
                b' ' | b'\t' => no!("HPE_INVALID_HEADER_TOKEN", "Unexpected whitespace after header value"),
                _ => {
                    self.set_header_flags();
                    at!(S::FieldStart)
                }
            },
            S::EndLf => {
                if c != b'\n' {
                    no!("HPE_STRICT", "Expected LF after headers")
                }
                if self.trailing() {
                    self.header_nread = 0;
                    go!(S::MessageDone);
                }
                go!(S::AfterHead)
            }

            S::ChunkSizeStart => {
                self.content_length = 0;
                self.extensions_nread = 0;
                if !c.is_ascii_hexdigit() {
                    no!("HPE_INVALID_CHUNK_SIZE", "Invalid character in chunk size")
                }
                at!(S::ChunkSize)
            }
            S::ChunkSize => {
                if let Some(d) = (c as char).to_digit(16) {
                    if self.content_length >> 60 != 0 {
                        no!("HPE_INVALID_CHUNK_SIZE", "Chunk size overflow", 1)
                    }
                    self.content_length = self.content_length << 4 | d as u64;
                    return Ok(true);
                }
                at!(S::ChunkSizeSpace)
            }
            S::ChunkSizeSpace => match c {
                b'\r' => go!(S::ChunkSizeLf),
                b'\n' => no!("HPE_CR_EXPECTED", "Missing expected CR after chunk size", 1),
                b';' => go!(S::ChunkExtensions),
                b' ' | b'\t' => no!("HPE_INVALID_CHUNK_SIZE", "Invalid character in chunk size", 1),
                _ => no!("HPE_INVALID_CHUNK_SIZE", "Invalid character in chunk size"),
            },
            S::ChunkExtensions => match c {
                b' ' | b'\r' => no!("HPE_STRICT", "Invalid character in chunk extensions", 1),
                _ => at!(S::ChunkExtName),
            },
            S::ChunkExtName => match c {
                _ if is_token(c) => self.extension(),
                b'=' => go!(S::ChunkExtValue),
                b';' => go!(S::ChunkExtensions),
                b'\r' => go!(S::ChunkSizeLf),
                b'\n' => no!("HPE_CR_EXPECTED", "Missing expected CR after chunk extension name"),
                _ => no!("HPE_STRICT", "Invalid character in chunk extensions name", 1),
            },
            S::ChunkExtValue => match c {
                b'"' => {
                    self.extension()?;
                    go!(S::ChunkExtQuoted)
                }
                _ if is_token(c) => self.extension(),
                b';' => go!(S::ChunkExtensions),
                b'\r' => go!(S::ChunkSizeLf),
                b'\n' => no!("HPE_CR_EXPECTED", "Missing expected CR after chunk extension value"),
                _ => no!("HPE_STRICT", "Invalid character in chunk extensions value", 1),
            },
            S::ChunkExtQuoted => match c {
                b'"' => {
                    self.extension()?;
                    go!(S::ChunkExtQuotedDone)
                }
                b'\\' => {
                    self.extension()?;
                    go!(S::ChunkExtQuotedPair)
                }
                b'\t' | b' ' | 0x21..=0x7e | 0x80.. => self.extension(),
                _ => no!("HPE_STRICT", "Invalid character in chunk extensions quoted value", 1),
            },
            S::ChunkExtQuotedPair => match c {
                b'\t' | b' '..=0x7e | 0x80.. => {
                    self.extension()?;
                    go!(S::ChunkExtQuoted)
                }
                _ => no!("HPE_STRICT", "Invalid quoted-pair in chunk extensions quoted value", 1),
            },
            S::ChunkExtQuotedDone => match c {
                b'\r' => go!(S::ChunkSizeLf),
                b';' => go!(S::ChunkExtensions),
                b'\n' => no!("HPE_CR_EXPECTED", "Missing expected CR after chunk extension value"),
                _ => no!("HPE_STRICT", "Invalid character in chunk extensions quote value"),
            },
            S::ChunkSizeLf => {
                if c != b'\n' {
                    no!("HPE_STRICT", "Expected LF after chunk size")
                }
                self.header_nread = 0;
                self.extensions_nread = 0;
                if self.content_length == 0 {
                    self.flags |= F_TRAILING;
                    go!(S::FieldStart);
                }
                go!(S::ChunkData)
            }
            S::ChunkDataCr => match c {
                b'\r' => go!(S::ChunkDataLf),
                b'\n' => no!("HPE_CR_EXPECTED", "Missing expected CR after chunk data", 1),
                _ => no!("HPE_STRICT", "Expected LF after chunk data"),
            },
            S::ChunkDataLf => {
                if c != b'\n' {
                    no!("HPE_STRICT", "Expected LF after chunk data")
                }
                self.header_nread = 0;
                go!(S::ChunkSizeStart)
            }
            S::Closed => match c {
                b'\r' | b'\n' => Ok(true),
                _ => no!("HPE_CLOSED_CONNECTION", "Data after `Connection: close`", 1),
            },
            _ => Ok(false),
        }
    }
    fn url_end(&mut self, c: u8, n: usize) -> Result<bool, (Fail, usize)> {
        self.close(n).map_err(|e| (e, 0))?;
        self.s = match c {
            b' ' => S::HttpStart,
            _ => {
                (self.major, self.minor) = (0, 9);
                if c == b'\r' { S::Http09Lf } else { S::Http09Start }
            }
        };
        Ok(true)
    }
    fn extension(&mut self) -> Result<bool, (Fail, usize)> {
        self.extensions_nread += 1;
        if self.extensions_nread > MAX_CHUNK_EXTENSIONS { Err((("HPE_CHUNK_EXTENSIONS_OVERFLOW", "Chunk extensions overflow"), 2)) } else { Ok(true) }
    }
    /// One byte of a `Connection` or `Transfer-Encoding` list.
    fn item(&mut self, c: u8) -> Result<(), (Fail, usize)> {
        let connection = self.header != H::TransferEncoding && self.header != H::TransferEncodingChunked;
        let lower = c.to_ascii_lowercase();
        let reset = if connection { H::Connection } else { H::TransferEncoding };
        self.v = match self.v {
            V::Item => match (connection, lower) {
                (_, b' ' | b'\t') => V::Item,
                (true, b'c') => V::Word(b"close", 1),
                (true, b'k') => V::Word(b"keep-alive", 1),
                (true, b'u') => V::Word(b"upgrade", 1),
                (false, b'c') => V::Word(b"chunked", 1),
                (_, b',') => V::Item,
                _ => V::Token,
            },
            V::Word(w, i) if w.get(i) == Some(&lower) => {
                if i + 1 == w.len() {
                    self.header = match w {
                        b"close" => H::ConnectionClose,
                        b"keep-alive" => H::ConnectionKeepAlive,
                        b"upgrade" => H::ConnectionUpgrade,
                        _ => H::TransferEncodingChunked,
                    };
                    V::After
                } else {
                    V::Word(w, i + 1)
                }
            }
            V::After => match c {
                b' ' => V::After,
                b'\t' if connection => V::After,
                b',' if connection => {
                    self.set_header_flags();
                    self.header = H::Connection;
                    V::Item
                }
                b',' if self.kind == Kind::Request => return Err((("HPE_INVALID_TRANSFER_ENCODING", "Invalid `Transfer-Encoding` header value"), 1)),
                b',' => {
                    self.header = reset;
                    V::Item
                }
                _ => {
                    self.header = reset;
                    V::Token
                }
            },
            _ if c == b',' => V::Item,
            _ => V::Token,
        };
        Ok(())
    }
    fn set_header_flags(&mut self) {
        self.flags |= match self.header {
            H::ConnectionKeepAlive => F_KEEP_ALIVE,
            H::ConnectionClose => F_CLOSE,
            H::ConnectionUpgrade => F_CONNECTION_UPGRADE,
            H::TransferEncodingChunked => F_CHUNKED,
            _ => 0,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn run(kind: Kind, chunks: &[Bytes], skip: Skip) -> Vec<Value> {
        let mut p = Parser::new(kind, 0);
        p.set_max_header_pairs(0);
        let mut log = vec![];
        let mut body = String::new();
        macro_rules! flush {
            () => {
                if !body.is_empty() {
                    log.push(json!(format!("body {}", std::mem::take(&mut body))));
                }
            };
        }
        for chunk in chunks {
            let mut pos = 0;
            loop {
                match p.next(chunk, &mut pos) {
                    Event::Begin => log.push(json!("begin")),
                    Event::Head(h) => {
                        let request = kind == Kind::Request;
                        log.push(json!([
                            format!("{}.{}", h.major, h.minor),
                            h.headers,
                            h.method,
                            request.then_some(h.url),
                            (!request).then_some(h.status),
                            (!request).then_some(h.status_message),
                            h.upgrade,
                            h.should_keep_alive
                        ]));
                        p.skip(skip);
                    }
                    Event::Body(b) => body.push_str(&latin1(&b)),
                    Event::Complete(t) => {
                        flush!();
                        log.push(if t.is_empty() { json!("complete") } else { json!(["trailers", t]) });
                    }
                    Event::Done => break,
                    Event::Upgrade(n) if n == chunk.len() => break,
                    Event::Upgrade(n) => {
                        flush!();
                        log.push(json!(format!("upgraded {n}")));
                        return log;
                    }
                    Event::Error(e) => {
                        flush!();
                        log.push(json!(format!("{} {} {}", e.code, e.reason, e.bytes_parsed)));
                        return log;
                    }
                }
            }
        }
        flush!();
        match p.finish() {
            None => log.push(json!("finish")),
            Some(Event::Error(e)) => log.push(json!(format!("finish {} {}", e.code, e.reason))),
            Some(_) => log.extend([json!("complete"), json!("finish")]),
        }
        log
    }

    /// The generator writes a run of one text as `\u{1}<n>\u{2}<text>\u{3}`.
    fn expand(v: &Value) -> Value {
        match v {
            Value::String(s) if s.contains('\u{3}') => {
                let mut out = String::new();
                let mut rest = s.as_str();
                while let Some((before, tail)) = rest.split_once("\u{1}#") {
                    let (n, tail) = tail.split_once('\u{2}').unwrap();
                    let (text, tail) = tail.split_once('\u{3}').unwrap();
                    out.push_str(before);
                    out.push_str(&text.repeat(n.parse().unwrap()));
                    rest = tail;
                }
                json!(out + rest)
            }
            Value::Array(a) => a.iter().map(expand).collect(),
            v => v.clone(),
        }
    }

    #[test]
    fn events_and_errors_are_nodes() {
        let file = std::env::var("RT_HTTP_PARSER_CASES").unwrap_or(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/parser.json").into());
        let cases: Vec<(u8, Value, u8, Value)> = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let total = cases.len();
        let mut wrong = vec![];
        for (kind, chunks, skip, want) in cases {
            let chunks: Vec<String> = serde_json::from_value(expand(&chunks)).unwrap();
            let bytes: Vec<Bytes> = chunks.iter().map(|c| c.chars().map(|c| c as u8).collect::<Vec<u8>>().into()).collect();
            let kind = if kind == 1 { Kind::Request } else { Kind::Response };
            let got = Value::Array(run(kind, &bytes, [Skip::None, Skip::Body, Skip::Upgrade][skip as usize]));
            let want = expand(&want);
            if got != want {
                wrong.push((chunks.concat().len() + chunks.len(), json!([kind == Kind::Request, chunks, skip]).to_string(), want.to_string(), got.to_string()));
            }
        }
        wrong.sort();
        // One example of each kind of difference, the shortest.
        let last = |s: &str| s.rsplit("\",\"").next().unwrap_or("").trim_end_matches(|c: char| !c.is_alphabetic()).to_string();
        let mut kinds: Vec<((String, String), usize, String)> = vec![];
        let cut = |s: &str| s.chars().take(500).collect::<String>();
        for (_, c, w, g) in &wrong {
            let kind = (last(w), last(g));
            match kinds.iter_mut().find(|k| k.0 == kind) {
                Some(k) => k.1 += 1,
                None => kinds.push((kind, 1, format!("{}\n  node {}\n  port {}", cut(c), cut(w), cut(g)))),
            }
        }
        let shown: Vec<String> = kinds.iter().take(25).map(|(_, n, text)| format!("{n}x {text}")).collect();
        assert!(wrong.is_empty(), "{} of {total} differ\n{}", wrong.len(), shown.join("\n"));
    }
}
