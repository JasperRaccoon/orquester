//! The package's `create_pattern`: a `tokenizer.json` pattern (Oniguruma syntax) rewritten to a JS
//! regex and run with the `gu` flags.
use super::unicode::{complement, property_ranges};
use rt_core::{Error, Result};
use serde_json::Value;
use std::ops::Range;

const UNICODE_WORD_CHARS_IN_CLASS: &str = r"\p{Alphabetic}\p{M}\p{Nd}\p{Pc}";
const UNICODE_WORD_CHARS: &str = r"\p{Alphabetic}\p{M}\p{Nd}\p{Pc}\u00B2\u00B3\u00B9\u00BC-\u00BE";
const LINE_START_ANCHOR: &str = r"(?:(?<![\s\S])|(?<=\n))";
const LINE_END_ANCHOR: &str = r"(?:(?=\n)|(?![\s\S]))";
const HEX_DIGIT_CHARS: &str = "0-9A-Fa-f";
const JS_SYNTAX_CHARS: &str = r"^$\.*+?()[]{}|/";
const ANY_CODE_POINT: &str = r"[\s\S]";
const MAX_CHARACTER_CLASS_NESTING_DEPTH: usize = 256;

fn syntax_error(message: impl Into<String>) -> Error {
    Error::named("SyntaxError", message)
}

fn escape_rewrite(c: char) -> Option<String> {
    let (word, non_word) = (format!("[{UNICODE_WORD_CHARS}]"), format!("[^{UNICODE_WORD_CHARS}]"));
    Some(match c {
        'A' => r"(?<![\s\S])".into(),
        'z' => r"(?![\s\S])".into(),
        // \Z permits a single optional final \n (not \r\n).
        'Z' => r"(?=\n?(?![\s\S]))".into(),
        'h' => format!("[{HEX_DIGIT_CHARS}]"),
        'H' => format!("[^{HEX_DIGIT_CHARS}]"),
        'w' => word,
        'W' => non_word,
        'd' => r"\p{Nd}".into(),
        'D' => r"\P{Nd}".into(),
        // JS \s wrongly adds U+FEFF and misses \x85.
        's' => r"\p{White_Space}".into(),
        'S' => r"\P{White_Space}".into(),
        'b' => format!("(?:(?<!{word})(?={word})|(?<={word})(?!{word}))"),
        'B' => format!("(?:(?<!{word})(?!{word})|(?<={word})(?={word}))"),
        'a' => r"\x07".into(),
        'e' => r"\x1B".into(),
        _ => return None,
    })
}
fn class_escape_rewrite(c: char) -> Option<&'static str> {
    Some(match c {
        'h' => HEX_DIGIT_CHARS,
        'w' => UNICODE_WORD_CHARS_IN_CLASS,
        'd' => r"\p{Nd}",
        'D' => r"\P{Nd}",
        's' => r"\p{White_Space}",
        'S' => r"\P{White_Space}",
        'a' => r"\x07",
        'e' => r"\x1B",
        _ => return None,
    })
}
fn raw_whitespace_escape(c: char) -> Option<&'static str> {
    Some(match c {
        '\n' => r"\n",
        '\r' => r"\r",
        '\t' => r"\t",
        '\u{c}' => r"\f",
        '\u{b}' => r"\v",
        _ => return None,
    })
}
fn posix_class_fragment(name: &str) -> Option<&'static str> {
    Some(match name {
        "alpha" => r"\p{Alphabetic}",
        "alnum" => r"\p{Alphabetic}\p{Nd}",
        "digit" => r"\p{Nd}",
        "lower" => r"\p{Lowercase}",
        "upper" => r"\p{Uppercase}",
        "space" => r"\p{White_Space}",
        "blank" => r"\t\p{Zs}",
        "punct" => r"\p{P}\p{S}",
        "cntrl" => r"\p{Cc}",
        "word" => UNICODE_WORD_CHARS_IN_CLASS,
        "xdigit" => HEX_DIGIT_CHARS,
        _ => return None,
    })
}

