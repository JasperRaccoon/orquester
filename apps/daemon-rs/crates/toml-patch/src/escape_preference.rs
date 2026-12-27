//! Port of `escape-preference.ts`: keeps the escapes a string was written with. The first escape seen for a character
//! (`\u263A` rather than the bare character) is taken as the preferred spelling of that character.
use crate::parse_string::escape;
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EscapeMode {
    SinglelineBasic,
    MultilineBasic,
}

fn mandatory_escaping(ch: char, mode: EscapeMode, upper_case: bool, out: &mut String) {
    let single = mode == EscapeMode::SinglelineBasic;
    match ch {
        '\\' => out.push_str("\\\\"),
        '\u{8}' => out.push_str("\\b"),
        '\t' => out.push_str("\\t"),
        '\u{c}' => out.push_str("\\f"),
        '"' if single => out.push_str("\\\""),
        '\n' if single => out.push_str("\\n"),
        '\r' if single => out.push_str("\\r"),
        '\n' | '\r' => out.push(ch),
        ch if ch < ' ' || ch == '\u{7f}' => {
            let code = u32::from(ch);
            out.push_str(&if upper_case { format!("\\u{code:04X}") } else { format!("\\u{code:04x}") });
        }
        ch => out.push(ch),
    }
}

/// Uppercases the hex digits of the `\uXXXX` escapes of already escaped content. After an even run of backslashes the
/// sequence is text, and changing it would change the value.
pub(crate) fn upper_case_hex_escapes(escaped: &str) -> String {
    let b = escaped.as_bytes();
    let mut out = String::with_capacity(escaped.len());
    let mut from = 0;
    let mut i = 0;
    while i < b.len() {
        let run = b[i..].iter().take_while(|c| **c == b'\\').count();
        if run == 0 {
            i += 1;
            continue;
        }
        i += run;
        if b.get(i) != Some(&b'u') {
            continue;
        }
        let digits = b.get(i + 1..i + 5).unwrap_or(&[]);
        if digits.len() == 4 && digits.iter().all(|d| matches!(d, b'0'..=b'9' | b'a'..=b'f')) {
            if run % 2 == 1 {
                out.push_str(&escaped[from..=i]);
                out.push_str(&escaped[i + 1..i + 5].to_ascii_uppercase());
                from = i + 5;
            }
            i += 5;
        }
    }
    out.push_str(&escaped[from..]);
    out
}

fn collect_preferred_escapes(raw: &str) -> HashMap<char, String> {
    let mut preferred: HashMap<char, String> = HashMap::new();
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let (true, Some(code)) = (b[i] == b'\\', b.get(i + 1)) else {
            i += 1;
            continue;
        };
        let simple = match code {
            b'b' => Some('\u{8}'),
            b't' => Some('\t'),
            b'n' => Some('\n'),
            b'f' => Some('\u{c}'),
            b'r' => Some('\r'),
            b'"' => Some('"'),
            b'\\' => Some('\\'),
            _ => None,
        };
        if let Some(simple) = simple {
            // Newlines are handled by the string kind.
            if simple != '\n' && simple != '\r' {
                preferred.entry(simple).or_insert_with(|| format!("\\{}", char::from(*code)));
            }
            i += 2;
            continue;
        }
        let count = match code {
            b'x' => 2,
            b'u' => 4,
            b'U' => 8,
            _ => 0,
        };
        let digits = b.get(i + 2..i + 2 + count).unwrap_or(&[]);
        if !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit) {
            let text = &raw[i..i + 2 + count];
            if let Some(decoded) = u32::from_str_radix(&text[2..], 16).ok().and_then(char::from_u32) {
                preferred.entry(decoded).or_insert_with(|| text.to_owned());
            }
            i += 2 + count;
            continue;
        }
        i += 1;
    }
    preferred
}

/// Content for a `"..."` or `"""..."""` string, spelled as `existing_raw` spells its characters.
pub(crate) fn escape_string_content(value: &str, existing_raw: &str, mode: EscapeMode, upper_case: bool) -> String {
    let preferred = collect_preferred_escapes(existing_raw);
    if preferred.is_empty() && mode == EscapeMode::SinglelineBasic {
        return escape_basic(value, upper_case);
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match preferred.get(&ch) {
            Some(text) => escaped.push_str(text),
            None => mandatory_escaping(ch, mode, upper_case, &mut escaped),
        }
    }
    if mode == EscapeMode::SinglelineBasic {
        return escaped;
    }
    // A carriage return is only allowed as part of CRLF.
    escaped.replace("\r\n", "\u{0}").replace('\r', "\\r").replace('\u{0}', "\r\n").replace("\"\"\"", "\"\"\\\"")
}

/// JSON's escapes, plus U+007F which TOML forbids raw.
pub(crate) fn escape_basic(value: &str, upper_case: bool) -> String {
    let escaped = escape(value).replace('\u{7f}', "\\u007f");
    if upper_case { upper_case_hex_escapes(&escaped) } else { escaped }
}
