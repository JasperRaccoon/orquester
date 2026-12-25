//! `create_pre_tokenizer` and the pre-tokenizers.
use super::js::{or, string, text};
use super::regex::JsRegex;
use super::unicode::{is_js_space, is_punctuation, trim};
use rt_core::{Error, Result};
use serde_json::Value;

pub enum PreTokenizer {
    Bert,
    Sequence(Vec<PreTokenizer>),
    Whitespace,
    WhitespaceSplit,
    Metaspace { replacement: String, str_rep: String, prepend_scheme: String },
    ByteLevel { add_prefix_space: bool, pattern: Option<JsRegex> },
    Split { pattern: Option<JsRegex>, mode: SplitMode },
    Punctuation,
    Digits { individual: bool },
    Replace { pattern: Option<JsRegex>, content: String },
    FixedLength(usize),
}

pub enum SplitMode {
    /// `invert`: the matches are the tokens.
    Matches,
    Removed,
    /// Any other behaviour: the matches and what is between them.
    Kept,
}

impl PreTokenizer {
    /// `None` for a null config.
    pub fn new(config: &Value) -> Result<Option<Self>> {
        if config.is_null() {
            return Ok(None);
        }
        let flag = |key: &str, fallback: bool| or(config.get(key), fallback);
        let pattern = |invert: bool| JsRegex::from_pattern(config.get("pattern").unwrap_or(&Value::Null), invert);
        Ok(Some(match text(config, "type") {
            Some("BertPreTokenizer") => Self::Bert,
            Some("Sequence") => {
                let children = config.get("pretokenizers").and_then(Value::as_array).into_iter().flatten();
                Self::Sequence(children.map(Self::new).filter_map(Result::transpose).collect::<Result<_>>()?)
            }
            Some("Whitespace") => Self::Whitespace,
            Some("WhitespaceSplit") => Self::WhitespaceSplit,
            Some("Metaspace") => {
                let replacement = text(config, "replacement").unwrap_or("\u{2581}").to_owned();
                Self::Metaspace {
                    str_rep: text(config, "str_rep").filter(|s| !s.is_empty()).unwrap_or(&replacement).to_owned(),
                    prepend_scheme: text(config, "prepend_scheme").unwrap_or("always").to_owned(),
                    replacement,
                }
            }
            Some("ByteLevel") => Self::ByteLevel {
                add_prefix_space: flag("add_prefix_space", false),
                pattern: flag("use_regex", true)
                    .then(|| JsRegex::new(r"'s|'t|'re|'ve|'m|'ll|'d| ?\p{L}+| ?\p{N}+| ?[^\s\p{L}\p{N}]+|\s+(?!\S)|\s+"))
                    .transpose()?,
            },
            Some("Split") => Self::Split {
                pattern: pattern(flag("invert", true))?,
                mode: if flag("invert", false) {
                    SplitMode::Matches
                } else if text(config, "behavior").is_some_and(|b| b.to_lowercase() == "removed") {
                    SplitMode::Removed
                } else {
                    SplitMode::Kept
                },
            },
            Some("Punctuation") => Self::Punctuation,
            Some("Digits") => Self::Digits { individual: flag("individual_digits", false) },
            Some("Replace") => Self::Replace { pattern: pattern(true)?, content: text(config, "content").unwrap_or("").to_owned() },
            Some("FixedLength") => {
                let length = config.get("length").and_then(Value::as_u64).filter(|n| *n > 0);
                Self::FixedLength(length.ok_or_else(|| Error::range_error("Invalid array length"))? as usize)
            }
            _ => return Err(Error::new(format!("Unknown PreTokenizer type: {}", string(config.get("type"))))),
        }))
    }

    /// `section_index`: which of the added-token-delimited sections of the input this is.
    pub fn pre_tokenize(&self, text: &str, section_index: usize) -> Vec<String> {
        let owned = |parts: Vec<&str>| parts.into_iter().filter(|s| !s.is_empty()).map(str::to_owned).collect::<Vec<_>>();
        match self {
            Self::Bert => runs(trim(text, true, true), |c| match c {
                c if is_punctuation(c) => Run::Alone,
                c if is_js_space(c) => Run::Skip,
                _ => Run::Join(0),
            }),
            Self::Sequence(all) => all.iter().fold(vec![text.to_owned()], |parts, p| parts.iter().flat_map(|t| p.pre_tokenize(t, section_index)).collect()),
            // `\w` without the `u` flag is ASCII.
            Self::Whitespace => runs(text, |c| match c {
                c if is_js_space(c) => Run::Skip,
                c if c.is_ascii_alphanumeric() || c == '_' => Run::Join(0),
                _ => Run::Join(1),
            }),
            Self::WhitespaceSplit => text.split(is_js_space).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
            Self::Metaspace { replacement, str_rep, prepend_scheme } => {
                let mut normalized = text.replace(' ', str_rep);
                if !normalized.starts_with(replacement.as_str()) && (prepend_scheme == "always" || prepend_scheme == "first" && section_index == 0) {
                    normalized.insert_str(0, str_rep);
                }
                vec![normalized]
            }
            Self::ByteLevel { add_prefix_space, pattern } => {
                let prefixed = (*add_prefix_space && !text.starts_with(' ')).then(|| format!(" {text}"));
                let text = prefixed.as_deref().unwrap_or(text);
                let tokens = pattern.as_ref().map_or_else(|| vec![text], |p| p.matches(text));
                tokens.into_iter().map(|t| t.bytes().map(byte_to_unicode).collect()).collect()
            }
            Self::Split { pattern: None, .. } => vec![],
            Self::Split { pattern: Some(p), mode } => owned(match mode {
                SplitMode::Matches => p.matches(text),
                SplitMode::Removed => p.split(text),
                SplitMode::Kept => p.split_keeping(text),
            }),
            Self::Punctuation => runs(text, |c| Run::Join(is_punctuation(c) as u8)),
            Self::Digits { individual } => runs(text, |c| match c.is_ascii_digit() {
                true if *individual => Run::Alone,
                digit => Run::Join(digit as u8),
            }),
            Self::Replace { pattern, content } => vec![pattern.as_ref().map_or_else(|| text.to_owned(), |p| p.replace_all(text, content))],
            Self::FixedLength(length) => {
                let units: Vec<u16> = text.encode_utf16().collect();
                units.chunks(*length).map(String::from_utf16_lossy).collect()
            }
        }
    }
}

enum Run {
    /// Not part of any token.
    Skip,
    /// A token by itself.
    Alone,
    /// Joined with its neighbours of the same class.
    Join(u8),
}

/// The tokens of a pattern that is an alternation of single-character classes.
fn runs(text: &str, class: impl Fn(char) -> Run) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut open: Option<u8> = None;
    for c in text.chars() {
        match (class(c), out.last_mut()) {
            (Run::Join(k), Some(last)) if open == Some(k) => last.push(c),
            (Run::Join(k), _) => {
                out.push(c.into());
                open = Some(k);
            }
            (Run::Alone, _) => {
                out.push(c.into());
                open = None;
            }
            (Run::Skip, _) => open = None,
        }
    }
    out
}

/// GPT-2's `bytes_to_unicode`: printable bytes as themselves, the others from U+0100 up.
fn byte_to_unicode(byte: u8) -> char {
    let shifted = match byte {
        b'!'..=b'~' | 0xa1..=0xac | 0xae..=0xff => return byte as char,
        0..=0x20 => byte as u32,
        0x7f..=0xa0 => byte as u32 - 0x7f + 33,
        0xad => 67,
    };
    char::from_u32(256 + shifted).unwrap_or(byte as char)
}