/// The pattern being rewritten.
struct Source(Vec<char>);
impl Source {
    fn at(&self, i: usize) -> Option<char> {
        self.0.get(i).copied()
    }
    fn len(&self) -> usize {
        self.0.len()
    }
    fn starts_with(&self, i: usize, s: &str) -> bool {
        s.chars().enumerate().all(|(k, c)| self.at(i + k) == Some(c))
    }
    fn text(&self, r: Range<usize>) -> String {
        self.0[r].iter().collect()
    }
    /// The UTF-16 index of char `i`, for error texts.
    fn index(&self, i: usize) -> usize {
        self.0[..i].iter().map(|c| c.len_utf16()).sum()
    }
    /// `/^\\([pPxu])\{([^}]*)\}/` at `i`: kind, body, end.
    fn braced_escape(&self, i: usize) -> Option<(char, String, usize)> {
        let kind = self.at(i + 1).filter(|c| matches!(c, 'p' | 'P' | 'x' | 'u'))?;
        if self.at(i + 2) != Some('{') {
            return None;
        }
        let end = (i + 3..self.len()).find(|&k| self.0[k] == '}')?;
        Some((kind, self.text(i + 3..end), end + 1))
    }
    /// `/^(?:\\x[0-9A-Fa-f]{2}|\\u[0-9A-Fa-f]{4}|\\c[A-Za-z])/` at `i`: its end.
    fn fixed_width_escape(&self, i: usize) -> Option<usize> {
        let digits = match self.at(i + 1)? {
            'x' => 2,
            'u' => 4,
            'c' => return self.at(i + 2).filter(char::is_ascii_alphabetic).map(|_| i + 3),
            _ => return None,
        };
        (0..digits).all(|k| self.at(i + 2 + k).is_some_and(|c| c.is_ascii_hexdigit())).then_some(i + 2 + digits)
    }
    /// `/^\{(\d+(?:,\d*)?|,\d+)\}/` at `i`: the body and the end.
    fn quantifier_brace(&self, i: usize) -> Option<(String, usize)> {
        let end = (i + 1..self.len()).find(|&k| self.0[k] == '}')?;
        let body = self.text(i + 1..end);
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        let ok = match body.split_once(',') {
            None => !body.is_empty() && digits(&body),
            Some((a, b)) => digits(a) && digits(b) && !(a.is_empty() && b.is_empty()),
        };
        ok.then_some((body, end + 1))
    }
    /// `/^\(\?(?:<[=!]|<[A-Za-z_][A-Za-z0-9_]*>|[:=!>])/` at `i`, or `(`: its end.
    fn group_prefix(&self, i: usize) -> usize {
        if self.at(i + 1) != Some('?') {
            return i + 1;
        }
        match self.at(i + 2) {
            Some(':' | '=' | '!' | '>') => i + 3,
            Some('<') => match self.at(i + 3) {
                Some('=' | '!') => i + 4,
                Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                    let end = (i + 4..self.len()).find(|&k| !(self.0[k].is_ascii_alphanumeric() || self.0[k] == '_'));
                    end.filter(|&k| self.0[k] == '>').map_or(i + 1, |k| k + 1)
                }
                _ => i + 1,
            },
            _ => i + 1,
        }
    }
    /// `/^\[:(\^?)(\p{Alphabetic}+):\]/u` at `i`: negated, name, end.
    fn posix_bracket(&self, i: usize) -> Option<(bool, String, usize)> {
        if !self.starts_with(i, "[:") {
            return None;
        }
        let negated = self.at(i + 2) == Some('^');
        let start = i + 2 + negated as usize;
        let end = (start..self.len()).find(|&k| self.0[k] == ':')?;
        let name = self.text(start..end);
        let alphabetic = |c: char| c.is_ascii_alphabetic() || (!c.is_ascii() && super::unicode_tables::ALPHABETIC.iter().any(|r| r.0 <= c as u32 && c as u32 <= r.1));
        (!name.is_empty() && name.chars().all(alphabetic) && self.at(end + 1) == Some(']')).then_some((negated, name, end + 2))
    }
    /// `/^\[(?:\.[^\]]*\.\]|=[^\]]*=\])/` at `i`.
    fn unsupported_posix_bracket(&self, i: usize) -> bool {
        let Some(mark) = self.at(i + 1).filter(|c| matches!(c, '.' | '=')) else { return false };
        (i + 2..self.len()).find(|&k| self.0[k] == ']').is_some_and(|k| k > i + 2 && self.0[k - 1] == mark)
    }
}

