//! V8's `RegExpParser` as a checker: whether a pattern is valid, V8's words for what is wrong with it, and what
//! the matcher needs to know about it.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::ops::Range;
use std::sync::LazyLock;

pub struct Info {
    /// Capture groups, `m[0]` not counted.
    pub groups: usize,
    pub names: Vec<(String, usize)>,
    /// Without `u`, may match one half of a surrogate pair (or an empty text between the halves).
    pub halves: bool,
    /// The pattern as the engine is given it: groups unnamed (it refuses a name in two alternatives), and without
    /// `u` each escape and surrogate half spelled `\uXXXX`, with no two halves side by side for it to join, and
    /// all cases of a letter spelled out for `i` (its idea of which letters are equal is not V8's).
    pub source: String,
    /// The pattern for `regex-automata`, a DFA engine many times faster than the backtracking one at saying where a
    /// match may begin. It accepts at least what the pattern does; `exact` when it accepts nothing more.
    pub finder: String,
    pub exact: bool,
}
type R<T> = Result<T, &'static str>;

/// Letters that are one to `i`. Without `u` by `Canonicalize`, the same one-unit upper case, ASCII kept apart; with
/// it by simple case folding.
fn cases(unicode: bool) -> &'static [Vec<u32>] {
    static UPPER: LazyLock<Vec<Vec<u32>>> = LazyLock::new(|| {
        let one = |c: char| single(c.to_uppercase()).filter(|up| (*up as u32) < 0x10000 && (c.is_ascii() || !up.is_ascii()));
        group(0x10000, |c| one(c).unwrap_or(c))
    });
    static FOLDED: LazyLock<Vec<Vec<u32>>> = LazyLock::new(|| {
        group(0x20000, |c| {
            match c {
                // The dotless i folds to itself, and these three to letters they share no single upper case with.
                '\u{131}' => return c,
                '\u{1FD3}' => return '\u{390}',
                '\u{1FE3}' => return '\u{3B0}',
                '\u{FB05}' => return '\u{FB06}',
                _ => {}
            }
            let up = single(c.to_uppercase()).unwrap_or(c);
            single(up.to_lowercase()).unwrap_or(up)
        })
    });
    if unicode { &FOLDED } else { &UPPER }
}
fn single(mut chars: impl Iterator<Item = char>) -> Option<char> {
    let first = chars.next();
    if chars.next().is_none() { first } else { None }
}
fn group(end: u32, key: impl Fn(char) -> char) -> Vec<Vec<u32>> {
    let mut groups: BTreeMap<char, Vec<u32>> = BTreeMap::new();
    for c in (0..end).filter_map(char::from_u32) {
        let key = key(c);
        if key != c {
            groups.entry(key).or_insert_with(|| vec![key as u32]).push(c as u32);
        }
    }
    groups.into_values().collect()
}
/// Calls `add` with the letters outside `from..=to` that `i` makes equal to one inside.
fn other_cases(from: u32, to: u32, unicode: bool, mut add: impl FnMut(u32)) {
    if to < 0x80 && !unicode {
        for c in from..=to {
            let other = c ^ 0x20;
            if (c as u8).is_ascii_alphabetic() && !(from..=to).contains(&other) {
                add(other);
            }
        }
        return;
    }
    for group in cases(unicode).iter().filter(|g| g.iter().any(|c| (from..=to).contains(c))) {
        group.iter().filter(|c| !(from..=to).contains(c)).for_each(|c| add(*c));
    }
}
/// A character as the engine reads it anywhere.
fn spell(out: &mut String, c: u32) {
    let _ = if c > 0xFFFF { write!(out, "\\u{{{c:x}}}") } else { write!(out, "\\u{c:04x}") };
}
const LINE_ENDS: &str = r"\n\r\u2028\u2029";
/// Classes in `regex-automata`'s syntax: nothing, anything, `\s`.
const NEVER: &str = "[a&&b]";
const ANY: &str = "(?s:.)";
const SPACE: &str = r"\t-\r \u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000\ufeff";
/// The insides of a `regex-automata` class for `from..=to`: halves stand for nothing in text without astral characters.
fn find_range(out: &mut String, from: u32, to: u32) {
    for (a, b) in [(from, to.min(0xD7FF)), (from.max(0xE000), to)] {
        if a <= b {
            spell(out, a);
            out.push('-');
            spell(out, b);
        }
    }
}
/// `\w` and `\W` with `iu`, the insides of a class: the long s and the Kelvin sign are word characters.
const WORD: &str = r"\w\u017f\u212a";
const NOT_WORD: &str = r"\u0000-\u002f\u003a-\u0040\u005b-\u005e\u0060\u007b-\u017e\u0180-\u2129\u212b-\u{10ffff}";

