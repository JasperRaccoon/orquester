//! V8's `RegExpParser` as a checker: whether a pattern is valid, V8's words for what is wrong with it, and what
//! the matcher needs to know about it.

pub struct Info {
    /// Capture groups, `m[0]` not counted.
    pub groups: usize,
    pub names: Vec<(String, usize)>,
    /// Without `u`, may match one half of a surrogate pair (or an empty text between the halves).
    pub halves: bool,
}
type R<T> = Result<T, &'static str>;

/// Checks `pattern`; the error is V8's reason, the part after `Invalid regular expression: /…/: `.
pub fn check(pattern: &str, unicode: bool, sets: bool) -> R<Info> {
    let c: Vec<u32> = if unicode { pattern.chars().map(|c| c as u32).collect() } else { pattern.encode_utf16().map(u32::from).collect() };
    let mut p = Checker { c, at: 0, unicode, sets, total: 0, named: false, started: 0, names: Vec::new(), refs: Vec::new(), odd: false, path: vec![0], branches: 0 };
    p.count_captures();
    let nullable = p.disjunction(false)?;
    if p.refs.iter().any(|r| !p.names.iter().any(|(n, ..)| n == r)) {
        return Err("Invalid named capture referenced");
    }
    Ok(Info { groups: p.started, names: p.names.into_iter().map(|(n, i, _)| (n, i)).collect(), halves: p.odd || nullable })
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
}
const fn ch(c: char) -> u32 {
    c as u32
}
fn is(c: Option<u32>, set: &str) -> bool {
    c.and_then(char::from_u32).is_some_and(|c| set.contains(c))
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
                    any_nullable |= nullable;
                    nullable = true;
                    self.branches += 1;
                    if let Some(last) = self.path.last_mut() {
                        *last = self.branches;
                    }
                    continue;
                }
                Some('*' | '+' | '?') => return Err("Nothing to repeat"),
                Some('^' | '$') => {
                    self.at += 1;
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
                    self.odd |= c == '.' || self.cur().is_some_and(|c| (0xD800..0xE000).contains(&c));
                    self.at += 1;
                    atom = false;
                }
            }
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
            nullable &= atom || min == 0.0;
        }
        self.path.pop();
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
            return self.disjunction(true).map(Some);
        }
        match self.ahead(1).and_then(char::from_u32) {
            Some(':') => {
                self.at += 2;
                self.disjunction(true).map(Some)
            }
            Some(c @ ('=' | '!')) => {
                self.at += 2;
                self.odd |= c == '!';
                self.disjunction(true)?;
                Ok((!self.unicode).then_some(true))
            }
            Some('i' | 's' | 'm' | '-') => {
                self.at += 1;
                let mut seen = String::new();
                let mut dash = false;
                loop {
                    match self.cur().and_then(char::from_u32) {
                        Some('-') if dash => return Err("Multiple dashes in flag group"),
                        Some('-') => dash = true,
                        Some(c @ ('i' | 's' | 'm')) => {
                            if seen.contains(c) {
                                return Err("Repeated flag in flag group");
                            }
                            seen.push(c);
                        }
                        Some(':') if !seen.is_empty() => break,
                        _ => return Err("Invalid flag group"),
                    }
                    self.at += 1;
                }
                self.at += 1;
                self.disjunction(true).map(Some)
            }
            Some('<') => {
                self.at += 2;
                if is(self.cur(), "=!") {
                    self.odd |= self.cur() == Some(ch('!'));
                    self.at += 1;
                    self.disjunction(true)?;
                    return Ok(None);
                }
                self.started += 1;
                let index = self.started;
                let name = self.name().ok_or("Invalid capture group name")?;
                // The same name may be reused only in another alternative of a common disjunction.
                let clash = |other: &[u32]| other.iter().zip(&self.path).all(|(a, b)| a == b);
                if self.names.iter().any(|(n, _, at)| *n == name && clash(at)) {
                    return Err("Duplicate capture group name");
                }
                self.names.push((name, index, self.path.clone()));
                self.disjunction(true).map(Some)
            }
            _ => Err("Invalid group"),
        }
    }
    /// `name>`, consumed.
    fn name(&mut self) -> Option<String> {
        let mut out = String::new();
        loop {
            let mut c = self.cur()?;
            self.at += 1;
            if c == ch('>') {
                return (!out.is_empty()).then_some(out);
            }
            if c == ch('\\') {
                if !self.eat('u') {
                    return None;
                }
                c = self.unicode_escape(true)?;
            } else if (0xD800..0xDC00).contains(&c) {
                let low = self.cur().filter(|l| (0xDC00..0xE000).contains(l))?;
                self.at += 1;
                c = 0x10000 + ((c - 0xD800) << 10) + (low - 0xDC00);
            }
            let c = char::from_u32(c)?;
            if !(c == '$' || c == '_' || c.is_alphabetic() || (!out.is_empty() && (c.is_alphanumeric() || matches!(c, '\u{200C}' | '\u{200D}')))) {
                return None;
            }
            out.push(c);
        }
    }

    /// An escape outside a class. `None`: an assertion, which takes no quantifier.
    fn escape(&mut self) -> R<Option<bool>> {
        let Some(next) = self.ahead(1) else { return Err("\\ at end of pattern") };
        match char::from_u32(next).unwrap_or('\u{FFFD}') {
            '1'..='9' => {
                if self.back_reference() {
                    return Ok(Some(true));
                }
                if self.unicode {
                    return Err("Invalid escape");
                }
                self.at += 1;
                if is(self.cur(), "89") {
                    self.at += 1;
                } else {
                    self.octal();
                }
            }
            '0' => {
                self.at += 1;
                if self.unicode && is(self.ahead(1), "0123456789") {
                    return Err("Invalid decimal escape");
                }
                self.octal();
            }
            c @ ('b' | 'B') => {
                self.odd |= c == 'B';
                self.at += 2;
                return Ok(None);
            }
            c @ ('d' | 'D' | 's' | 'S' | 'w' | 'W') => {
                self.odd |= c.is_ascii_uppercase();
                self.at += 2;
            }
            'p' | 'P' if self.unicode => self.property("Invalid property name")?,
            'k' if self.unicode || self.named => {
                self.at += 2;
                let name = if self.eat('<') { self.name() } else { None };
                self.refs.push(name.ok_or("Invalid named reference")?);
                return Ok(Some(true));
            }
            _ => {
                self.character(false)?;
            }
        }
        Ok(Some(false))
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
                    None if self.unicode => Err("Invalid unicode escape"),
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
            '0'..='7' => Err(if in_class { "Invalid class escape" } else { "Invalid decimal escape" }),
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
        if self.eat('^') {
            self.odd = true;
        }
        if self.sets {
            return self.class_sets();
        }
        while let Some(c) = self.cur() {
            if c == ch(']') {
                self.at += 1;
                return Ok(());
            }
            let from = self.class_atom()?;
            if self.cur() != Some(ch('-')) {
                continue;
            }
            self.at += 1;
            if self.cur().is_none() || self.cur() == Some(ch(']')) {
                continue;
            }
            match (from, self.class_atom()?) {
                (Some(a), Some(b)) if a > b => return Err("Range out of order in character class"),
                // A range from BMP letters up over the surrogates.
                (Some(_), Some(b)) => self.odd |= b >= 0xD800,
                _ if self.unicode => return Err("Invalid character class"),
                _ => {}
            }
        }
        Err("Unterminated character class")
    }
    /// One class member; `None` for a set such as `\d`.
    fn class_atom(&mut self) -> R<Option<u32>> {
        let Some(c) = self.cur() else { return Err("Unterminated character class") };
        if c != ch('\\') {
            self.odd |= (0xD800..0xE000).contains(&c);
            self.at += 1;
            return Ok(Some(c));
        }
        match self.ahead(1).map(|c| char::from_u32(c).unwrap_or('\u{FFFD}')) {
            Some('b') => {
                self.at += 2;
                Ok(Some(8))
            }
            Some(c @ ('d' | 'D' | 's' | 'S' | 'w' | 'W')) => {
                self.odd |= c.is_ascii_uppercase();
                self.at += 2;
                Ok(None)
            }
            Some('p' | 'P') if self.unicode => self.property("Invalid property name in character class").map(|_| None),
            _ => self.character(true).map(Some),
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
