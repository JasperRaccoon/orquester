//! `RegExp`. `re!("pattern", "gi")` is a literal, compiled once per call site; `Regex::new` is `new RegExp(..)`.
//!
//! A `Regex` has no `lastIndex`: every method is a pure function of its arguments. TS loops of
//! `while ((m = re.exec(s)))` are `for m in re.match_all(s)`; code that sets `lastIndex` passes it to `exec_at`.
//! Positions come in both units: `start()`/`end()`/`range()` are byte offsets for slicing a Rust `&str`,
//! `index()`/`last_index()` count UTF-16 units as JS's `m.index` and `re.lastIndex` do.
use crate::regex_syntax;
use crate::str16;
use regex_automata::{Anchored, Input, meta};
use regress::Match as Raw;
use rt_core::{Error, Result};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::ops::Range;
use std::sync::atomic::{self, AtomicUsize};
use std::sync::{Arc, OnceLock};

/// `/pattern/flags` as a `&'static Regex`, compiled at the first use of this call site. A pattern JS would
/// refuse panics there, as the literal would not load in JS.
#[macro_export]
macro_rules! re {
    ($pattern:expr) => {
        $crate::re!($pattern, "")
    };
    ($pattern:expr, $flags:expr) => {{
        static RE: ::std::sync::OnceLock<$crate::regex::Regex> = ::std::sync::OnceLock::new();
        RE.get_or_init(|| match $crate::regex::Regex::new($pattern, $flags) {
            Ok(re) => re,
            Err(e) => panic!("{e}"),
        })
    }};
}

/// A compiled regular expression. Cheap to share; not cheap to build in a loop.
#[derive(Clone)]
pub struct Regex {
    source: String,
    flags: String,
    compiled: regress::Regex,
    /// Group names in source order with their group numbers.
    names: Option<Arc<[(String, usize)]>>,
    groups: usize,
    global: bool,
    sticky: bool,
    ignore_case: bool,
    /// `u` or `v`: characters, not UTF-16 units.
    unicode: bool,
    /// Can match half of a surrogate pair, so text with astral characters is matched as UTF-16.
    halves: bool,
    /// Names a character past U+00FF. The engine's ASCII mode takes a loop over one (`\uFEFF?`) for a failed match instead
    /// of an empty one, so such a regex always reads its text as UTF-8.
    wide: bool,
    finder: Arc<Finder>,
}

/// Skips to where a match may begin, or tells there is none, which the backtracking engine is slow at. Built once the
/// regex has read enough text to pay for it.
struct Finder {
    pattern: String,
    exact: bool,
    read: AtomicUsize,
    built: OnceLock<Option<meta::Regex>>,
}
impl Finder {
    const WORTH_IT: usize = 4096;
    /// The finder, when `len` more bytes make it worth having.
    fn get(&self, len: usize) -> Option<&meta::Regex> {
        if let Some(built) = self.built.get() {
            return built.as_ref();
        }
        if self.read.fetch_add(len + 16, atomic::Ordering::Relaxed) < Self::WORTH_IT {
            return None;
        }
        let limits = meta::Config::new().nfa_size_limit(Some(1 << 20)).onepass(false).backtrack(false);
        self.built.get_or_init(|| meta::Regex::builder().configure(limits).build(&self.pattern).ok()).as_ref()
    }
}

impl fmt::Debug for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
/// `String(re)`: `/source/flags`.
impl fmt::Display for Regex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "/{}/{}", self.source, self.flags)
    }
}