/// Checks `pattern`; the error is V8's reason, the part after `Invalid regular expression: /…/: `.
pub fn check(pattern: &str, flags: &str) -> R<Info> {
    let (sets, ignore_case) = (flags.contains('v'), flags.contains('i'));
    let unicode = sets || flags.contains('u');
    let c: Vec<u32> = if unicode { pattern.chars().map(|c| c as u32).collect() } else { pattern.encode_utf16().map(u32::from).collect() };
    let mut p = Checker { c, at: 0, unicode, sets, total: 0, named: false, started: 0, names: Vec::new(), refs: Vec::new(), odd: false, path: vec![0], branches: 0, edits: Vec::new(), ignore_case, multiline: flags.contains('m'), dot_all: flags.contains('s'), finder: String::new(), exact: true };
    p.count_captures();
    let nullable = p.disjunction(false)?;
    if p.refs.iter().any(|r| !p.names.iter().any(|(n, ..)| n == r)) {
        return Err("Invalid named capture referenced");
    }
    p.names.sort_by_key(|(_, index, _)| *index);
    let source = p.rewritten();
    Ok(Info { groups: p.started, names: p.names.into_iter().map(|(n, i, _)| (n, i)).collect(), halves: p.odd || nullable, source, finder: p.finder, exact: p.exact })
}

struct Checker {
    c: Vec<u32>,
    at: usize,
    unicode: bool,
    sets: bool,
    total: usize,
    named: bool,
    started: usize,
    /// Name, group number, and the alternatives it stands in.
    names: Vec<(String, usize, Vec<u32>)>,
    refs: Vec<String>,
    odd: bool,
    path: Vec<u32>,
    branches: u32,
    /// `i` holds here.
    ignore_case: bool,
    multiline: bool,
    dot_all: bool,
    finder: String,
    exact: bool,
    /// What stands in the engine's pattern for a range of this one, in order.
    edits: Vec<(Range<usize>, Edit)>,
}
enum Edit {
    Text(String),
    /// `\k<name>`: every group of that name, of which at most one took part.
    Reference(String, bool),
}
const fn ch(c: char) -> u32 {
    c as u32
}
fn is(c: Option<u32>, set: &str) -> bool {
    c.and_then(char::from_u32).is_some_and(|c| set.contains(c))
}

#[derive(Clone, Copy)]
enum Atom {
    Unit(u32),
    /// `\d` and its like, or a property: the letter, and where it stands.
    Set(char, usize, usize),
}

