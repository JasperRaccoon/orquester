//! `create_normalizer` and the normalizers.
use super::js::{or, string, text};
use super::regex::JsRegex;
use super::unicode::{Form, general_category, is_js_space, normalize, remove_marks, trim};
use rt_core::{Error, Result};
use serde_json::Value;

pub enum Normalizer {
    Bert { clean_text: bool, handle_chinese_chars: bool, lowercase: bool, strip_accents: Option<bool> },
    Precompiled,
    Sequence(Vec<Normalizer>),
    Replace { pattern: Option<JsRegex>, content: String },
    Unicode(Form),
    Strip { left: bool, right: bool },
    StripAccents,
    Lowercase,
    Prepend(String),
}

impl Normalizer {
    /// `None` for a null config.
    pub fn new(config: &Value) -> Result<Option<Self>> {
        if config.is_null() {
            return Ok(None);
        }
        let flag = |key: &str| or(config.get(key), false);
        Ok(Some(match text(config, "type") {
            Some("BertNormalizer") => Self::Bert {
                clean_text: flag("clean_text"),
                handle_chinese_chars: flag("handle_chinese_chars"),
                lowercase: flag("lowercase"),
                strip_accents: config.get("strip_accents").filter(|v| !v.is_null()).map(|v| or(Some(v), false)),
            },
            Some("Precompiled") => Self::Precompiled,
            Some("Sequence") => {
                let children = config.get("normalizers").and_then(Value::as_array).into_iter().flatten();
                Self::Sequence(children.map(Self::new).filter_map(Result::transpose).collect::<Result<_>>()?)
            }
            Some("Replace") => Self::Replace {
                pattern: JsRegex::from_pattern(config.get("pattern").unwrap_or(&Value::Null), true)?,
                content: text(config, "content").unwrap_or("").to_owned(),
            },
            Some("NFC") => Self::Unicode(Form::Nfc),
            Some("NFD") => Self::Unicode(Form::Nfd),
            Some("NFKC") => Self::Unicode(Form::Nfkc),
            Some("NFKD") => Self::Unicode(Form::Nfkd),
            Some("Strip") => Self::Strip { left: flag("strip_left"), right: flag("strip_right") },
            Some("StripAccents") => Self::StripAccents,
            Some("Lowercase") => Self::Lowercase,
            Some("Prepend") => Self::Prepend(string(config.get("prepend"))),
            _ => return Err(Error::new(format!("Unknown Normalizer type: {}", string(config.get("type"))))),
        }))
    }

    pub fn normalize(&self, text: &str) -> String {
        match self {
            Self::Bert { clean_text, handle_chinese_chars, lowercase, strip_accents } => {
                let mut text = if *clean_text { bert_clean(text) } else { text.to_owned() };
                if *handle_chinese_chars {
                    text = space_chinese_chars(&text);
                }
                if *lowercase {
                    text = text.to_lowercase();
                }
                if strip_accents.unwrap_or(*lowercase) {
                    text = normalize(&text, Form::Nfd).chars().filter(|c| c.is_ascii() || general_category(*c) != "Mn").collect();
                }
                text
            }
            Self::Precompiled => precompiled(text),
            Self::Sequence(all) => all.iter().fold(text.to_owned(), |t, n| n.normalize(&t)),
            Self::Replace { pattern, content } => pattern.as_ref().map_or_else(|| text.to_owned(), |p| p.replace_all(text, content)),
            Self::Unicode(form) => normalize(text, *form),
            Self::Strip { left, right } => trim(text, *left, *right).to_owned(),
            Self::StripAccents => remove_marks(text),
            Self::Lowercase => text.to_lowercase(),
            Self::Prepend(prefix) => format!("{prefix}{text}"),
        }
    }
}

/// Drops control and invalid characters; every whitespace becomes a space.
fn bert_clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\t' | '\n' | '\r' => Some(' '),
            '\0' | '\u{fffd}' => None,
            c if matches!(general_category(c), "Cc" | "Cf" | "Co") => None,
            c if is_js_space(c) => Some(' '),
            c => Some(c),
        })
        .collect()
}

/// The package looks at UTF-16 units, so only the BMP's ideographs get their spaces.
fn space_chinese_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}' | '\u{f900}'..='\u{faff}') {
            out.extend([' ', c, ' ']);
        } else {
            out.push(c);
        }
    }
    out
}

/// The package never reads `precompiled_charsmap`: SentencePiece's nmt_nfkc rules, written out.
fn precompiled(text: &str) -> String {
    let text: String = text
        .chars()
        .filter_map(|c| match c {
            '\u{1}'..='\u{8}' | '\u{b}' | '\u{e}'..='\u{1f}' | '\u{7f}' | '\u{8f}' | '\u{9f}' => None,
            '\t' | '\n' | '\u{c}' | '\r' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200f}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{2581}'
            | '\u{3000}' | '\u{feff}' | '\u{fffd}' => Some(' '),
            c => Some(c),
        })
        .collect();
    // The fullwidth tilde is kept: NFKC would make it "~".
    text.split('\u{ff5e}').map(|part| normalize(part, Form::Nfkc)).collect::<Vec<_>>().join("\u{ff5e}")
}