fn ascii_folded_hex_atom(hex: &str) -> Option<String> {
    if hex.is_empty() || hex.len() > 8 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let letter = char::from_u32(u32::from_str_radix(hex, 16).ok()?).filter(char::is_ascii_alphabetic)?;
    Some(format!("[{}{}]", letter.to_ascii_lowercase(), letter.to_ascii_uppercase()))
}

/// `regex.replace(/\[\^\(\\s\|\[([^\]]+)\]\)\]/g, "[^()|\\s$1]")`: BLOOM's malformed split class.
fn normalize_bloom_split_char_class(regex: &str) -> String {
    const HEAD: &str = r"[^(\s|[";
    let (mut out, mut rest) = (String::new(), regex);
    while let Some(at) = rest.find(HEAD) {
        let body = &rest[at + HEAD.len()..];
        match body.find(']').filter(|&end| end > 0 && body[end..].starts_with("])]")) {
            Some(end) => {
                out.push_str(&rest[..at]);
                out.push_str(&format!(r"[^()|\s{}]", &body[..end]));
                rest = &body[end + 3..];
            }
            None => {
                out.push_str(&rest[..at + 1]);
                rest = &rest[at + 1..];
            }
        }
    }
    out + rest
}

#[derive(Clone, Copy, PartialEq)]
enum Tail {
    None,
    Scalar,
    Range,
    CompleteRange,
    Set,
}
struct Operand {
    fragment: String,
    alternatives: Vec<String>,
    tail: Tail,
    contains_complex_set: bool,
}
impl Operand {
    fn new() -> Self {
        Self { fragment: String::new(), alternatives: Vec::new(), tail: Tail::None, contains_complex_set: false }
    }
    fn add_atom(&mut self, atom: String, index: usize, complex: bool) -> Result<()> {
        if self.tail == Tail::Range {
            return Err(range_error(index));
        }
        self.alternatives.push(atom);
        self.tail = Tail::Set;
        self.contains_complex_set |= complex;
        Ok(())
    }
    fn append(&mut self, fragment: &str, set_valued: bool, index: usize) -> Result<()> {
        if set_valued && self.tail == Tail::Range {
            return Err(range_error(index));
        }
        self.fragment.push_str(fragment);
        if self.tail == Tail::Range {
            self.tail = Tail::CompleteRange;
            return Ok(());
        }
        self.tail = if set_valued { Tail::Set } else { Tail::Scalar };
        self.contains_complex_set |= set_valued;
        Ok(())
    }
    fn compile(&self) -> String {
        let mut pieces = self.alternatives.clone();
        if !self.fragment.is_empty() {
            pieces.insert(0, format!("[{}]", self.fragment));
        }
        character_set_union(&pieces)
    }
}
fn range_error(index: usize) -> Error {
    syntax_error(format!("Unsupported range with a set-valued character-class operand at index {index}"))
}
fn character_set_union(pieces: &[String]) -> String {
    match pieces {
        [one] => one.clone(),
        _ => format!("(?:(?=(?:{})){ANY_CODE_POINT})", pieces.join("|")),
    }
}

