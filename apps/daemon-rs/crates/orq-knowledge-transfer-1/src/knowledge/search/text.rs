//! Port of apps/daemon/src/knowledge/search/text.ts
//!
//! Text helpers shared by BM25, chunking and snippets. Deterministic and dependency-free. Offsets and lengths are UTF-16 units.
use super::vector_index::VectorEntryText;
use orq_api_5::api_pkg::KnowledgeEntryMeta;
use rt::{Regex, re};
use std::sync::LazyLock;

/// A chunk of an entry body, as character offsets into it.
pub use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorSpan as TextSpan;

/// Lowercase, accents folded, split on anything but letters and digits; stopwords and 1-letter words dropped; light plural folding.
pub fn tokenize(text: &str) -> Vec<String> {
    todo!()
}

/// Bumped whenever [`embedding_header`] or [`embedding_passage`] changes: part of the vector cache key, so cached vectors are recomputed.
pub const EMBEDDING_INPUT_VERSION: &str = "ctx-v2";

/// The most [`estimate_tokens`] an [`embedding_header`] takes: what e5's 512 leaves beside a chunk's [`CHUNK_TOKEN_BUDGET`] and the passage
/// overhead (two special tokens, "passage: ", the blank line: ~6), so header + prefix + chunk is never truncated.
pub const HEADER_TOKEN_BUDGET: f64 = 96.0;

/// [`estimate_tokens`] of a text: the sum over its whitespace-separated words.
pub fn estimate_text_tokens(text: &str) -> f64 {
    todo!()
}

/// What [`embedding_header`] reads of an entry. A `&KnowledgeEntryMeta` or a `&VectorEntryText` converts into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingHeaderFields<'a> {
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub handle: Option<&'a str>,
    pub kind: &'a str,
}
impl<'a> From<&'a KnowledgeEntryMeta> for EmbeddingHeaderFields<'a> {
    fn from(meta: &'a KnowledgeEntryMeta) -> Self {
        Self { title: &meta.title, author: meta.author.as_deref(), handle: meta.handle.as_deref(), kind: &meta.kind }
    }
}
impl<'a> From<&'a VectorEntryText> for EmbeddingHeaderFields<'a> {
    fn from(entry: &'a VectorEntryText) -> Self {
        Self { title: &entry.title, author: entry.author.as_deref(), handle: entry.handle.as_deref(), kind: &entry.kind }
    }
}

/// The context line embedded with every chunk of an entry (retrieval spec, "Contextual chunks"): title, author and handle, kind, so a chunk
/// deep in a long article still carries what the article is. Collections are left out on purpose: relabelling never re-embeds. Capped at
/// [`HEADER_TOKEN_BUDGET`] estimated tokens: a long byline and kind are cut first to a share of it, then the title to what is left.
pub fn embedding_header<'a>(meta: impl Into<EmbeddingHeaderFields<'a>>) -> String {
    todo!()
}

/// One chunk as it is embedded: the entry's [`embedding_header`], a blank line, the chunk text.
pub fn embedding_passage(header: &str, chunk: &str) -> String {
    if header.is_empty() { chunk.to_owned() } else { format!("{header}\n\n{chunk}") }
}

/// Bumped whenever [`chunk_body`] changes, so cached vectors are recomputed.
pub const CHUNKER_VERSION: &str = "words-180-40-cost410-v2";
/// The token budget of a chunk's text, by [`estimate_tokens`]: e5's 512 less its two special tokens, the "passage: " prefix and the blank
/// line (~6), and [`HEADER_TOKEN_BUDGET`] for the entry's [`embedding_header`], so header + prefix + chunk stays within 512.
pub const CHUNK_TOKEN_BUDGET: f64 = 410.0;

/// An upper estimate of how many multilingual-e5-small (XLM-R SentencePiece) tokens `word` takes, from its characters alone. Measured on
/// the pinned tokenizer: English and Spanish prose ~0.25 tokens a character, Cyrillic/Arabic/Devanagari ~0.3, code and URLs ~0.45, JSON
/// ~0.55, base64 and hex up to ~0.66, Chinese/Japanese/Korean ~0.55–0.75, mathematical symbols ~1. So: a plain word of a well-covered script
/// costs half a token plus a quarter (Latin) or 0.4 a letter; any other word one token plus 0.7 a letter or digit and 1 for anything else
/// (CJK, punctuation, symbols, emoji, rarer scripts). On the samples measured it never underestimates: prose by ~1.3–1.6×, dense text (hex,
/// base64, emoji, symbols) by ~1.0–1.2×.
pub fn estimate_tokens(word: &str) -> f64 {
    todo!()
}

/// Overlapping word windows over the body (one span for a short body): at most 180 words (40 shared with the next window) and at most
/// [`CHUNK_TOKEN_BUDGET`] estimated tokens, so token-dense text (code, JSON, URLs, non-Latin scripts) gets shorter windows instead of being
/// truncated by the model; a run without spaces longer than a window is cut inside. The spans cover every non-space character of the body.
pub fn chunk_body(body: &str) -> Vec<TextSpan> {
    todo!()
}

/// A duration as a text states one: "48 hours", "1–2 days", "3-5 days", "15-30 min", "7-day".
pub static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    re!(r"\b\d+(?:[.,]\d+)?(?:\s*[-–]\s*\d+(?:[.,]\d+)?)?[\s-]*(?:hrs?|hours?|days?|weeks?|wks?|mins?|minutes?|months?)\b", "i").clone()
});
/// A number as a text states one, in figures or as a small number word ("5 tiktok accounts", "2–3 accounts", "two accounts").
pub static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| re!(r"\b\d+(?:[.,]\d+)?\b|\b(?:two|three|four|five|six|seven|eight|nine|ten|twice|dozen)\b", "i").clone());

rt::string_enum! {
    /// What a query asks for beside its words. TS's `null` (neither) is an absent `Option`.
    pub enum AnswerShape {
        /// "how long …"
        Duration = "duration",
        /// "how many …"
        Count = "count",
    }
}

/// How well a passage answers a query: how many of its terms it holds (a term is a group of alternatives: its forms and synonyms, counted
/// once; TS's lone string is a group of one), plus 2 for a stated duration when the query asks how long, or 0.5 for a stated number beside a
/// term it holds when the query asks how many.
pub fn passage_score(text: &str, groups: &[Vec<String>], shape: Option<AnswerShape>) -> f64 {
    todo!()
}

/// One or two lines from `body` (inside `span` when given): the passage that answers the query best ([`passage_score`]), followed by the next
/// one while it fits; the span's opening otherwise.
pub fn best_snippet(body: &str, query_terms: &[Vec<String>], span: Option<TextSpan>, shape: Option<AnswerShape>) -> String {
    todo!()
}