impl Regex {
    /// `new RegExp(pattern, flags)`; the error is V8's `SyntaxError`, word for word.
    pub fn new(pattern: &str, flags: &str) -> Result<Regex> {
        let syntax = |m: String| Error::named("SyntaxError", m);
        let known = |c: char| "dgimsuvy".contains(c);
        if !flags.chars().all(known) || flags.char_indices().any(|(i, c)| flags[..i].contains(c)) || (flags.contains('u') && flags.contains('v')) {
            return Err(syntax(format!("Invalid flags supplied to RegExp constructor '{flags}'")));
        }
        let unicode = flags.contains(['u', 'v']);
        let info = regex_syntax::check(pattern, flags).map_err(|m| syntax(format!("Invalid regular expression: /{pattern}/{flags}: {m}")))?;
        let engine: String = flags.chars().filter(|c| "msuv".contains(*c) || (*c == 'i' && unicode)).collect();
        let compiled = regress::Regex::with_flags(&info.source, engine.as_str()).map_err(|e| syntax(format!("Invalid regular expression: /{pattern}/{flags}: {e}")))?;
        let mut sorted: Vec<char> = flags.chars().collect();
        sorted.sort_unstable();
        Ok(Regex {
            wide: !info.source.is_ascii() || info.source.split("\\u").skip(1).any(|escape| !escape.starts_with("00")),
            source: if pattern.is_empty() { "(?:)".into() } else { pattern.into() },
            flags: sorted.into_iter().collect(),
            compiled,
            names: (!info.names.is_empty()).then(|| info.names.into()),
            groups: info.groups,
            global: flags.contains('g'),
            sticky: flags.contains('y'),
            ignore_case: flags.contains('i'),
            unicode,
            halves: !unicode && info.halves,
            finder: Arc::new(Finder { pattern: info.finder, exact: info.exact, read: AtomicUsize::new(0), built: OnceLock::new() }),
        })
    }
    /// `re.source`.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// `re.flags`.
    pub fn flags(&self) -> &str {
        &self.flags
    }

