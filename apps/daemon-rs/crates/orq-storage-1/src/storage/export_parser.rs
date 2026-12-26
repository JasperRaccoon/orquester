//! Port of apps/daemon/src/storage/export-parser.ts
//!
//! Streaming reader for gdu's ncdu-format JSON export:
//!
//! ```text
//! [1, 2, {"progname":"gdu","progver":"v5.39.0",…},
//!  [{"name":"<abs root>","asize":…,"dsize":…,"read_error":true?}, child, …]]
//! ```
//!
//! where a file child is an object (`name`, `asize`, `dsize`, and `ino` + `hlnkc` for a multiply-linked inode) and a subdirectory child
//! is an array `[{dirinfo}, child, …]`. The export is tokenized chunk by chunk and pruned as each directory closes: memory stays bounded
//! by the kept tree, the open path and the hard-link inode set, never by the export.
//!
//! Sizes are recomputed from the children: disk usage from `dsize`, apparent from `asize`, every multiply-linked inode counted once (the
//! first link in export order, as gdu does). A directory's own blocks are what gdu's total for it exceeds the sum of its children by.
use super::tree::{ScanNode, ScanNodeRef, SmallerEntries};
use rt::abort::AbortSignal;
use rt::stream::Readable;
use rt::{Error, Result};
use std::collections::HashSet;

/// What [`parse_gdu_export`] read. A clone shares the tree.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedScan {
    pub root: ScanNodeRef,
    /// gdu's `progver`, e.g. "v5.39.0"; `None` when the export carried none.
    pub scanner_version: Option<String>,
    /// Directories marked `read_error` (contents missing from the totals).
    pub unreadable_dirs: i64,
}

/// What [`parse_gdu_export`] keeps.
#[derive(Clone, Debug, Default)]
pub struct PruneOptions {
    /// Entries (files, or directories in total) smaller than this are folded into their directory's `smaller` aggregate instead of being
    /// kept.
    pub min_keep_bytes: i64,
    /// Small unreadable directories are kept anyway (so the map can flag them), up to this many per scan. Default 2000.
    pub max_unreadable_kept: Option<i64>,
    /// Stop with this signal's reason between chunks.
    pub signal: Option<AbortSignal>,
}

// ---------------------------------------------------------------------------
// Tokenizer
// ---------------------------------------------------------------------------

/// What [`JsonTokenizer`] reports to. An error stops the reading.
pub(super) trait JsonHandler {
    fn start_array(&mut self) -> Result<()>;
    fn end_array(&mut self) -> Result<()>;
    fn start_object(&mut self) -> Result<()>;
    fn end_object(&mut self) -> Result<()>;
    fn key(&mut self, key: &str) -> Result<()>;
    fn string(&mut self, value: &str) -> Result<()>;
    fn number(&mut self, value: f64) -> Result<()>;
    /// `None` is `null`.
    fn literal(&mut self, value: Option<bool>) -> Result<()>;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Value,
    AfterValue,
    Key,
    Colon,
    String,
    Escape,
    Unicode,
    Number,
    Literal,
    Done,
}

struct Literal {
    text: &'static str,
    value: Option<bool>,
}

fn literal_of(c: u8) -> Option<&'static Literal> {
    match c {
        b't' => Some(&Literal { text: "true", value: Some(true) }),
        b'f' => Some(&Literal { text: "false", value: Some(false) }),
        b'n' => Some(&Literal { text: "null", value: None }),
        _ => None,
    }
}

fn simple_escape(c: u8) -> Option<char> {
    Some(match c {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\u{8}',
        b'f' => '\u{c}',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        _ => return None,
    })
}