fn rewrite_character_class_escape(src: &Source, i: usize, operand: &mut Operand) -> Result<usize> {
    let index = src.index(i);
    if let Some((kind, body, end)) = src.braced_escape(i) {
        if kind == 'P' && body == "Word" {
            operand.add_atom(format!("[^{UNICODE_WORD_CHARS_IN_CLASS}]"), index, true)?;
        } else {
            let replacement = match kind {
                'x' => format!(r"\u{{{body}}}"),
                'p' if body == "Word" => UNICODE_WORD_CHARS_IN_CLASS.into(),
                _ => src.text(i..end),
            };
            operand.append(&replacement, matches!(kind, 'p' | 'P'), index)?;
        }
        return Ok(end);
    }
    if let Some(end) = src.fixed_width_escape(i) {
        operand.append(&src.text(i..end), false, index)?;
        return Ok(end);
    }
    let Some(next) = src.at(i + 1) else {
        return Err(syntax_error(format!("Unterminated escape in character class at index {index}")));
    };
    if let Some(raw) = raw_whitespace_escape(next) {
        operand.append(raw, false, index)?;
    } else if let 'W' | 'H' = next {
        let inner = if next == 'W' { UNICODE_WORD_CHARS_IN_CLASS } else { HEX_DIGIT_CHARS };
        operand.add_atom(format!("[^{inner}]"), index, true)?;
    } else if let Some(rewrite) = class_escape_rewrite(next) {
        operand.append(rewrite, next != 'a' && next != 'e', index)?;
    } else if next.is_ascii_alphanumeric() || JS_SYNTAX_CHARS.contains(next) || next == '-' {
        operand.append(&format!(r"\{next}"), false, index)?;
    } else {
        operand.append(&next.to_string(), false, index)?;
    }
    Ok(i + 2)
}

fn ascii_fold_additions(positive_atom: &str) -> Result<String> {
    let membership = compile(&format!("^(?:{positive_atom})$"), "u")?;
    let mut additions = String::new();
    for upper in 'A'..='Z' {
        let lower = upper.to_ascii_lowercase();
        let has = |c: char| membership.find(c.encode_utf8(&mut [0; 4])).is_some();
        let (has_upper, has_lower) = (has(upper), has(lower));
        if has_upper != has_lower {
            additions.push(if has_upper { lower } else { upper });
        }
    }
    Ok(additions)
}

struct ParsedClass {
    atom: String,
    end: usize,
    negated: bool,
    contains_complex_set: bool,
    contains_nested_negated_complex_set: bool,
}