    /// `re.test(s)`.
    pub fn test(&self, s: &str) -> bool {
        let scan = self.scan(s, 0);
        if let (true, Mode::Ascii | Mode::Utf8) = (self.finder.exact, &scan.mode) {
            if let Some(finder) = self.finder.get(s.len()) {
                return finder.is_match(Input::new(s).anchored(self.anchored()));
            }
        }
        scan.hit(0).0.is_some()
    }
    /// `re.exec(s)` on a fresh regex, and `s.match(re)` without `g`: the first match.
    pub fn exec<'t>(&self, s: &'t str) -> Option<Match<'t>> {
        self.scan(s, 0).next()
    }
    /// `re.lastIndex = last_index; re.exec(s)`, `last_index` in UTF-16 units. A sticky regex matches only there.
    pub fn exec_at<'t>(&self, s: &'t str, last_index: usize) -> Option<Match<'t>> {
        if s.is_ascii() {
            return if last_index > s.len() { None } else { self.scan(s, last_index).next() };
        }
        let byte = str16::byte_index(s, last_index);
        let at = str16::unit_index(s, byte);
        if at == last_index {
            return self.scan(s, byte).next();
        }
        if at < last_index && byte == s.len() {
            return None;
        }
        // Inside a surrogate pair.
        if self.unicode { self.scan(s, byte).next() } else { Scan::units(self, s, last_index).next() }
    }
    /// `exec_at` with a byte offset (on a character boundary; one past the end finds nothing): what a tokenizer
    /// loop should use, passing `m.end()` on.
    pub fn exec_from<'t>(&self, s: &'t str, byte: usize) -> Option<Match<'t>> {
        if s.is_char_boundary(byte) { self.scan(s, byte).next() } else { None }
    }
    /// `s.matchAll(re)`: every match, lazily, whether or not `g` is set.
    pub fn match_all<'r, 't>(&'r self, s: &'t str) -> Matches<'r, 't> {
        Matches(self.scan(s, 0))
    }
    /// `s.match(re)` with `g`: the matched texts; empty where JS gives `null`.
    pub fn match_strs<'t>(&self, s: &'t str) -> Vec<&'t str> {
        self.match_all(s).map(|m| m.text()).collect()
    }
    /// `s.search(re)` in UTF-16 units; `None` is -1.
    pub fn search(&self, s: &str) -> Option<usize> {
        self.exec(s).map(|m| m.index())
    }

    /// `s.replace(re, replacement)`: the first match, or all with `g` (`replaceAll` needs `g`).
    /// `$1`, `$<name>`, `$&`, `` $` ``, `$'` and `$$` expand.
    pub fn replace(&self, s: &str, replacement: &str) -> String {
        if !replacement.contains('$') {
            return self.rewrite(s, |_, out| out.push_str(replacement));
        }
        self.rewrite(s, |m, out| m.expand(replacement, out))
    }
    /// `s.replace(re, (match, …) => …)`: the callback's text goes in as is, no `$` expansion.
    pub fn replace_with<R: AsRef<str>>(&self, s: &str, mut f: impl FnMut(&Match<'_>) -> R) -> String {
        self.rewrite(s, |m, out| out.push_str(f(m).as_ref()))
    }
    /// `replace_with` whose callback can throw.
    pub fn try_replace_with<R: AsRef<str>>(&self, s: &str, mut f: impl FnMut(&Match<'_>) -> Result<R>) -> Result<String> {
        let mut failed = None;
        let out = self.rewrite(s, |m, out| {
            if failed.is_none() {
                match f(m) {
                    Ok(r) => out.push_str(r.as_ref()),
                    Err(e) => failed = Some(e),
                }
            }
        });
        failed.map_or(Ok(out), Err)
    }
    fn rewrite(&self, s: &str, mut f: impl FnMut(&Match<'_>, &mut String)) -> String {
        let mut out = String::new();
        // The end of the last match: a byte offset, and whether it is inside the character there.
        let (mut last, mut half) = (0, false);
        for m in self.scan(s, 0).take(if self.global { usize::MAX } else { 1 }) {
            if out.capacity() == 0 {
                out.reserve(s.len() + 16);
            }
            let to = m.spans[0].clone().unwrap_or_default();
            out.push_str(&between(s, (last, half), (to.start, to.start_half)));
            f(&m, &mut out);
            (last, half) = (to.end, to.end_half);
        }
        if last == 0 && !half && out.is_empty() {
            return s.to_owned();
        }
        out.push_str(&between(s, (last, half), (s.len(), false)));
        out
    }

    /// `s.split(re)`: captured groups are spliced in, an unset one as `""`. Pieces are cut as `Match::get`'s texts are.
    pub fn split<'t>(&self, s: &'t str) -> Vec<&'t str> {
        self.split_limit(s, usize::MAX)
    }
    /// `s.split(re, limit)`.
    pub fn split_limit<'t>(&self, s: &'t str, limit: usize) -> Vec<&'t str> {
        let mut out = Vec::new();
        if limit == 0 {
            return out;
        }
        if s.is_empty() {
            if !self.test(s) {
                out.push(s);
            }
            return out;
        }
        let end = Pos { byte: s.len(), half: false };
        let mut last = Pos { byte: 0, half: false };
        for m in self.scan(s, 0) {
            let Some(at) = m.spans[0].clone() else { continue };
            let (from, to) = (Pos { byte: at.start, half: at.start_half }, Pos { byte: at.end, half: at.end_half });
            // An empty match where the last piece ended, or at the very end, splits nothing.
            if from == to && (from == last || from == end) {
                continue;
            }
            if from == end {
                break;
            }
            out.push(Span { start: last.byte, start_half: last.half, end: from.byte, end_half: from.half }.text(s));
            if out.len() == limit {
                return out;
            }
            for i in 1..m.len() {
                out.push(m.str(i));
                if out.len() == limit {
                    return out;
                }
            }
            last = to;
        }
        out.push(Span { start: last.byte, start_half: last.half, end: s.len(), end_half: false }.text(s));
        out
    }

    fn anchored(&self) -> Anchored {
        if self.sticky { Anchored::Yes } else { Anchored::No }
    }
    fn scan<'r, 't>(&'r self, s: &'t str, byte: usize) -> Scan<'r, 't> {
        let mode = if s.is_ascii() && !self.wide && !(self.ignore_case && self.unicode) {
            Mode::Ascii
        } else if self.halves && memchr::memchr3(0xF0, 0xF1, 0xF2, s.as_bytes()).or_else(|| memchr::memchr2(0xF3, 0xF4, s.as_bytes())).is_some() {
            return Scan::units(self, s, str16::unit_index(s, byte));
        } else {
            Mode::Utf8
        };
        Scan { re: self, s, at: Some(byte), mode }
    }
}