/// A string under construction. Its `\u` escapes are UTF-16 units: a high surrogate waits here for its other half.
#[derive(Default)]
struct Decoded {
    text: String,
    high: Option<u16>,
}
impl Decoded {
    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.high.is_none()
    }
    fn settle(&mut self) {
        if self.high.take().is_some() {
            self.text.push(char::REPLACEMENT_CHARACTER);
        }
    }
    fn push_char(&mut self, c: char) {
        self.settle();
        self.text.push(c);
    }
    fn push_unit(&mut self, unit: u16) {
        if let (Some(high), 0xdc00..=0xdfff) = (self.high, unit) {
            self.high = None;
            self.text.push_str(&String::from_utf16_lossy(&[high, unit]));
            return;
        }
        self.settle();
        match unit {
            0xd800..=0xdbff => self.high = Some(unit),
            _ => self.text.push(char::from_u32(u32::from(unit)).unwrap_or(char::REPLACEMENT_CHARACTER)),
        }
    }
    /// Raw bytes of the text, moved out of `raw`.
    fn push_raw(&mut self, raw: &mut Vec<u8>) {
        if raw.is_empty() {
            return;
        }
        self.settle();
        self.text.push_str(&String::from_utf8_lossy(raw));
        raw.clear();
    }
    fn take(&mut self) -> String {
        self.settle();
        std::mem::take(&mut self.text)
    }
}

/// A push tokenizer for any RFC 8259 JSON text; containers are reported, never built, so no nesting is too deep for it.
pub(super) struct JsonTokenizer<'h, H> {
    handler: &'h mut H,
    state: State,
    /// After `[` / `{`: the closer is allowed in place of a value / key.
    allow_close: bool,
    /// Open containers, true = object.
    containers: Vec<bool>,
    string_is_key: bool,
    /// The run of a string's bytes since its last escape, when it spans chunks.
    raw: Vec<u8>,
    decoded: Decoded,
    unicode_value: u16,
    unicode_digits: u32,
    number_text: String,
    number_value: f64,
    number_negative: bool,
    number_digits: u32,
    number_simple: bool,
    literal: Option<&'static Literal>,
    literal_index: usize,
    offset: usize,
}
impl<'h, H: JsonHandler> JsonTokenizer<'h, H> {
    pub(super) fn new(handler: &'h mut H) -> Self {
        Self {
            handler,
            state: State::Value,
            allow_close: false,
            containers: Vec::new(),
            string_is_key: false,
            raw: Vec::new(),
            decoded: Decoded::default(),
            unicode_value: 0,
            unicode_digits: 0,
            number_text: String::new(),
            number_value: 0.0,
            number_negative: false,
            number_digits: 0,
            number_simple: true,
            literal: None,
            literal_index: 0,
            offset: 0,
        }
    }

    fn fail<T>(&self, what: &str, at: usize) -> Result<T> {
        Err(Error::new(format!("Malformed scan export at byte {}: {what}.", self.offset + at)))
    }

    fn value_done(&mut self) {
        self.state = if self.containers.is_empty() { State::Done } else { State::AfterValue };
    }

    fn emit_string(&mut self, value: &str) -> Result<()> {
        if self.string_is_key {
            self.handler.key(value)?;
            self.state = State::Colon;
        } else {
            self.handler.string(value)?;
            self.value_done();
        }
        Ok(())
    }

    fn finish_number(&mut self, at: usize) -> Result<()> {
        let value = if self.number_simple {
            if self.number_digits == 0 {
                return self.fail("a number without digits", at);
            }
            if self.number_negative { -self.number_value } else { self.number_value }
        } else {
            let value = rt::num::number(&self.number_text);
            if !value.is_finite() {
                return self.fail(&format!("bad number {}", rt::json::quote(&rt::str16::slice(&self.number_text, 0, 40))), at);
            }
            value
        };
        self.handler.number(value)?;
        self.value_done();
        Ok(())
    }