fn parse_character_class(src: &Source, start: usize, ascii_fold: bool, apply_ascii_fold: bool, depth: usize) -> Result<ParsedClass> {
    let start_index = src.index(start);
    if depth > MAX_CHARACTER_CLASS_NESTING_DEPTH {
        return Err(syntax_error(format!(
            "Maximum character-class nesting depth of {MAX_CHARACTER_CLASS_NESTING_DEPTH} exceeded at index {start_index}"
        )));
    }
    let mut i = start + 1;
    let negated = src.at(i) == Some('^');
    if negated {
        i += 1;
    }
    let first_content = i;
    let mut operands: Vec<Operand> = Vec::new();
    let mut operand = Operand::new();
    let mut contains_nested_negated_complex_set = false;
    while let Some(c) = src.at(i) {
        let index = src.index(i);
        let empty_operand = || syntax_error(format!("Malformed character-class intersection with an empty operand at index {index}"));
        if c == '\\' {
            i = rewrite_character_class_escape(src, i, &mut operand)?;
            continue;
        }
        if c == ']' {
            if i == first_content {
                operand.append(r"\]", false, index)?;
                i += 1;
                continue;
            }
            if operand.tail == Tail::None {
                return Err(if operands.is_empty() { syntax_error(format!("Empty character class at index {start_index}")) } else { empty_operand() });
            }
            let is_direct_class = operands.is_empty() && operand.alternatives.is_empty();
            let mut direct_fragment = operand.fragment.clone();
            operands.push(operand);
            let contains_complex_set = operands.iter().any(|o| o.contains_complex_set);
            if negated && operands.len() > 1 && contains_nested_negated_complex_set {
                return Err(syntax_error(format!(
                    "Unsupported outer-negated character-class intersection with a nested negated class containing a Unicode property, POSIX class, or shorthand at index {start_index}"
                )));
            }
            let mut positive_atom = operands[0].compile();
            if operands.len() > 1 {
                let lookaheads: String = operands[1..].iter().map(|o| format!("(?={})", o.compile())).collect();
                positive_atom = format!("(?:{lookaheads}{positive_atom})");
            }
            if ascii_fold && apply_ascii_fold {
                let additions = ascii_fold_additions(&positive_atom)?;
                if !additions.is_empty() {
                    if is_direct_class {
                        direct_fragment.push_str(&additions);
                        positive_atom = format!("[{direct_fragment}]");
                    } else {
                        positive_atom = character_set_union(&[positive_atom, format!("[{additions}]")]);
                    }
                }
            }
            let atom = match (negated, is_direct_class) {
                (true, true) => format!("[^{direct_fragment}]"),
                (true, false) => format!("(?:(?!{positive_atom}){ANY_CODE_POINT})"),
                (false, _) => positive_atom,
            };
            return Ok(ParsedClass { atom, end: i + 1, negated, contains_complex_set, contains_nested_negated_complex_set });
        }
        if src.starts_with(i, "&&") {
            if operand.tail == Tail::None {
                return Err(empty_operand());
            }
            operands.push(std::mem::replace(&mut operand, Operand::new()));
            i += 2;
            continue;
        }
        if c == '[' {
            if src.starts_with(i, "[:^:]") {
                return Err(syntax_error(format!("Malformed empty negated POSIX character class at index {index}")));
            }
            if let Some((posix_negated, name, end)) = src.posix_bracket(i) {
                let Some(fragment) = posix_class_fragment(&name) else {
                    return Err(syntax_error(format!("Unsupported POSIX character class \"{name}\" at index {index}")));
                };
                if ascii_fold && posix_negated && (name == "lower" || name == "upper") {
                    return Err(syntax_error(format!("Unsupported negated POSIX {name} class inside an inline case-insensitive group")));
                }
                if posix_negated {
                    operand.add_atom(format!("[^{fragment}]"), index, true)?;
                } else {
                    operand.append(fragment, true, index)?;
                }
                i = end;
                continue;
            }
            if src.unsupported_posix_bracket(i) {
                return Err(syntax_error(format!("Unsupported POSIX collating or equivalence bracket expression at index {index}")));
            }
            let nested = parse_character_class(src, i, ascii_fold, false, depth + 1)?;
            operand.add_atom(nested.atom, index, nested.contains_complex_set)?;
            contains_nested_negated_complex_set |= nested.contains_nested_negated_complex_set || nested.negated && nested.contains_complex_set;
            i = nested.end;
            continue;
        }
        if c == '-' {
            let is_terminal_literal = src.at(i + 1) == Some(']') || src.starts_with(i + 1, "&&");
            if operand.tail == Tail::Set && !is_terminal_literal {
                return Err(range_error(index));
            }
            if matches!(operand.tail, Tail::None | Tail::Range | Tail::CompleteRange) || is_terminal_literal {
                operand.append(r"\-", false, index)?;
            } else {
                operand.fragment.push('-');
                operand.tail = Tail::Range;
            }
            i += 1;
            continue;
        }
        if c == '^' && operand.fragment.is_empty() {
            operand.append(r"\^", false, index)?;
        } else {
            operand.append(c.encode_utf8(&mut [0; 4]), false, index)?;
        }
        i += 1;
    }
    let what = if operands.is_empty() { "Unterminated character class" } else { "Unterminated character-class intersection" };
    Err(syntax_error(format!("{what} at index {start_index}")))
}