/// `RegExp.escape`'s older and simpler cousin, the `replace(/[.*+?^${}()|[\]\\]/g, "\\$&")` every TS helper uses.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if r".*+?^${}()|[]\".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
struct Pos {
    byte: usize,
    half: bool,
}
/// A byte range; an end marked `half` lies between the two units of the four-byte character starting there.
#[derive(Clone, Default)]
struct Span {
    start: usize,
    start_half: bool,
    end: usize,
    end_half: bool,
}
impl Span {
    fn whole<'t>(&self, s: &'t str) -> Cow<'t, str> {
        between(s, (self.start, self.start_half), (self.end, self.end_half))
    }
    /// The text, borrowed. A lone half is U+FFFD; at the edge of anything longer it is left out (`whole` keeps it).
    fn text<'t>(&self, s: &'t str) -> &'t str {
        let from = if self.start_half { self.start + 4 } else { self.start };
        if from < self.end || (!self.start_half && !self.end_half) {
            return s.get(from..self.end).unwrap_or("");
        }
        if self.start == self.end && self.start_half == self.end_half { "" } else { "\u{FFFD}" }
    }
}
/// `from..to` with every half as U+FFFD.
fn between(s: &str, from: (usize, bool), to: (usize, bool)) -> Cow<'_, str> {
    if !from.1 && !to.1 {
        return s.get(from.0..to.0).unwrap_or("").into();
    }
    if from == to {
        return "".into();
    }
    let start = if from.1 { from.0 + 4 } else { from.0 };
    let mut out = String::from(if from.1 { "\u{FFFD}" } else { "" });
    out.push_str(s.get(start..to.0).unwrap_or(""));
    if to.1 {
        out.push('\u{FFFD}');
    }
    out.into()
}