    pub(super) fn write(&mut self, buf: &[u8]) -> Result<()> {
        let length = buf.len();
        let mut i = 0;
        while i < length {
            let c = buf[i];
            match self.state {
                State::String => {
                    let start = i;
                    while i < length && buf[i] != b'"' && buf[i] != b'\\' {
                        i += 1;
                    }
                    let run = &buf[start..i];
                    if i == length {
                        // The run continues in the next chunk: a UTF-8 sequence may be cut in two here.
                        self.raw.extend_from_slice(run);
                        break;
                    }
                    let quote = buf[i] == b'"';
                    i += 1;
                    if quote && self.raw.is_empty() && self.decoded.is_empty() {
                        self.emit_string(&String::from_utf8_lossy(run))?;
                        continue;
                    }
                    self.raw.extend_from_slice(run);
                    self.decoded.push_raw(&mut self.raw);
                    if quote {
                        let value = self.decoded.take();
                        self.emit_string(&value)?;
                    } else {
                        self.state = State::Escape;
                    }
                }
                State::Escape => {
                    if c == b'u' {
                        self.state = State::Unicode;
                        self.unicode_value = 0;
                        self.unicode_digits = 0;
                    } else {
                        let Some(text) = simple_escape(c) else { return self.fail("an invalid string escape", i) };
                        self.decoded.push_char(text);
                        self.state = State::String;
                    }
                    i += 1;
                }
                State::Unicode => {
                    let Some(digit) = char::from(c).to_digit(16) else { return self.fail("an invalid \\u escape", i) };
                    self.unicode_value = (self.unicode_value << 4) | digit as u16;
                    i += 1;
                    self.unicode_digits += 1;
                    if self.unicode_digits == 4 {
                        // A surrogate pair arrives as two escapes; their UTF-16 halves join in the string.
                        self.decoded.push_unit(self.unicode_value);
                        self.state = State::String;
                    }
                }
                State::Number => match c {
                    b'0'..=b'9' => {
                        if self.number_simple {
                            self.number_value = self.number_value * 10.0 + f64::from(c - b'0');
                            self.number_digits += 1;
                        } else {
                            self.number_text.push(char::from(c));
                        }
                        i += 1;
                    }
                    b'.' | b'e' | b'E' | b'+' | b'-' => {
                        if self.number_simple {
                            // Integers are read digit by digit; a fraction or exponent is left to Number().
                            self.number_simple = false;
                            self.number_text = if self.number_negative { "-".to_owned() } else { String::new() };
                            if self.number_digits > 0 {
                                self.number_text.push_str(&rt::num::to_string(self.number_value));
                            }
                        }
                        self.number_text.push(char::from(c));
                        i += 1;
                    }
                    // The delimiter is read again in the new state.
                    _ => self.finish_number(i)?,
                },
                State::Literal => {
                    let Some(literal) = self.literal else { return self.fail("expected a value", i) };
                    if literal.text.as_bytes().get(self.literal_index) != Some(&c) {
                        return self.fail(&format!("expected {}", literal.text), i);
                    }
                    i += 1;
                    self.literal_index += 1;
                    if self.literal_index == literal.text.len() {
                        self.handler.literal(literal.value)?;
                        self.value_done();
                    }
                }
                State::Value | State::AfterValue | State::Key | State::Colon | State::Done => i = self.structural(c, i)?,
            }
        }
        self.offset += length;
        Ok(())
    }

    /// Whitespace and structure between tokens; returns the next index.
    fn structural(&mut self, c: u8, i: usize) -> Result<usize> {
        if matches!(c, b' ' | b'\n' | b'\r' | b'\t') {
            return Ok(i + 1);
        }
        match self.state {
            State::Value => self.value_start(c, i),
            State::AfterValue => {
                let in_object = self.containers.last() == Some(&true);
                if c == b',' {
                    self.state = if in_object { State::Key } else { State::Value };
                    self.allow_close = false;
                    return Ok(i + 1);
                }
                if c == if in_object { b'}' } else { b']' } {
                    return self.close(in_object, i);
                }
                self.fail("expected , or a closing bracket", i)
            }
            State::Key => {
                if c == b'"' {
                    self.string_is_key = true;
                    self.state = State::String;
                    return Ok(i + 1);
                }
                if c == b'}' && self.allow_close {
                    return self.close(true, i);
                }
                self.fail("expected a key", i)
            }
            State::Colon => {
                if c != b':' {
                    return self.fail("expected :", i);
                }
                self.state = State::Value;
                self.allow_close = false;
                Ok(i + 1)
            }
            _ => self.fail("data after the end", i),
        }
    }