impl Checker {
    fn cur(&self) -> Option<u32> {
        self.c.get(self.at).copied()
    }
    fn ahead(&self, n: usize) -> Option<u32> {
        self.c.get(self.at + n).copied()
    }
    fn eat(&mut self, c: char) -> bool {
        let hit = self.cur() == Some(ch(c));
        self.at += hit as usize;
        hit
    }
    fn edit(&mut self, start: usize, text: String) {
        self.edits.push((start..self.at, Edit::Text(text)));
    }
    /// The unit at `start..self.at` as an atom of its own.
    fn edit_unit(&mut self, start: usize, unit: u32) {
        let apart = if (0xDC00..0xE000).contains(&unit) { "(?:)" } else { "" };
        let mut others = String::new();
        if self.ignore_case {
            other_cases(unit, unit, self.unicode, |c| spell(&mut others, c));
        }
        let mut text = String::from(if others.is_empty() { apart } else { "[" });
        spell(&mut text, unit);
        if !others.is_empty() {
            text = text + &others + "]";
        }
        self.edit(start, text);
    }
    /// A unit in the finder's pattern.
    fn find_unit(&mut self, unit: u32) {
        let mut class = String::new();
        find_range(&mut class, unit, unit);
        if self.ignore_case {
            other_cases(unit, unit, self.unicode, |c| spell(&mut class, c));
        }
        self.find_class(&class, false);
    }
    fn find_class(&mut self, members: &str, negated: bool) {
        match (members.is_empty(), negated) {
            (true, true) => self.finder.push_str(ANY),
            (true, false) => self.finder.push_str(NEVER),
            (false, _) => {
                self.finder.push_str(if negated { "[^" } else { "[" });
                self.finder.push_str(members);
                self.finder.push(']');
            }
        }
    }
    /// Something the finder cannot say: `wider` accepts all it does, and more.
    fn find_wider(&mut self, wider: &str) {
        self.exact = false;
        self.finder.push_str(wider);
    }
    /// A lookaround, whose pattern the finder leaves out.
    fn look_around(&mut self) -> R<()> {
        let start = self.finder.len();
        self.disjunction(true)?;
        self.finder.truncate(start);
        self.find_wider("(?:)");
        Ok(())
    }
    fn rewritten(&self) -> String {
        let mut out = String::with_capacity(self.c.len() + 16);
        let mut at = 0;
        let copy = |out: &mut String, r: Range<usize>| out.extend(self.c[r].iter().map(|c| char::from_u32(*c).unwrap_or('\u{FFFD}')));
        for (range, edit) in &self.edits {
            copy(&mut out, at..range.start);
            match edit {
                Edit::Text(t) => out.push_str(t),
                Edit::Reference(name, ignore_case) => {
                    out.push_str(if *ignore_case { "(?i:" } else { "(?:" });
                    for (_, i, _) in self.names.iter().filter(|(n, ..)| n == name) {
                        let _ = write!(out, "\\{i}");
                    }
                    out.push(')');
                }
            }
            at = range.end;
        }
        copy(&mut out, at..self.c.len());
        out
    }
    /// V8's `ScanForCaptures`: how many groups the whole pattern opens, and whether any is named.
    fn count_captures(&mut self) {
        let mut i = 0;
        let mut in_class = false;
        while let Some(&c) = self.c.get(i) {
            match char::from_u32(c) {
                Some('\\') => i += 1,
                Some('[') => in_class = true,
                Some(']') => in_class = false,
                Some('(') if !in_class => {
                    let next = |n: usize| self.c.get(i + n).copied();
                    if next(1) != Some(ch('?')) {
                        self.total += 1;
                    } else if next(2) == Some(ch('<')) && next(3) != Some(ch('=')) && next(3) != Some(ch('!')) {
                        self.total += 1;
                        self.named = true;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    /// Up to the closing parenthesis (consumed) or the end; whether it can match the empty string.
    fn disjunction(&mut self, inside: bool) -> R<bool> {
        self.branches += 1;
        self.path.push(self.branches);
        let mut any_nullable = false;
        let mut nullable = true;
        loop {
            // Whether the atom just read can be empty.
            let atom;
            match self.cur().map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
                None if inside => return Err("Unterminated group"),
                None => break,
                Some(')') if !inside => return Err("Unmatched ')'"),
                Some(')') => {
                    self.at += 1;
                    break;
                }
                Some('|') => {
                    self.at += 1;
                    self.finder.push('|');
                    any_nullable |= nullable;
                    nullable = true;
                    self.branches += 1;
                    if let Some(last) = self.path.last_mut() {
                        *last = self.branches;
                    }
                    continue;
                }
                Some('*' | '+' | '?') => return Err("Nothing to repeat"),
                Some(c @ ('^' | '$')) => {
                    self.at += 1;
                    if self.multiline {
                        self.find_wider("(?:)");
                    } else {
                        self.finder.push_str(if c == '^' { r"\A" } else { r"\z" });
                    }
                    continue;
                }
                Some('(') => match self.group()? {
                    Some(n) => atom = n,
                    None => continue,
                },
                Some('[') => {
                    self.class()?;
                    atom = false;
                }
                Some('\\') => match self.escape()? {
                    Some(n) => atom = n,
                    None => continue,
                },
                Some(c) => {
                    if c == '{' && self.interval().is_some() {
                        return Err("Nothing to repeat");
                    }
                    if matches!(c, '{' | '}' | ']') && self.unicode {
                        return Err("Lone quantifier brackets");
                    }
                    let half = self.cur().filter(|c| (0xD800..0xE000).contains(c));
                    self.odd |= c == '.' || half.is_some();
                    self.at += 1;
                    match c {
                        '.' if self.dot_all => self.finder.push_str(ANY),
                        '.' => self.find_class(LINE_ENDS, true),
                        _ => self.find_unit(self.c[self.at - 1]),
                    }
                    if half.is_some() || (self.ignore_case && (c.is_ascii_alphabetic() || !c.is_ascii())) {
                        self.edit_unit(self.at - 1, self.c[self.at - 1]);
                    }
                    atom = false;
                }
            }
            let start = self.at;
            let min = match self.cur().and_then(char::from_u32) {
                Some('*' | '?') => {
                    self.at += 1;
                    0.0
                }
                Some('+') => {
                    self.at += 1;
                    1.0
                }
                Some('{') => match self.interval() {
                    Some((min, max)) if max < min => return Err("numbers out of order in {} quantifier"),
                    Some((min, _)) => min,
                    None if self.unicode => return Err("Incomplete quantifier"),
                    None => {
                        nullable &= atom;
                        continue;
                    }
                },
                _ => {
                    nullable &= atom;
                    continue;
                }
            };
            self.eat('?');
            self.finder.extend(self.c[start..self.at].iter().filter_map(|c| char::from_u32(*c)));
            nullable &= atom || min == 0.0;
        }
        self.path.pop();
        if inside {
            self.finder.push(')');
        }
        Ok(any_nullable | nullable)
    }

    /// `{n}`, `{n,}` or `{n,m}` at the cursor, consumed; anything else is left alone.
    fn interval(&mut self) -> Option<(f64, f64)> {
        let start = self.at;
        let number = |p: &mut Self| {
            let mut n = None;
            while let Some(d) = p.cur().and_then(char::from_u32).and_then(|c| c.to_digit(10)) {
                n = Some((n.unwrap_or(0.0) * 10.0 + d as f64).min(i32::MAX as f64));
                p.at += 1;
            }
            n
        };
        let parsed = (|| {
            self.at += 1;
            let min = number(self)?;
            if self.eat('}') {
                return Some((min, min));
            }
            if !self.eat(',') {
                return None;
            }
            if self.eat('}') {
                return Some((min, f64::INFINITY));
            }
            let max = number(self)?;
            self.eat('}').then_some((min, max))
        })();
        if parsed.is_none() {
            self.at = start;
        }
        parsed
    }

    /// A group from its `(`. `None`: a lookbehind (or a lookahead with `u`), which takes no quantifier.
    fn group(&mut self) -> R<Option<bool>> {
        self.at += 1;
        if self.cur() != Some(ch('?')) {
            self.started += 1;
            self.finder.push_str("(?:");
            return self.disjunction(true).map(Some);
        }
        match self.ahead(1).and_then(char::from_u32) {
            Some(':') => {
                self.at += 2;
                self.finder.push_str("(?:");
                self.disjunction(true).map(Some)
            }
            Some(c @ ('=' | '!')) => {
                self.at += 2;
                self.odd |= c == '!';
                self.look_around()?;
                Ok((!self.unicode).then_some(true))
            }
            Some('i' | 's' | 'm' | '-') => {
                let start = self.at - 1;
                let outside = (self.ignore_case, self.multiline, self.dot_all);
                self.at += 1;
                let (mut seen, mut kept) = (String::new(), String::new());
                let mut dash = false;
                loop {
                    match self.cur().and_then(char::from_u32) {
                        Some('-') if dash => return Err("Multiple dashes in flag group"),
                        Some('-') => {
                            dash = true;
                            kept.push('-');
                        }
                        Some(c @ ('i' | 's' | 'm')) => {
                            if seen.contains(c) {
                                return Err("Repeated flag in flag group");
                            }
                            seen.push(c);
                            *match c {
                                'i' => &mut self.ignore_case,
                                'm' => &mut self.multiline,
                                _ => &mut self.dot_all,
                            } = !dash;
                            if c != 'i' || self.unicode {
                                kept.push(c);
                            }
                        }
                        Some(':') if !seen.is_empty() => break,
                        Some(':') => return Err("Invalid flag group"),
                        _ => return Err("Invalid group"),
                    }
                    self.at += 1;
                }
                self.at += 1;
                self.edit(start, format!("(?{}:", if kept == "-" { "" } else { &kept }));
                self.finder.push_str("(?:");
                let nullable = self.disjunction(true)?;
                (self.ignore_case, self.multiline, self.dot_all) = outside;
                Ok(Some(nullable))
            }
            Some('<') => {
                self.at += 2;
                if is(self.cur(), "=!") {
                    self.odd |= self.cur() == Some(ch('!'));
                    self.at += 1;
                    self.look_around()?;
                    return Ok(None);
                }
                self.started += 1;
                let index = self.started;
                let start = self.at - 2;
                let name = self.name()?;
                self.edit(start, String::new());
                self.finder.push_str("(?:");
                let nullable = self.disjunction(true)?;
                // The same name may be reused only in another alternative of a common disjunction.
                let clash = |other: &[u32]| other.iter().zip(&self.path).all(|(a, b)| a == b);
                if self.names.iter().any(|(n, _, at)| *n == name && clash(at)) {
                    return Err("Duplicate capture group name");
                }
                self.names.push((name, index, self.path.clone()));
                Ok(Some(nullable))
            }
            _ => Err("Invalid group"),
        }
    }
    /// `name>`, consumed.
    fn name(&mut self) -> R<String> {
        const WRONG: &str = "Invalid capture group name";
        let mut out = String::new();
        loop {
            let mut c = self.cur().ok_or(WRONG)?;
            self.at += 1;
            if c == ch('>') {
                return if out.is_empty() { Err(WRONG) } else { Ok(out) };
            }
            if c == ch('\\') {
                if !self.eat('u') {
                    return Err(WRONG);
                }
                c = self.unicode_escape(true).ok_or("Invalid Unicode escape")?;
            } else if (0xD800..0xDC00).contains(&c) {
                let low = self.cur().filter(|l| (0xDC00..0xE000).contains(l)).ok_or(WRONG)?;
                self.at += 1;
                c = 0x10000 + ((c - 0xD800) << 10) + (low - 0xDC00);
            }
            let c = char::from_u32(c).ok_or(WRONG)?;
            if !(c == '$' || c == '_' || c.is_alphabetic() || (!out.is_empty() && (c.is_alphanumeric() || matches!(c, '\u{200C}' | '\u{200D}')))) {
                return Err(WRONG);
            }
            out.push(c);
        }
    }

    /// An escape outside a class. `None`: an assertion, which takes no quantifier.
    fn escape(&mut self) -> R<Option<bool>> {
        let Some(next) = self.ahead(1) else { return Err("\\ at end of pattern") };
        let start = self.at;
        match char::from_u32(next).unwrap_or('\u{FFFD}') {
            '1'..='9' => {
                if self.back_reference() {
                    self.find_wider("(?s:.*)");
                    if self.ignore_case && !self.unicode {
                        let number: String = self.c[start..self.at].iter().filter_map(|c| char::from_u32(*c)).collect();
                        self.edit(start, format!("(?i:{number})"));
                    }
                    return Ok(Some(true));
                }
                if self.unicode {
                    return Err("Invalid escape");
                }
                self.at += 1;
                let unit = if is(self.cur(), "89") {
                    self.at += 1;
                    next
                } else {
                    self.octal()
                };
                self.find_unit(unit);
                self.edit_unit(start, unit);
            }
            '0' => {
                self.at += 1;
                if self.unicode && is(self.ahead(1), "0123456789") {
                    return Err("Invalid decimal escape");
                }
                let unit = self.octal();
                self.find_unit(unit);
                self.edit_unit(start, unit);
            }
            c @ ('b' | 'B') => {
                self.odd |= c == 'B';
                self.at += 2;
                if c == 'b' && !(self.ignore_case && self.unicode) {
                    self.finder.push_str(r"(?-u:\b)");
                } else {
                    self.find_wider("(?:)");
                }
                if self.ignore_case && self.unicode {
                    let (ahead, not) = if c == 'b' { ("!", "=") } else { ("=", "!") };
                    self.edit(start, format!("(?:(?<=[{WORD}])(?{ahead}[{WORD}])|(?<![{WORD}])(?{not}[{WORD}]))"));
                }
                return Ok(None);
            }
            c @ ('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                self.odd |= c.is_ascii_uppercase();
                self.at += 2;
                let members = self.find_set(c);
                self.find_class(&members, false);
                if let (true, 'w' | 'W') = (self.ignore_case && self.unicode, c) {
                    self.edit(start, format!("[{}{WORD}]", if c == 'W' { "^" } else { "" }));
                }
            }
            'p' | 'P' if self.unicode => {
                self.property("Invalid property name")?;
                self.find_wider(ANY);
            }
            'k' if self.unicode || self.named => {
                self.at += 2;
                if !self.eat('<') {
                    return Err("Invalid named reference");
                }
                let name = self.name()?;
                self.edits.push((start..self.at, Edit::Reference(name.clone(), self.ignore_case && !self.unicode)));
                self.refs.push(name);
                self.find_wider("(?s:.*)");
                return Ok(Some(true));
            }
            _ => {
                let unit = self.character(false)?;
                self.find_unit(unit);
                if !self.unicode || self.ignore_case {
                    self.edit_unit(start, unit);
                }
            }
        }
        Ok(Some(false))
    }
    /// The members of `\d` and its like in the finder's class syntax.
    fn find_set(&self, c: char) -> String {
        let word = if self.ignore_case && self.unicode { r"0-9A-Za-z_\u017f\u212a" } else { "0-9A-Za-z_" };
        let members = match c {
            'd' | 'D' => "0-9",
            's' | 'S' => SPACE,
            _ => word,
        };
        if c.is_ascii_uppercase() { format!("[^{members}]") } else { members.into() }
    }
    /// `\12` when the pattern has that many groups.
    fn back_reference(&mut self) -> bool {
        let start = self.at;
        self.at += 1;
        let mut n = 0;
        while let Some(d) = self.cur().and_then(char::from_u32).and_then(|c| c.to_digit(10)) {
            n = n * 10 + d as usize;
            if n > 1 << 16 {
                break;
            }
            self.at += 1;
        }
        let known = n <= self.total;
        if !known {
            self.at = start;
        }
        known
    }
    /// One to three octal digits, at most 0o377.
    fn octal(&mut self) -> u32 {
        let mut n = 0;
        for _ in 0..3 {
            match self.cur().and_then(char::from_u32).and_then(|c| c.to_digit(8)) {
                Some(d) if n < 32 => n = n * 8 + d,
                _ => break,
            }
            self.at += 1;
        }
        n
    }
    fn property(&mut self, wrong: &'static str) -> R<()> {
        let end = self.c[self.at..].iter().position(|c| *c == ch('}')).ok_or(wrong)?;
        let text: String = self.c[self.at..=self.at + end].iter().filter_map(|c| char::from_u32(*c)).collect();
        if self.ahead(2) != Some(ch('{')) || regress::Regex::with_flags(&text, if self.sets { "v" } else { "u" }).is_err() {
            return Err(wrong);
        }
        self.at += end + 1;
        Ok(())
    }
    fn hex(&mut self, digits: usize) -> Option<u32> {
        let mut n = 0;
        for i in 0..digits {
            n = n * 16 + self.ahead(i).and_then(char::from_u32).and_then(|c| c.to_digit(16))?;
        }
        self.at += digits;
        Some(n)
    }
    /// What follows `\u`; `unicode` reads `{…}` and surrogate pairs too.
    fn unicode_escape(&mut self, unicode: bool) -> Option<u32> {
        let start = self.at;
        if unicode && self.eat('{') {
            let mut n = None;
            while let Some(d) = self.cur().and_then(char::from_u32).and_then(|c| c.to_digit(16)) {
                n = Some(n.unwrap_or(0) * 16 + d);
                if n > Some(0x10FFFF) {
                    break;
                }
                self.at += 1;
            }
            if n.is_some() && self.eat('}') {
                return n;
            }
            self.at = start;
            return None;
        }
        let high = self.hex(4)?;
        if unicode && (0xD800..0xDC00).contains(&high) && self.cur() == Some(ch('\\')) && self.ahead(1) == Some(ch('u')) {
            let back = self.at;
            self.at += 2;
            match self.hex(4) {
                Some(low) if (0xDC00..0xE000).contains(&low) => return Some(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00)),
                _ => self.at = back,
            }
        }
        Some(high)
    }
    /// V8's `ParseCharacterEscape`, the cursor on the backslash.
    fn character(&mut self, in_class: bool) -> R<u32> {
        let Some(c) = self.ahead(1) else { return Err("\\ at end of pattern") };
        self.at += 2;
        match char::from_u32(c).unwrap_or('\u{FFFD}') {
            'f' => Ok(12),
            'n' => Ok(10),
            'r' => Ok(13),
            't' => Ok(9),
            'v' => Ok(11),
            'c' => {
                let letter = self.cur().and_then(char::from_u32).filter(|l| l.is_ascii_alphabetic() || (in_class && !self.unicode && (l.is_ascii_digit() || *l == '_')));
                match letter {
                    Some(l) => {
                        self.at += 1;
                        Ok(l as u32 & 31)
                    }
                    None if self.unicode => Err("Invalid Unicode escape"),
                    None => {
                        self.at -= 1;
                        Ok(ch('\\'))
                    }
                }
            }
            '0' if !is(self.cur(), "0123456789") => Ok(0),
            '0'..='7' if !self.unicode => {
                self.at -= 1;
                Ok(self.octal())
            }
            '0'..='7' => Err("Invalid decimal escape"),
            'x' => match self.hex(2) {
                Some(n) => Ok(n),
                None if self.unicode => Err("Invalid escape"),
                None => Ok(c),
            },
            'u' => match self.unicode_escape(self.unicode) {
                Some(n) => {
                    self.odd |= (0xD800..0xE000).contains(&n);
                    Ok(n)
                }
                None if self.unicode => Err("Invalid Unicode escape"),
                None => Ok(c),
            },
            other => {
                let syntax = "^$\\.*+?()[]{}|/".contains(other) || (in_class && other == '-');
                if (self.unicode && !syntax) || (other == 'k' && self.named) { Err("Invalid escape") } else { Ok(c) }
            }
        }
    }

    fn class(&mut self) -> R<()> {
        self.at += 1;
        let negated = self.eat('^');
        self.odd |= negated;
        if self.sets {
            self.find_wider(ANY);
            return self.class_sets();
        }
        // The members as the engine gets them, those that start with a low half first.
        let start = self.at;
        let (mut lows, mut rest) = (String::new(), String::new());
        // The same for the finder, and whether it lacks one.
        let (mut found, mut lacking) = (String::new(), false);
        let find_sets = ['d', 'D', 's', 'S', 'w', 'W'].map(|c| (c, self.find_set(c)));
        let (ignore_case, unicode, pattern) = (self.ignore_case, self.unicode, self.c.clone());
        let mut add = |from: Atom, to: Option<u32>| {
            let out = if matches!(from, Atom::Unit(0xDC00..0xE000)) { &mut lows } else { &mut rest };
            match from {
                Atom::Set('w', ..) if ignore_case && unicode => out.push_str(WORD),
                Atom::Set('W', ..) if ignore_case && unicode => out.push_str(NOT_WORD),
                Atom::Set(_, start, end) => out.extend(pattern[start..end].iter().filter_map(|c| char::from_u32(*c))),
                Atom::Unit(a) => {
                    spell(out, a);
                    if let Some(b) = to {
                        out.push('-');
                        spell(out, b);
                    }
                    find_range(&mut found, a, to.unwrap_or(a));
                    if ignore_case {
                        other_cases(a, to.unwrap_or(a), unicode, |c| {
                            spell(&mut rest, c);
                            spell(&mut found, c);
                        });
                    }
                }
            }
            if let Atom::Set(c, ..) = from {
                match find_sets.iter().find(|(name, _)| *name == c) {
                    Some((_, members)) => found.push_str(members),
                    None => lacking = true,
                }
            }
        };
        while let Some(c) = self.cur() {
            if c == ch(']') {
                if !self.unicode || self.ignore_case {
                    self.edits.push((start..self.at, Edit::Text(lows + &rest)));
                }
                self.at += 1;
                if lacking {
                    self.find_wider(ANY);
                } else {
                    self.find_class(&found, negated);
                }
                return Ok(());
            }
            let from = self.class_atom()?;
            if self.cur() != Some(ch('-')) {
                add(from, None);
                continue;
            }
            self.at += 1;
            if self.cur().is_none() || self.cur() == Some(ch(']')) {
                add(from, None);
                add(Atom::Unit(ch('-')), None);
                continue;
            }
            match (from, self.class_atom()?) {
                (Atom::Unit(a), Atom::Unit(b)) if a > b => return Err("Range out of order in character class"),
                (Atom::Unit(_), Atom::Unit(b)) => {
                    // A range from BMP letters up over the surrogates.
                    self.odd |= b >= 0xD800;
                    add(from, Some(b));
                }
                _ if self.unicode => return Err("Invalid character class"),
                (_, to) => {
                    add(from, None);
                    add(Atom::Unit(ch('-')), None);
                    add(to, None);
                }
            }
        }
        Err("Unterminated character class")
    }
    /// One class member.
    fn class_atom(&mut self) -> R<Atom> {
        let Some(c) = self.cur() else { return Err("Unterminated character class") };
        let start = self.at;
        if c != ch('\\') {
            self.odd |= (0xD800..0xE000).contains(&c);
            self.at += 1;
            return Ok(Atom::Unit(c));
        }
        match self.ahead(1).map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
            Some('b') => {
                self.at += 2;
                Ok(Atom::Unit(8))
            }
            Some(c @ ('d' | 'D' | 's' | 'S' | 'w' | 'W')) => {
                self.odd |= c.is_ascii_uppercase();
                self.at += 2;
                Ok(Atom::Set(c, start, self.at))
            }
            Some('p' | 'P') if self.unicode => self.property("Invalid property name in character class").map(|_| Atom::Set('p', start, self.at)),
            _ => self.character(true).map(Atom::Unit),
        }
    }
    /// A `v` class: only its extent is checked here, the engine checks its operators.
    fn class_sets(&mut self) -> R<()> {
        let mut depth = 1;
        while let Some(c) = self.cur() {
            self.at += 1;
            match char::from_u32(c) {
                Some('\\') => self.at += 1,
                Some('[') => depth += 1,
                Some(']') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        Err("Unterminated character class")
    }
}
