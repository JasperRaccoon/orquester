//! Port of the npm package `@huggingface/tokenizers` 0.2.0: text → token ids, id for id. (The Rust
//! crate of that name gives other ids: the JS one has its own SentencePiece normalisation, Unicode
//! tables and unknown-token rules.) Encoding only: the daemon never decodes.
mod js;
mod model;
mod normalizer;
mod post_processor;
mod pre_tokenizer;
mod regex;
mod unicode;
mod unicode_tables;

use js::{array_of, or, string, text};
use model::{Model, Token};
use normalizer::Normalizer;
use post_processor::PostProcessor;
use pre_tokenizer::PreTokenizer;
use regex::JsRegex;
use rt_core::{Error, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

/// A token matched in the raw text, before the model sees it.
#[derive(Clone, Debug)]
pub struct AddedToken {
    pub content: String,
    pub id: i64,
    pub lstrip: bool,
    pub rstrip: bool,
    pub normalized: bool,
}

/// A tokenizer read from a model's `tokenizer.json` and `tokenizer_config.json`. `Send + Sync`:
/// a big vocabulary can be built and used off the event loop.
pub struct Tokenizer {
    normalizer: Option<Normalizer>,
    pre_tokenizer: Option<PreTokenizer>,
    model: Model,
    post_processor: Option<PostProcessor>,
    /// By content, and by normalised content.
    added_tokens: HashMap<String, AddedToken>,
    splitter_unnormalized: Splitter,
    splitter_normalized: Splitter,
    remove_space: bool,
    do_lowercase_and_remove_accent: bool,
}

impl Tokenizer {
    /// `new Tokenizer(tokenizer, config)`: the two parsed JSON files. Throws the package's errors.
    pub fn new(tokenizer: &Value, config: &Value) -> Result<Self> {
        validate_object(tokenizer, "Tokenizer", &["model", "decoder", "post_processor", "pre_tokenizer", "normalizer"])?;
        validate_object(config, "Config", &[])?;
        let normalizer = Normalizer::new(&tokenizer["normalizer"])?;
        let pre_tokenizer = PreTokenizer::new(&tokenizer["pre_tokenizer"])?;
        let mut model = Model::new(&tokenizer["model"], config)?;
        let post_processor = PostProcessor::new(&tokenizer["post_processor"])?;
        check_decoder(&tokenizer["decoder"])?;
        let mut added_tokens = HashMap::new();
        let (mut unnormalized, mut normalized) = (Vec::new(), Vec::new());
        for config in array_of(tokenizer.get("added_tokens"), "this.tokenizer.added_tokens")? {
            let special = or(config.get("special"), false);
            let token = AddedToken {
                content: string(config.get("content")),
                id: config.get("id").and_then(Value::as_i64).unwrap_or(0),
                lstrip: or(config.get("lstrip"), false),
                rstrip: or(config.get("rstrip"), false),
                normalized: or(config.get("normalized"), !special),
            };
            model.add(&token.content, token.id);
            added_tokens.insert(token.content.clone(), token.clone());
            match normalizer.as_ref().filter(|_| token.normalized) {
                Some(n) => {
                    let content = n.normalize(&token.content);
                    normalized.push(content.clone());
                    added_tokens.insert(content, token);
                }
                None => unnormalized.push(token.content),
            }
        }
        Ok(Self {
            normalizer,
            pre_tokenizer,
            model,
            post_processor,
            added_tokens,
            splitter_unnormalized: Splitter::new(unnormalized),
            splitter_normalized: Splitter::new(normalized),
            remove_space: config.get("remove_space") == Some(&Value::Bool(true)),
            do_lowercase_and_remove_accent: or(config.get("do_lowercase_and_remove_accent"), false),
        })
    }

    /// The ids of `tokenizer.encode(text)`, special tokens included. An id the vocabulary cannot give
    /// (`undefined` in JS) is the `TypeError` making a tensor of it throws there.
    pub fn encode(&self, text: &str) -> Result<Vec<i64>> {
        self.encode_with(text, true)
    }
    /// The ids of `tokenizer.encode(text, { add_special_tokens })`.
    pub fn encode_with(&self, text: &str, add_special_tokens: bool) -> Result<Vec<i64>> {
        let ids = self.tokenize_helper(text, add_special_tokens).into_iter().map(|t| {
            let added = self.added_tokens.get(&*t).map(|a| a.id);
            added.or_else(|| self.token_to_id(&t)).or(self.model.unk_token_id).ok_or_else(|| Error::type_error("Cannot convert undefined to a BigInt"))
        });
        ids.collect()
    }
    /// `tokenizer.tokenize(text)`: the tokens alone, without special tokens.
    pub fn tokenize(&self, text: &str) -> Vec<Arc<str>> {
        self.tokenize_helper(text, false)
    }
    /// The id of a token, `None` when the vocabulary lacks it.
    pub fn token_to_id(&self, token: &str) -> Option<i64> {
        self.model.tokens_to_ids.get(token).copied()
    }

    fn tokenize_helper(&self, text: &str, add_special_tokens: bool) -> Vec<Token> {
        let tokens = self.encode_text(text);
        match &self.post_processor {
            Some(p) => p.post_process(tokens, add_special_tokens),
            None => tokens,
        }
    }

    fn encode_text(&self, text: &str) -> Vec<Token> {
        let mut out = Vec::new();
        for (section_index, section) in self.sections(&self.splitter_unnormalized, text).into_iter().enumerate() {
            if section.is_empty() {
                continue;
            }
            if self.added_tokens.contains_key(section) {
                out.push(section.into());
                continue;
            }
            let mut section = section.to_owned();
            if self.remove_space {
                let words: Vec<&str> = section.split(unicode::is_js_space).filter(|w| !w.is_empty()).collect();
                section = words.join(" ");
            }
            if self.do_lowercase_and_remove_accent {
                section = unicode::remove_marks(&section.to_lowercase());
            }
            if let Some(normalizer) = &self.normalizer {
                section = normalizer.normalize(&section);
            }
            for subsection in self.sections(&self.splitter_normalized, &section) {
                if subsection.is_empty() {
                    continue;
                }
                if self.added_tokens.contains_key(subsection) {
                    out.push(subsection.into());
                    continue;
                }
                let tokens = match &self.pre_tokenizer {
                    Some(p) => p.pre_tokenize(subsection, section_index),
                    None => vec![subsection.to_owned()],
                };
                out.extend(self.model.call(tokens));
            }
        }
        out
    }

    /// The text cut at the added tokens, which strip the whitespace beside them when they ask to.
    fn sections<'t>(&'t self, splitter: &'t Splitter, text: &'t str) -> Vec<&'t str> {
        let mut sections = splitter.split(text);
        for i in 0..sections.len() {
            let Some(added) = self.added_tokens.get(sections[i]) else { continue };
            if added.lstrip && i > 0 {
                sections[i - 1] = unicode::trim(sections[i - 1], false, true);
            }
            if added.rstrip && i + 1 < sections.len() {
                sections[i + 1] = unicode::trim(sections[i + 1], true, false);
            }
        }
        sections
    }
}