/// `rewrite_oniguruma_to_js`: the JS (`u` flag) source of an Oniguruma pattern.
pub fn rewrite_oniguruma_to_js(regex: &str) -> Result<String> {
    let src = Source(regex.chars().collect());
    let mut out = String::new();
    let mut atom_start: Option<usize> = None;
    let mut last_was_quantifier = false;
    let mut ascii_fold = false;
    let mut groups: Vec<(usize, bool)> = Vec::new();
    let mut i = 0;
    macro_rules! emit_atom {
        ($text:expr) => {{
            atom_start = Some(out.len());
            out.push_str($text);
            last_was_quantifier = false;
        }};
    }
    while let Some(c) = src.at(i) {
        match c {
            '\\' => {
                if let Some((kind, body, end)) = src.braced_escape(i) {
                    let replacement = if kind == 'x' {
                        let escape = format!(r"\u{{{body}}}");
                        if ascii_fold { ascii_folded_hex_atom(&body).unwrap_or(escape) } else { escape }
                    } else if body == "Word" {
                        if kind == 'p' { format!("[{UNICODE_WORD_CHARS}]") } else { format!("[^{UNICODE_WORD_CHARS}]") }
                    } else {
                        src.text(i..end)
                    };
                    emit_atom!(&replacement);
                    i = end;
                    continue;
                }
                if let Some(end) = src.fixed_width_escape(i) {
                    let text = src.text(i..end);
                    let folded = if ascii_fold && !text.starts_with(r"\c") { ascii_folded_hex_atom(&text[2..]) } else { None };
                    emit_atom!(&folded.unwrap_or(text));
                    i = end;
                    continue;
                }
                let Some(next) = src.at(i + 1) else {
                    out.push(c);
                    break;
                };
                i += 2;
                if next == 'G' {
                    continue;
                }
                if let Some(raw) = raw_whitespace_escape(next) {
                    emit_atom!(raw);
                } else if let Some(rewrite) = escape_rewrite(next) {
                    emit_atom!(&rewrite);
                } else if next.is_ascii_alphanumeric() || JS_SYNTAX_CHARS.contains(next) {
                    emit_atom!(&format!(r"\{next}"));
                } else {
                    emit_atom!(next.encode_utf8(&mut [0; 4]));
                }
            }
            '[' => {
                let parsed = parse_character_class(&src, i, ascii_fold, true, 1)?;
                emit_atom!(&parsed.atom);
                i = parsed.end;
            }
            ']' | '}' => {
                emit_atom!(if c == ']' { r"\]" } else { r"\}" });
                i += 1;
            }
            '.' => {
                emit_atom!(r"[^\n]");
                i += 1;
            }
            '^' | '$' => {
                emit_atom!(if c == '^' { LINE_START_ANCHOR } else { LINE_END_ANCHOR });
                i += 1;
            }
            '(' => {
                let inline_case_insensitive = src.starts_with(i, "(?i:");
                let end = if inline_case_insensitive { i + 4 } else { src.group_prefix(i) };
                let prefix = src.text(i..end);
                groups.push((out.len(), ascii_fold));
                if inline_case_insensitive {
                    ascii_fold = true;
                }
                out.push_str(if inline_case_insensitive || prefix == "(?>" { "(?:" } else { &prefix });
                last_was_quantifier = false;
                i = end;
            }
            ')' => {
                out.push(c);
                let group = groups.pop();
                atom_start = group.map(|g| g.0);
                ascii_fold = group.is_some_and(|g| g.1);
                last_was_quantifier = false;
                i += 1;
            }
            '|' => {
                out.push(c);
                atom_start = None;
                last_was_quantifier = false;
                i += 1;
            }
            '{' => {
                let (Some((body, end)), Some(start)) = (src.quantifier_brace(i), atom_start) else {
                    emit_atom!(r"\{");
                    i += 1;
                    continue;
                };
                let body = if body.starts_with(',') { format!("0{body}") } else { body };
                i = end;
                match src.at(i) {
                    Some(following @ ('+' | '*')) => {
                        out = format!("{}(?:{}{{{body}}}){following}", &out[..start], &out[start..]);
                        i += 1;
                    }
                    _ => out.push_str(&format!("{{{body}}}")),
                }
                last_was_quantifier = true;
            }
            '+' if last_was_quantifier => i += 1,
            '+' | '*' | '?' => {
                out.push(c);
                last_was_quantifier = true;
                i += 1;
            }
            _ => {
                if ascii_fold && c.is_ascii_alphabetic() {
                    emit_atom!(&format!("[{}{}]", c.to_ascii_lowercase(), c.to_ascii_uppercase()));
                } else {
                    emit_atom!(c.encode_utf8(&mut [0; 4]));
                }
                i += 1;
            }
        }
    }
    Ok(out)
}