    fn value_start(&mut self, c: u8, i: usize) -> Result<usize> {
        if c == b'"' {
            self.string_is_key = false;
            self.state = State::String;
            return Ok(i + 1);
        }
        if c == b'[' || c == b'{' {
            let object = c == b'{';
            self.containers.push(object);
            if object {
                self.handler.start_object()?;
            } else {
                self.handler.start_array()?;
            }
            self.state = if object { State::Key } else { State::Value };
            self.allow_close = true;
            return Ok(i + 1);
        }
        if c == b']' && self.allow_close && self.containers.last() == Some(&false) {
            return self.close(false, i);
        }
        if c == b'-' || c.is_ascii_digit() {
            self.state = State::Number;
            self.number_simple = true;
            self.number_value = 0.0;
            self.number_digits = 0;
            self.number_negative = c == b'-';
            return Ok(if c == b'-' { i + 1 } else { i });
        }
        if let Some(literal) = literal_of(c) {
            self.literal = Some(literal);
            self.literal_index = 0;
            self.state = State::Literal;
            return Ok(i);
        }
        self.fail("expected a value", i)
    }

    fn close(&mut self, object: bool, i: usize) -> Result<usize> {
        self.containers.pop();
        if object {
            self.handler.end_object()?;
        } else {
            self.handler.end_array()?;
        }
        self.value_done();
        Ok(i + 1)
    }