fn validate_object(value: &Value, name: &str, required: &[&str]) -> Result<()> {
    let Some(object) = value.as_object() else { return Err(Error::new(format!("{name} must be a valid object"))) };
    match required.iter().find(|key| !object.contains_key(**key)) {
        Some(key) => Err(Error::new(format!("{name} must contain a \"{key}\" property"))),
        None => Ok(()),
    }
}

/// The errors building the decoder throws; nothing decodes, so nothing is kept.
fn check_decoder(config: &Value) -> Result<()> {
    match text(config, "type") {
        _ if config.is_null() => Ok(()),
        Some("ByteLevel" | "WordPiece" | "Metaspace" | "BPEDecoder" | "CTC" | "Fuse" | "Strip" | "ByteFallback") => Ok(()),
        Some("Replace") => JsRegex::from_pattern(config.get("pattern").unwrap_or(&Value::Null), true).map(drop),
        Some("Sequence") => config.get("decoders").and_then(Value::as_array).into_iter().flatten().try_for_each(check_decoder),
        _ => Err(Error::new(format!("Unknown Decoder type: {}", string(config.get("type"))))),
    }
}

/// The package's `DictionarySplitter`: the text cut at the longest dictionary word at each place.
struct Splitter {
    /// By first char, longest first.
    words: HashMap<char, Vec<String>>,
}
impl Splitter {
    fn new(dictionary: Vec<String>) -> Self {
        let mut words: HashMap<char, Vec<String>> = HashMap::new();
        for word in dictionary {
            if let Some(c) = word.chars().next() {
                words.entry(c).or_default().push(word);
            }
        }
        words.values_mut().for_each(|w| w.sort_by_key(|w| std::cmp::Reverse(w.len())));
        Self { words }
    }
    fn split<'t>(&self, text: &'t str) -> Vec<&'t str> {
        let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
        while let Some(c) = text[i..].chars().next() {
            let found = self.words.get(&c).and_then(|w| w.iter().find(|w| text[i..].starts_with(w.as_str())));
            let Some(word) = found else {
                i += c.len_utf8();
                continue;
            };
            if i > start {
                out.push(&text[start..i]);
            }
            out.push(&text[i..i + word.len()]);
            i += word.len();
            start = i;
        }
        if start < text.len() {
            out.push(&text[start..]);
        }
        out
    }
}

#[cfg(test)]
#[path = "tokenizers_test.rs"]
mod tokenizers_test;