/// Writes out the properties the Unicode tables cover, so they match as in Node, not as in
/// the regex engine's own (older) tables.
fn expand_properties(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let (mut in_class, mut rest) = (false, source);
    while let Some(c) = rest.chars().next() {
        let mut take = c.len_utf8();
        match c {
            '\\' => {
                let property = rest[1..].starts_with(['p', 'P']).then(|| rest[2..].strip_prefix('{')?.split_once('}')).flatten();
                if let Some((name, after)) = property
                    && let Some(ranges) = property_ranges(name)
                {
                    let ranges = if rest[1..].starts_with('P') { complement(&ranges) } else { ranges };
                    if !in_class {
                        out.push('[');
                    }
                    for (a, b) in ranges {
                        out.push_str(&format!(r"\u{{{a:x}}}-\u{{{b:x}}}"));
                    }
                    if !in_class {
                        out.push(']');
                    }
                    rest = after;
                    continue;
                }
                take += rest[1..].chars().next().map_or(0, char::len_utf8);
            }
            '[' => in_class = true,
            ']' => in_class = false,
            _ => {}
        }
        out.push_str(&rest[..take]);
        rest = &rest[take..];
    }
    out
}

/// `/(\\[pP])\{([^}=]+)\}/g` → a bare script name (`\p{Han}`) spelt as JS wants it.
fn spell_scripts(source: &str) -> String {
    let (mut out, mut rest) = (String::new(), source);
    while let Some(at) = rest.find('\\') {
        let tail = &rest[at..];
        let name = tail[1..].starts_with(['p', 'P']).then(|| tail[2..].strip_prefix('{')?.split_once('}')).flatten().map(|p| p.0);
        out.push_str(&rest[..at]);
        match name.filter(|n| !n.is_empty() && !n.contains('=')) {
            Some(n) if property_ranges(n).is_none() && regress::Regex::with_flags(&format!(r"\p{{{n}}}"), "u").is_err() => {
                out.push_str(&format!("{}{{Script={n}}}", &tail[..2]));
                rest = &tail[n.len() + 4..];
            }
            _ => {
                let take = 1 + tail[1..].chars().next().map_or(0, char::len_utf8);
                out.push_str(&tail[..take]);
                rest = &tail[take..];
            }
        }
    }
    out + rest
}

/// `compile_unicode_regexp`. The reason after the last colon is the regex engine's, not V8's.
fn compile(source: &str, flags: &str) -> Result<regress::Regex> {
    let build = |s: &str| regress::Regex::with_flags(&expand_properties(s), flags);
    let first = match build(source) {
        Ok(re) => return Ok(re),
        Err(e) => e,
    };
    let rewritten = spell_scripts(source);
    if rewritten != source && let Ok(re) = build(&rewritten) {
        return Ok(re);
    }
    Err(syntax_error(format!("Invalid regular expression: /{source}/{flags}: {first}")))
}

/// A compiled `gu` pattern.
pub struct JsRegex(regress::Regex);