    pub(super) fn end(&mut self) -> Result<()> {
        if self.state == State::Number {
            self.finish_number(0)?;
        }
        if self.state != State::Done {
            return Err(Error::new("The scan export ended early (truncated)."));
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// gdu export → pruned tree
// ---------------------------------------------------------------------------

#[derive(Default)]
struct DirFrame {
    name: String,
    /// gdu's own totals for the directory (used to recover the directory's own blocks).
    gdu_usage: i64,
    gdu_apparent: i64,
    unreadable: bool,
    has_info: bool,
    size: i64,
    apparent: i64,
    items: i64,
    kept: Vec<ScanNodeRef>,
    smaller: SmallerEntries,
}
impl DirFrame {
    fn into_node(mut self, size: i64, apparent: i64) -> ScanNodeRef {
        self.kept.sort_by_key(|node| std::cmp::Reverse(node.borrow().size));
        ScanNodeRef::new(ScanNode {
            name: self.name,
            size,
            apparent,
            items: self.items,
            dir: true,
            unreadable: self.unreadable,
            children: Some(self.kept),
            smaller: (self.smaller.items > 0).then_some(self.smaller),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Frame {
    Top,
    Meta,
    Dir,
    Entry,
}

/// The keys the builder reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Name,
    Dsize,
    Asize,
    Ino,
    Hlnkc,
    ReadError,
    Progver,
    Other,
}

/// The entry object being read.
#[derive(Default)]
struct Entry {
    is_info: bool,
    name: Option<String>,
    asize: i64,
    dsize: i64,
    ino: Option<f64>,
    hard_linked: bool,
    read_error: bool,
}

struct GduExportBuilder {
    min_keep_bytes: i64,
    max_unreadable_kept: i64,
    frames: Vec<Frame>,
    dirs: Vec<DirFrame>,
    /// Depth inside a value nobody needs (nested containers in an entry or the header).
    skip_depth: usize,
    top_index: usize,
    current_key: Key,
    entry: Entry,
    /// Inode numbers as JS numbers (their bits), as the export gives them.
    linked_inodes: HashSet<u64>,
    unreadable_kept: i64,
    root: Option<ScanNodeRef>,
    scanner_version: Option<String>,
    unreadable_dirs: i64,
}
impl GduExportBuilder {
    fn new(options: &PruneOptions) -> Self {
        Self {
            min_keep_bytes: options.min_keep_bytes,
            max_unreadable_kept: options.max_unreadable_kept.unwrap_or(2000),
            frames: Vec::new(),
            dirs: Vec::new(),
            skip_depth: 0,
            top_index: 0,
            current_key: Key::Other,
            entry: Entry::default(),
            linked_inodes: HashSet::new(),
            unreadable_kept: 0,
            root: None,
            scanner_version: None,
            unreadable_dirs: 0,
        }
    }

    fn bad<T>(what: &str) -> Result<T> {
        Err(Error::new(format!("Unexpected scan export structure: {what}.")))
    }

    fn dir_has_info(&self) -> bool {
        self.dirs.last().is_some_and(|dir| dir.has_info)
    }

    fn push_dir(&mut self) -> Result<()> {
        if self.root.is_some() {
            return Self::bad("more than one root");
        }
        self.frames.push(Frame::Dir);
        self.dirs.push(DirFrame { items: 1, ..DirFrame::default() });
        Ok(())
    }

    fn scalar(&mut self) -> Option<Frame> {
        if self.skip_depth > 0 {
            return None;
        }
        let frame = self.frames.last().copied();
        if frame == Some(Frame::Top) {
            self.top_index += 1;
        }
        frame
    }

    fn result(self) -> Result<ParsedScan> {
        match self.root {
            Some(root) => Ok(ParsedScan { root, scanner_version: self.scanner_version, unreadable_dirs: self.unreadable_dirs }),
            None => Self::bad("no root directory"),
        }
    }
}
impl JsonHandler for GduExportBuilder {
    fn start_array(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth += 1;
            return Ok(());
        }
        match self.frames.last() {
            None => self.frames.push(Frame::Top),
            Some(Frame::Top) => {
                let index = self.top_index;
                self.top_index += 1;
                if index == 3 {
                    return self.push_dir();
                }
                self.skip_depth = 1;
            }
            Some(Frame::Dir) => {
                if !self.dir_has_info() {
                    return Self::bad("a directory without its info object");
                }
                return self.push_dir();
            }
            Some(Frame::Meta | Frame::Entry) => self.skip_depth = 1,
        }
        Ok(())
    }

    fn start_object(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth += 1;
            return Ok(());
        }
        match self.frames.last() {
            Some(Frame::Top) => {
                let index = self.top_index;
                self.top_index += 1;
                if index == 2 {
                    self.frames.push(Frame::Meta);
                } else {
                    self.skip_depth = 1;
                }
            }
            Some(Frame::Dir) => {
                self.entry = Entry { is_info: !self.dir_has_info(), ..Entry::default() };
                self.frames.push(Frame::Entry);
            }
            None => return Self::bad("the export is not an array"),
            Some(Frame::Meta | Frame::Entry) => self.skip_depth = 1,
        }
        Ok(())
    }

    fn key(&mut self, key: &str) -> Result<()> {
        if self.skip_depth == 0 {
            self.current_key = match key {
                "name" => Key::Name,
                "dsize" => Key::Dsize,
                "asize" => Key::Asize,
                "ino" => Key::Ino,
                "hlnkc" => Key::Hlnkc,
                "read_error" => Key::ReadError,
                "progver" => Key::Progver,
                _ => Key::Other,
            };
        }
        Ok(())
    }

    fn string(&mut self, value: &str) -> Result<()> {
        match (self.scalar(), self.current_key) {
            (Some(Frame::Entry), Key::Name) => self.entry.name = Some(value.to_owned()),
            (Some(Frame::Meta), Key::Progver) => self.scanner_version = Some(value.to_owned()),
            _ => {}
        }
        Ok(())
    }

    fn number(&mut self, value: f64) -> Result<()> {
        if self.scalar() != Some(Frame::Entry) {
            return Ok(());
        }
        match self.current_key {
            Key::Asize => self.entry.asize = value.max(0.0) as i64,
            Key::Dsize => self.entry.dsize = value.max(0.0) as i64,
            Key::Ino => self.entry.ino = Some(value),
            _ => {}
        }
        Ok(())
    }

    fn literal(&mut self, value: Option<bool>) -> Result<()> {
        if self.scalar() != Some(Frame::Entry) {
            return Ok(());
        }
        match self.current_key {
            Key::Hlnkc => self.entry.hard_linked = value == Some(true),
            Key::ReadError => self.entry.read_error = value == Some(true),
            _ => {}
        }
        Ok(())
    }

    fn end_object(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth -= 1;
            return Ok(());
        }
        if self.frames.pop() != Some(Frame::Entry) {
            return Ok(());
        }
        let entry = std::mem::take(&mut self.entry);
        let Some(name) = entry.name else { return Self::bad("an entry without a name") };
        let Some(dir) = self.dirs.last_mut() else { return Ok(()) };
        if entry.is_info {
            dir.name = name;
            dir.gdu_usage = entry.dsize;
            dir.gdu_apparent = entry.asize;
            dir.unreadable = entry.read_error;
            dir.has_info = true;
            return Ok(());
        }
        let (mut size, mut apparent) = (entry.dsize, entry.asize);
        // `+ 0.0`: -0 and 0 are one number.
        if let Some(ino) = entry.ino.filter(|ino| entry.hard_linked && *ino >= 0.0)
            && !self.linked_inodes.insert((ino + 0.0).to_bits())
        {
            size = 0;
            apparent = 0;
        }
        dir.size += size;
        dir.apparent += apparent;
        dir.items += 1;
        if size >= self.min_keep_bytes {
            dir.kept.push(ScanNodeRef::new(ScanNode { name, size, apparent, items: 1, ..ScanNode::default() }));
        } else {
            dir.smaller.size += size;
            dir.smaller.apparent += apparent;
            dir.smaller.items += 1;
        }
        Ok(())
    }

    fn end_array(&mut self) -> Result<()> {
        if self.skip_depth > 0 {
            self.skip_depth -= 1;
            return Ok(());
        }
        if self.frames.pop() != Some(Frame::Dir) {
            return Ok(());
        }
        let Some(dir) = self.dirs.pop() else { return Ok(()) };
        if !dir.has_info {
            return Self::bad("an empty directory array");
        }
        // gdu's figure includes the directory's own blocks; ours is its children.
        let size = dir.size.max(dir.gdu_usage);
        let apparent = dir.apparent.max(dir.gdu_apparent);
        if dir.unreadable {
            self.unreadable_dirs += 1;
        }
        let Some(parent) = self.dirs.last_mut() else {
            self.root = Some(dir.into_node(size, apparent));
            return Ok(());
        };
        parent.size += size;
        parent.apparent += apparent;
        parent.items += dir.items;
        let keep_unreadable = dir.unreadable && self.unreadable_kept < self.max_unreadable_kept;
        if size >= self.min_keep_bytes || keep_unreadable {
            if size < self.min_keep_bytes {
                self.unreadable_kept += 1;
            }
            parent.kept.push(dir.into_node(size, apparent));
        } else {
            parent.smaller.size += size;
            parent.smaller.apparent += apparent;
            parent.smaller.items += dir.items;
        }
        Ok(())
    }
}

/// Parse and prune a gdu export read from `source` (e.g. `create_read_stream(file)`, or `Readable::from_chunks` of texts or bytes).
pub async fn parse_gdu_export(source: Readable, options: PruneOptions) -> Result<ParsedScan> {
    let mut builder = GduExportBuilder::new(&options);
    let mut tokenizer = JsonTokenizer::new(&mut builder);
    let aborted = || options.signal.as_ref().map_or(Ok(()), AbortSignal::throw_if_aborted);
    let mut chunks = source.iter();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        aborted()?;
        tokenizer.write(&chunk)?;
    }
    aborted()?;
    tokenizer.end()?;
    builder.result()
}

#[cfg(test)]
#[path = "export_parser_test.rs"]
mod export_parser_test;