enum Mode {
    Ascii,
    Utf8,
    /// The text as UTF-16, the byte offset of each unit (a low surrogate has its character's), and one past the end.
    Units(Vec<u16>, Vec<u32>),
}
struct Scan<'r, 't> {
    re: &'r Regex,
    s: &'t str,
    /// Where the next attempt starts (bytes, or units in `Units` mode).
    at: Option<usize>,
    mode: Mode,
}
impl<'r, 't> Scan<'r, 't> {
    fn units(re: &'r Regex, s: &'t str, unit: usize) -> Self {
        let mut units = Vec::with_capacity(s.len());
        let mut bytes = Vec::with_capacity(s.len() + 1);
        for (i, c) in s.char_indices() {
            for u in c.encode_utf16(&mut [0; 2]) {
                units.push(*u);
                bytes.push(i as u32);
            }
        }
        bytes.push(s.len() as u32);
        Scan { re, s, at: Some(unit), mode: Mode::Units(units, bytes) }
    }
    /// The engine's match at or after `at`, and the length of the text in the same unit.
    fn hit(&self, at: usize) -> (Option<Raw>, usize) {
        let re = &self.re.compiled;
        let mut from = at;
        if let (Mode::Ascii | Mode::Utf8, true) = (&self.mode, at <= self.s.len()) {
            if let Some(finder) = self.re.finder.get(self.s.len() - at) {
                match finder.find(Input::new(self.s).range(at..).anchored(self.re.anchored())).map(|m| m.start()) {
                    Some(start) => from = start,
                    None => return (None, self.s.len()),
                }
            }
        }
        let (raw, len) = match &self.mode {
            Mode::Ascii | Mode::Utf8 if at > self.s.len() => return (None, 0),
            Mode::Ascii => (re.find_from_ascii(self.s, from).next(), self.s.len()),
            Mode::Utf8 => (re.find_from(self.s, from).next(), self.s.len()),
            Mode::Units(u, _) if at > u.len() => return (None, 0),
            Mode::Units(u, _) => (re.find_from_ucs2(u, at).next(), u.len()),
        };
        (raw.filter(|m| !self.re.sticky || m.start() == at), len)
    }
}
impl<'t> Iterator for Scan<'_, 't> {
    type Item = Match<'t>;
    fn next(&mut self) -> Option<Match<'t>> {
        let at = self.at.take()?;
        let (raw, len) = self.hit(at);
        let raw = raw?;
        self.at = if raw.end() > raw.start() {
            Some(raw.end())
        } else if raw.end() < len {
            // After an empty match JS moves on by one unit, or by one character with `u`.
            Some(match &self.mode {
                Mode::Utf8 => raw.end() + self.s[raw.end()..].chars().next().map_or(1, char::len_utf8),
                _ => raw.end() + 1,
            })
        } else {
            None
        };
        let span = |r: Range<usize>| match &self.mode {
            Mode::Units(_, bytes) => {
                let half = |i: usize| i > 0 && i < bytes.len() - 1 && bytes[i] == bytes[i - 1];
                Span { start: bytes[r.start] as usize, start_half: half(r.start), end: bytes[r.end] as usize, end_half: half(r.end) }
            }
            _ => Span { start: r.start, start_half: false, end: r.end, end_half: false },
        };
        let mut spans: Vec<Option<Span>> = Vec::with_capacity(self.re.groups + 1);
        spans.extend(raw.groups().map(|g| g.map(span)));
        Some(Match { s: self.s, spans, names: self.re.names.clone() })
    }
}

/// The iterator `match_all` returns.
pub struct Matches<'r, 't>(Scan<'r, 't>);
impl<'t> Iterator for Matches<'_, 't> {
    type Item = Match<'t>;
    fn next(&mut self) -> Option<Match<'t>> {
        self.0.next()
    }
}

