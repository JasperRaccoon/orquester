//! The JS string primitives the tokenizer is written with, at Node's Unicode version (the crates'
//! own tables are older or newer than it).
use super::unicode_tables::{ALPHABETIC, GC, GC_NAMES, LOWERCASE, UPPERCASE};
use std::cmp::Ordering;
use unicode_normalization::UnicodeNormalization;

fn in_range(first: u32, last: u32, c: u32) -> Ordering {
    if last < c {
        Ordering::Less
    } else if first > c {
        Ordering::Greater
    } else {
        Ordering::Equal
    }
}

/// The two-letter general category, `"Cn"` for an unassigned code point.
pub fn general_category(c: char) -> &'static str {
    match GC.binary_search_by(|r| in_range(r.0, r.1, c as u32)) {
        Ok(i) => GC_NAMES[GC[i].2 as usize],
        Err(_) => "Cn",
    }
}

/// JS `\s`, and what `trim` removes (`White_Space` plus U+FEFF, minus U+0085).
pub fn is_js_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

/// The package's `PUNCTUATION_REGEX` class: `\p{P}` and the ASCII symbols.
pub fn is_punctuation(c: char) -> bool {
    c.is_ascii_punctuation() || general_category(c).starts_with('P')
}

/// `"trim"`, `"trimStart"` or `"trimEnd"` of JS.
pub fn trim(text: &str, start: bool, end: bool) -> &str {
    let text = if start { text.trim_start_matches(is_js_space) } else { text };
    if end { text.trim_end_matches(is_js_space) } else { text }
}

#[derive(Clone, Copy, Debug)]
pub enum Form {
    Nfc,
    Nfd,
    Nfkc,
    Nfkd,
}

/// `text.normalize(form)`. A code point Node does not know yet is inert there, whatever newer
/// tables say, so the text on each side of it is normalised on its own.
pub fn normalize(text: &str, form: Form) -> String {
    if text.is_ascii() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut start = 0;
    let mut push = |out: &mut String, part: &str| match form {
        Form::Nfc => out.extend(part.nfc()),
        Form::Nfd => out.extend(part.nfd()),
        Form::Nfkc => out.extend(part.nfkc()),
        Form::Nfkd => out.extend(part.nfkd()),
    };
    for (i, c) in text.char_indices().filter(|(_, c)| !c.is_ascii() && general_category(*c) == "Cn") {
        push(&mut out, &text[start..i]);
        out.push(c);
        start = i + c.len_utf8();
    }
    push(&mut out, &text[start..]);
    out
}

/// `text.replace(/\p{M}/gu, "")`.
pub fn remove_marks(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii() || !general_category(*c).starts_with('M')).collect()
}

/// The sorted code point ranges of a `\p{name}` the tables cover: a general category (short or
/// long name, one letter for a group), or one of the three derived core properties.
pub fn property_ranges(name: &str) -> Option<Vec<(u32, u32)>> {
    let name = name.strip_prefix("General_Category=").or_else(|| name.strip_prefix("gc=")).unwrap_or(name);
    let category = match name {
        "Alphabetic" | "Alpha" => return Some(ALPHABETIC.to_vec()),
        "Lowercase" | "Lower" => return Some(LOWERCASE.to_vec()),
        "Uppercase" | "Upper" => return Some(UPPERCASE.to_vec()),
        "Letter" => "L",
        "Mark" | "Combining_Mark" => "M",
        "Number" => "N",
        "Punctuation" | "punct" => "P",
        "Symbol" => "S",
        "Separator" => "Z",
        "Other" => "C",
        "Uppercase_Letter" => "Lu",
        "Lowercase_Letter" => "Ll",
        "Titlecase_Letter" => "Lt",
        "Modifier_Letter" => "Lm",
        "Other_Letter" => "Lo",
        "Nonspacing_Mark" => "Mn",
        "Spacing_Mark" => "Mc",
        "Enclosing_Mark" => "Me",
        "Decimal_Number" | "digit" => "Nd",
        "Letter_Number" => "Nl",
        "Other_Number" => "No",
        "Connector_Punctuation" => "Pc",
        "Dash_Punctuation" => "Pd",
        "Open_Punctuation" => "Ps",
        "Close_Punctuation" => "Pe",
        "Initial_Punctuation" => "Pi",
        "Final_Punctuation" => "Pf",
        "Other_Punctuation" => "Po",
        "Math_Symbol" => "Sm",
        "Currency_Symbol" => "Sc",
        "Modifier_Symbol" => "Sk",
        "Other_Symbol" => "So",
        "Space_Separator" => "Zs",
        "Line_Separator" => "Zl",
        "Paragraph_Separator" => "Zp",
        "Control" | "cntrl" => "Cc",
        "Format" => "Cf",
        "Surrogate" => "Cs",
        "Private_Use" => "Co",
        "Unassigned" => "Cn",
        "LC" | "Cased_Letter" => "LC",
        n if n.len() == 1 && "LMNPSZC".contains(n) => n,
        n if GC_NAMES.contains(&n) => n,
        _ => return None,
    };
    // `C` and `Cn` hold the gaps between the listed ranges.
    if matches!(category, "C" | "Cn") {
        let listed = GC.iter().filter(|r| category == "Cn" || !GC_NAMES[r.2 as usize].starts_with('C')).map(|r| (r.0, r.1));
        return Some(complement(&merge(listed)));
    }
    let wanted = |i: u8| {
        let n = GC_NAMES[i as usize];
        if category == "LC" { matches!(n, "Lu" | "Ll" | "Lt") } else { n.starts_with(category) }
    };
    Some(merge(GC.iter().filter(|r| wanted(r.2)).map(|r| (r.0, r.1))))
}

fn merge(ranges: impl Iterator<Item = (u32, u32)>) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if last.1 + 1 == a => last.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

/// Every code point outside sorted `ranges`.
pub fn complement(ranges: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    let mut next = 0;
    for &(a, b) in ranges {
        if a > next {
            out.push((next, a - 1));
        }
        next = b + 1;
    }
    if next <= 0x10ffff {
        out.push((next, 0x10ffff));
    }
    out
}