impl JsRegex {
    /// A JS source, `u` flag.
    pub fn new(source: &str) -> Result<Self> {
        compile(source, "u").map(Self)
    }
    /// `create_pattern`: `{ "Regex": … }` or `{ "String": … }`. `None` for another shape, which
    /// matches nothing.
    pub fn from_pattern(pattern: &Value, invert: bool) -> Result<Option<Self>> {
        if let Some(regex) = pattern.get("Regex") {
            let regex = regex.as_str().ok_or_else(|| Error::type_error("regex.replace is not a function"))?;
            return compile(&rewrite_oniguruma_to_js(&normalize_bloom_split_char_class(regex))?, "gu").map(|r| Some(Self(r)));
        }
        if let Some(string) = pattern.get("String") {
            let string = string.as_str().ok_or_else(|| Error::type_error("string.replace is not a function"))?;
            let mut escaped = String::new();
            for c in string.chars() {
                if ".*+?^${}()|[]\\".contains(c) {
                    escaped.push('\\');
                }
                escaped.push(c);
            }
            return compile(&if invert { escaped } else { format!("({escaped})") }, "gu").map(|r| Some(Self(r)));
        }
        eprintln!("Unknown pattern type: {pattern}");
        Ok(None)
    }
    /// `text.match(regex) || []`.
    pub fn matches<'t>(&self, text: &'t str) -> Vec<&'t str> {
        self.0.find_iter(text).map(|m| &text[m.range()]).collect()
    }
    /// `text.replaceAll(regex, content)`, with `$1`, `$&` and the like read in `content`.
    pub fn replace_all(&self, text: &str, content: &str) -> String {
        let (mut out, mut prev) = (String::with_capacity(text.len()), 0);
        for m in self.0.find_iter(text) {
            out.push_str(&text[prev..m.start()]);
            if content.contains('$') {
                substitute(&mut out, text, &m, content);
            } else {
                out.push_str(content);
            }
            prev = m.end();
        }
        out.push_str(&text[prev..]);
        out
    }
    /// `text.split(regex)`: captured groups are part of the result.
    pub fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        if text.is_empty() {
            return if self.0.find(text).is_some() { vec![] } else { vec![text] };
        }
        let (mut out, mut start, mut at) = (Vec::new(), 0, 0);
        while at < text.len() {
            let Some(m) = self.0.find_from(text, at).next().filter(|m| m.start() < text.len()) else { break };
            if m.end() == start {
                at = m.start() + text[m.start()..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
            out.push(&text[start..m.start()]);
            out.extend(m.groups().skip(1).flatten().map(|r| &text[r]));
            start = m.end();
            // An empty match further on consumed nothing: the next search moves past it.
            at = start;
        }
        out.push(&text[start..]);
        out
    }
    /// The package's `regex_split`: the matches and the text between them, no empty part.
    pub fn split_keeping<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let (mut out, mut prev) = (Vec::new(), 0);
        for m in self.0.find_iter(text) {
            out.extend([&text[prev..m.start()], &text[m.range()]].into_iter().filter(|s| !s.is_empty()));
            prev = m.end();
        }
        if prev < text.len() {
            out.push(&text[prev..]);
        }
        out
    }
}

/// ECMAScript `GetSubstitution`.
fn substitute(out: &mut String, text: &str, m: &regress::Match, content: &str) {
    let groups = m.captures.len();
    let group = |n: usize| m.group(n).map_or("", |r| &text[r]);
    let mut rest = content;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        let digit = |k: usize| tail.as_bytes().get(k).filter(|b| b.is_ascii_digit()).map(|b| (b - b'0') as usize);
        let (piece, used) = match tail.chars().next() {
            Some('$') => ("$", 1),
            Some('&') => (group(0), 1),
            Some('`') => (&text[..m.start()], 1),
            Some('\'') => (&text[m.end()..], 1),
            Some('0'..='9') => {
                let one = digit(0).unwrap_or(0);
                match digit(1).map(|d| one * 10 + d) {
                    Some(two) if (1..=groups).contains(&two) => (group(two), 2),
                    _ if (1..=groups).contains(&one) => (group(one), 1),
                    _ => ("$", 0),
                }
            }
            Some('<') if m.named_groups().next().is_some() && tail.contains('>') => {
                let name = &tail[1..tail.find('>').unwrap_or(1)];
                (m.named_group(name).map_or("", |r| &text[r]), name.len() + 2)
            }
            _ => ("$", 0),
        };
        out.push_str(piece);
        rest = &tail[used..];
    }
    out.push_str(rest);
}