/// A match: `m[0]`, `m[1]`, `m.groups.name`, `m.index`. Its texts borrow from the string searched, so one that JS
/// ends in the middle of a surrogate pair (`/^.{0,80}/` over an emoji) stops before it; `whole` has the U+FFFD.
#[derive(Clone)]
pub struct Match<'t> {
    s: &'t str,
    spans: Vec<Option<Span>>,
    names: Option<Arc<[(String, usize)]>>,
}
impl fmt::Debug for Match<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries((0..self.len()).map(|i| self.get(i))).finish()
    }
}
impl<'t> Match<'t> {
    /// `m[i]`; `None` when the group did not take part or does not exist.
    pub fn get(&self, i: usize) -> Option<&'t str> {
        self.spans.get(i)?.as_ref().map(|r| r.text(self.s))
    }
    /// `get`, with a U+FFFD for a half character at either end: what a TS string cut there turns into when written out.
    pub fn whole(&self, i: usize) -> Option<Cow<'t, str>> {
        self.spans.get(i)?.as_ref().map(|r| r.whole(self.s))
    }
    /// `m[i]!` / `m[i] ?? ""`: the group's text, `""` when it did not take part.
    pub fn str(&self, i: usize) -> &'t str {
        self.get(i).unwrap_or("")
    }
    /// `m[0]`.
    pub fn text(&self) -> &'t str {
        self.str(0)
    }
    /// `m.groups?.name`.
    pub fn name(&self, name: &str) -> Option<&'t str> {
        self.names.as_ref()?.iter().filter(|(n, _)| n == name).find_map(|(_, i)| self.get(*i))
    }
    /// `m.groups` as a map, unset groups left out.
    pub fn groups(&self) -> HashMap<String, &'t str> {
        self.names.iter().flat_map(|n| n.iter()).filter_map(|(n, i)| Some((n.clone(), self.get(*i)?))).collect()
    }
    /// `m.length`: the groups plus one.
    pub fn len(&self) -> usize {
        self.spans.len()
    }
    /// Never true: `m[0]` is always there.
    pub fn is_empty(&self) -> bool {
        false
    }
    /// The string searched, `m.input`.
    pub fn input(&self) -> &'t str {
        self.s
    }
    /// `m.index`, in UTF-16 units. To slice in Rust use `start()`.
    pub fn index(&self) -> usize {
        self.spans[0].as_ref().map_or(0, |r| str16::unit_index(self.s, r.start) + r.start_half as usize)
    }
    /// `re.lastIndex` after this match: `m.index + m[0].length`, in UTF-16 units.
    pub fn last_index(&self) -> usize {
        self.spans[0].as_ref().map_or(0, |r| str16::unit_index(self.s, r.end) + r.end_half as usize)
    }
    /// Where the match starts, in bytes.
    pub fn start(&self) -> usize {
        self.range().start
    }
    /// Where the match ends, in bytes.
    pub fn end(&self) -> usize {
        self.range().end
    }
    /// The match's byte range.
    pub fn range(&self) -> Range<usize> {
        self.group_range(0).unwrap_or(0..0)
    }
    /// Group `i`'s byte range.
    pub fn group_range(&self, i: usize) -> Option<Range<usize>> {
        self.spans.get(i)?.as_ref().map(|r| r.start..r.end)
    }
    /// `m.input.slice(0, m.index)`.
    pub fn before(&self) -> &'t str {
        self.s.get(..self.start()).unwrap_or("")
    }
    /// `m.input.slice(m.index + m[0].length)`.
    pub fn after(&self) -> &'t str {
        self.s.get(self.end()..).unwrap_or("")
    }

    fn expand(&self, template: &str, out: &mut String) {
        let group = |i: usize| self.whole(i).unwrap_or_default();
        let at = self.spans[0].clone().unwrap_or_default();
        let b = template.as_bytes();
        let mut rest = 0;
        while let Some(i) = template[rest..].find('$').map(|i| i + rest) {
            out.push_str(&template[rest..i]);
            rest = i + 2;
            let digit = |at: usize| b.get(at).filter(|c| c.is_ascii_digit()).map(|c| (c - b'0') as usize);
            match b.get(i + 1) {
                Some(b'$') => out.push('$'),
                Some(b'&') => out.push_str(&group(0)),
                Some(b'`') => out.push_str(&between(self.s, (0, false), (at.start, at.start_half))),
                Some(b'\'') => out.push_str(&between(self.s, (at.end, at.end_half), (self.s.len(), false))),
                Some(b'<') if self.names.is_some() => match template[i..].find('>') {
                    Some(close) => {
                        let name = &template[i + 2..i + close];
                        let named = self.names.iter().flat_map(|n| n.iter()).filter(|(n, _)| n == name);
                        out.push_str(&named.filter_map(|(_, i)| self.whole(*i)).next().unwrap_or_default());
                        rest = i + close + 1;
                    }
                    None => out.push_str("$<"),
                },
                Some(b'0'..=b'9') => {
                    let one = digit(i + 1).unwrap_or(0);
                    let two = digit(i + 2).map(|d| one * 10 + d).filter(|n| (1..self.len()).contains(n));
                    if let Some(n) = two {
                        out.push_str(&group(n));
                        rest = i + 3;
                    } else if (1..self.len()).contains(&one) {
                        out.push_str(&group(one));
                    } else {
                        out.push('$');
                        rest = i + 1;
                    }
                }
                _ => {
                    out.push('$');
                    rest = i + 1;
                }
            }
        }
        out.push_str(&template[rest..]);
    }
}
