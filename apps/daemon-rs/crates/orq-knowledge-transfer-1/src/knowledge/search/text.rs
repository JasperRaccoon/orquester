//! Port of apps/daemon/src/knowledge/search/text.ts
//!
//! Text helpers shared by BM25, chunking and snippets. Deterministic. Offsets and lengths are UTF-16 units.
use super::vector_index::VectorEntryText;
use orq_knowledge_linking_1::knowledge::store::validate::head_units;
pub use rt::str16::one_line;
use rt::json::{self, Value};
use rt::{Regex, re, str16};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

// English and Spanish function words (the saved material mixes both).
static STOPWORDS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    concat!(
        "a an and are as at be been but by can could did do does for from had has have he her his how i if in into is it its ",
        "just me more most my no not of on or our out so than that the their them then there these they this those to too ",
        "up us was we were what when where which who why will with would you your ",
        "al como con de del el en es esta este la las lo los mas me mi muy no o para pero por que se sin su sus te tu un una ",
        "uno y ya"
    )
    .split(' ')
    .collect()
});

/// A concept's type and name without case, accents or punctuation: finds a concept again when its id changed.
pub fn concept_name_key(r#type: &str, name: &str) -> String {
    let plain = re!(r"\p{M}", "gu").replace(&str16::nfkd(name), "").to_lowercase();
    format!("{type}\0{}", str16::trim(&re!(r"[^\p{L}\p{N}]+", "gu").replace(&plain, " ")))
}

/// The text of a myKG node's attribute, plain or `{value, confidence}`; `None` when it has none (myKG writes nulls for unknown attributes).
pub fn attribute_text(raw: &Value) -> Option<String> {
    fn plain_text(value: &Value) -> Option<String> {
        match value {
            Value::Null | Value::Object(_) => None,
            Value::String(text) => json::non_empty(Some(str16::trim(text))).map(str::to_owned),
            Value::Number(_) | Value::Bool(_) => Some(json::string(value)),
            Value::Array(values) => {
                let parts: Vec<String> = values.iter().filter_map(plain_text).collect();
                (!parts.is_empty()).then(|| parts.join(", "))
            }
        }
    }
    plain_text(raw.as_object().and_then(|raw| raw.get("value")).unwrap_or(raw))
}

/// A chunk of an entry body, as character offsets into it.
pub use orq_knowledge_linking_1::knowledge::ports::KnowledgeVectorSpan as TextSpan;

/// Lowercase, accents folded, split on anything but letters and digits; stopwords and 1-letter words dropped; light plural folding.
pub fn tokenize(text: &str) -> Vec<String> {
    let folded: String = str16::nfkd(text).chars().filter(|c| !is(*c, MARK)).collect();
    let folded = folded.to_lowercase();
    let mut out = Vec::new();
    for word in folded.split(|c| !is(c, LETTER | NUMERIC)).filter(|word| !word.is_empty()) {
        if str16::len(word) < 2 && !word.bytes().any(|byte| byte.is_ascii_digit()) {
            continue;
        }
        if STOPWORDS.contains(word) {
            continue;
        }
        out.push(stem(word));
    }
    out
}

/// Lower case, without the accents of Latin, Greek and Cyrillic letters. The marks that spell other scripts (a vowel sign, a voiced kana) stay: without
/// them two names would read the same.
pub fn fold_accents(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let accent = |c: &char| matches!(c, '\u{300}'..='\u{36f}' | '\u{fe00}'..='\u{fe0f}' | '\u{20d0}'..='\u{20f0}');
    str16::nfkd(text).chars().filter(|c| !accent(c)).collect::<String>().to_lowercase()
}

/// The words of a [folded](fold_accents) text: runs of letters and digits of any script, with their marks. Latin letters and digits are words apart from
/// another script's letters beside them ("tiktok" in "次にtiktokで").
pub fn script_words(folded: &str) -> impl Iterator<Item = &str> {
    let mut rest = folded;
    std::iter::from_fn(move || {
        let start = rest.find(|c| is(c, LETTER | NUMERIC))?;
        let latin = rest[start..].starts_with(|c| is(c, LATIN | NUMERIC));
        let same = |c| is(c, MARK) || (is(c, LETTER | NUMERIC) && is(c, LATIN | NUMERIC) == latin);
        let end = rest[start..].find(|c| !same(c)).map_or(rest.len(), |length| start + length);
        let word = &rest[start..end];
        rest = &rest[end..];
        Some(word)
    })
}

pub fn is_spaceless(word: &str) -> bool {
    word.chars().any(|c| is(c, SPACELESS))
}

/// Whether a word is too short to say what a name is about: under 3 letters, under 2 in a script without spaces ("広告").
pub fn is_short_word(word: &str) -> bool {
    str16::len(word) < if is_spaceless(word) { 2 } else { 3 }
}

fn stem(word: &str) -> String {
    let length = str16::len(word);
    if length > 4
        && let Some(base) = word.strip_suffix("ies")
    {
        return format!("{base}y");
    }
    if length > 3
        && let Some(base) = word.strip_suffix('s')
        && !word.ends_with("ss")
        && !word.ends_with("us")
        && !word.ends_with("is")
    {
        return base.to_owned();
    }
    word.to_owned()
}

// What the character classes of TS's regexes say of a character, as bits.

/// `\p{L}`
const LETTER: u16 = 1;
/// `\p{M}`
const MARK: u16 = 1 << 1;
/// `\p{N}`
const NUMERIC: u16 = 1 << 2;
/// `\p{Ll}`
const LOWER: u16 = 1 << 3;
/// `\p{Lu}`
const UPPER: u16 = 1 << 4;
/// Letters of scripts that write no spaces between words.
const SPACELESS: u16 = 1 << 8;
/// Han, Hiragana, Katakana and Hangul.
const CJK: u16 = 1 << 5;
const LATIN: u16 = 1 << 6;
/// Letters of scripts whose words XLM-R's vocabulary covers well (measured: ≤ 0.3 tokens a character in prose).
const WELL_COVERED: u16 = 1 << 7;

thread_local!(static CLASSES: RefCell<HashMap<char, u16>> = RefCell::default());

/// Each character is asked of the regexes once: chunking looks at every character of every entry.
fn classes(c: char) -> u16 {
    if c.is_ascii() {
        return match c {
            'a'..='z' => LETTER | LOWER | LATIN,
            'A'..='Z' => LETTER | UPPER | LATIN,
            '0'..='9' => NUMERIC,
            _ => 0,
        };
    }
    if let Some(known) = CLASSES.with_borrow(|known| known.get(&c).copied()) {
        return known;
    }
    let mut buffer = [0; 4];
    let text: &str = c.encode_utf8(&mut buffer);
    let tests = [
        (LETTER, re!(r"\p{L}", "u").test(text)),
        (MARK, re!(r"\p{M}", "u").test(text)),
        (NUMERIC, re!(r"\p{N}", "u").test(text)),
        (LOWER, re!(r"\p{Ll}", "u").test(text)),
        (UPPER, re!(r"\p{Lu}", "u").test(text)),
        (CJK, re!(r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]", "u").test(text)),
        (
            SPACELESS,
            re!(
                r"[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Thai}\p{Script=Lao}\p{Script=Khmer}\p{Script=Myanmar}]",
                "u"
            )
            .test(text),
        ),
        (LATIN, re!(r"\p{Script=Latin}", "u").test(text)),
        (WELL_COVERED, re!(r"[\p{Script=Cyrillic}\p{Script=Greek}\p{Script=Arabic}\p{Script=Hebrew}\p{Script=Devanagari}]", "u").test(text)),
    ];
    let found = tests.iter().filter(|(_, held)| *held).fold(0, |bits, (bit, _)| bits | bit);
    CLASSES.with_borrow_mut(|known| known.insert(c, found));
    found
}

fn is(c: char, any: u16) -> bool {
    classes(c) & any != 0
}

/// `text.matchAll(/\S+/g)`: each word with its byte offset.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let start = at + text[at..].find(|c| !str16::is_whitespace(c))?;
        let end = text[start..].find(str16::is_whitespace).map_or(text.len(), |length| start + length);
        at = end;
        Some((start, &text[start..end]))
    })
}

/// Bumped whenever [`embedding_header`] or [`embedding_passage`] changes: part of the vector cache key, so cached vectors are recomputed.
pub const EMBEDDING_INPUT_VERSION: &str = "ctx-v2";

/// The most [`estimate_tokens`] an [`embedding_header`] takes: what e5's 512 leaves beside a chunk's [`CHUNK_TOKEN_BUDGET`] and the passage
/// overhead (two special tokens, "passage: ", the blank line: ~6), so header + prefix + chunk is never truncated.
pub const HEADER_TOKEN_BUDGET: f64 = 96.0;
/// A header's byline ("by" author @handle) and kind are cut to these first; the title takes the rest.
const HEADER_WHO_TOKENS: f64 = 24.0;
const HEADER_KIND_TOKENS: f64 = 8.0;
const HEADER_SEPARATOR: &str = " · ";

/// [`estimate_tokens`] of a text: the sum over its whitespace-separated words.
pub fn estimate_text_tokens(text: &str) -> f64 {
    let mut tokens = 0.0;
    for (_, word) in words(text) {
        tokens += estimate_tokens(word);
    }
    tokens
}

/// The longest start of `text`, cut on a word or code point boundary, whose estimate is within `budget`.
fn cap_tokens(text: &str, budget: f64) -> &str {
    if estimate_text_tokens(text) <= budget {
        return text;
    }
    let mut used = 0.0;
    let mut end = 0;
    for (start, word) in words(text) {
        let cost = estimate_tokens(word);
        if used + cost <= budget {
            used += cost;
            end = start + word.len();
            continue;
        }
        // Cut inside the word: its longest start that fits what is left (every character costs at least a quarter token, so no more than 4
        // a token are tried).
        let tried = ((budget - used) * 4.0).ceil().max(0.0) as usize;
        let mut prefix = 0;
        for (at, char) in word.char_indices().take(tried) {
            let longer = at + char.len_utf8();
            if used + estimate_tokens(&word[..longer]) > budget {
                break;
            }
            prefix = longer;
        }
        if prefix > 0 {
            end = start + prefix;
        }
        break;
    }
    str16::trim_end(&text[..end])
}

/// What [`embedding_header`] reads of an entry. A `&VectorEntryText` converts into it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EmbeddingHeaderFields<'a> {
    pub title: &'a str,
    pub author: Option<&'a str>,
    pub handle: Option<&'a str>,
    pub kind: &'a str,
}
impl<'a> From<&'a VectorEntryText> for EmbeddingHeaderFields<'a> {
    fn from(entry: &'a VectorEntryText) -> Self {
        Self { title: &entry.title, author: entry.author.as_deref(), handle: entry.handle.as_deref(), kind: &entry.kind }
    }
}

/// The context line embedded with every chunk of an entry: title, author and handle, kind, so a chunk
/// deep in a long article still carries what the article is. Collections are left out on purpose: relabelling never re-embeds. Capped at
/// [`HEADER_TOKEN_BUDGET`] estimated tokens: a long byline and kind are cut first to a share of it, then the title to what is left.
pub fn embedding_header<'a>(meta: impl Into<EmbeddingHeaderFields<'a>>) -> String {
    let meta = meta.into();
    let handle = match meta.handle {
        None | Some("") => String::new(),
        Some(handle) => format!("@{}", str16::trim(handle).trim_start_matches('@')),
    };
    let author = meta.author.map(one_line).unwrap_or_default();
    let who = [author, handle].into_iter().filter(|part| !part.is_empty() && part != "@").collect::<Vec<_>>().join(" ");
    let who = cap_tokens(&who, HEADER_WHO_TOKENS);
    let kind = one_line(meta.kind);
    let by = if who.is_empty() { String::new() } else { format!("by {who}") };
    let rest: Vec<&str> = [by.as_str(), cap_tokens(&kind, HEADER_KIND_TOKENS)].into_iter().filter(|part| !part.is_empty()).collect();
    let rest_tokens = if rest.is_empty() { 0.0 } else { estimate_text_tokens(&format!("{HEADER_SEPARATOR}{}", rest.join(HEADER_SEPARATOR))) };
    let title = one_line(meta.title);
    let title = cap_tokens(&title, HEADER_TOKEN_BUDGET - rest_tokens);
    [title].into_iter().chain(rest).filter(|part| !part.is_empty()).collect::<Vec<_>>().join(HEADER_SEPARATOR)
}

/// One chunk as it is embedded: the entry's [`embedding_header`], a blank line, the chunk text.
pub fn embedding_passage(header: &str, chunk: &str) -> String {
    if header.is_empty() { chunk.to_owned() } else { format!("{header}\n\n{chunk}") }
}

/// Bumped whenever [`chunk_body`] changes, so cached vectors are recomputed.
pub const CHUNKER_VERSION: &str = "words-180-40-cost410-v2";
/// ~250 multilingual-e5-small tokens of English or Spanish prose.
const CHUNK_WORDS: usize = 180;
const CHUNK_OVERLAP: usize = 40;
/// The token budget of a chunk's text, by [`estimate_tokens`]: e5's 512 less its two special tokens, the "passage: " prefix and the blank
/// line (~6), and [`HEADER_TOKEN_BUDGET`] for the entry's [`embedding_header`], so header + prefix + chunk stays within 512.
pub const CHUNK_TOKEN_BUDGET: f64 = 410.0;
/// The overlap's share of the budget (as 40 of 180 words): `Math.floor((410 * 40) / 180)`.
const CHUNK_OVERLAP_BUDGET: f64 = 91.0;
/// A "word" estimated past this (a CJK sentence, minified JSON, a data URL) is cut into pieces of at most this.
const PIECE_BUDGET: f64 = 48.0;

/// A plain word: optional opening punctuation, letters (with marks, inner hyphens or apostrophes), optional closing punctuation. Its three
/// parts; `None` for any other word. TS:
/// `/^([(["'«“¿¡]*)([\p{L}\p{M}][\p{L}\p{M}'’-]*)([.,;:!?)\]"'»”…]*)$/u` (the greedy match is the only one).
fn plain_word(word: &str) -> Option<(&str, &str, &str)> {
    let letters = word.trim_start_matches(['(', '[', '"', '\'', '«', '“', '¿', '¡']);
    let opening = &word[..word.len() - letters.len()];
    if !letters.starts_with(|c| is(c, LETTER | MARK)) {
        return None;
    }
    let end = letters.find(|c| !(is(c, LETTER | MARK) || matches!(c, '\'' | '’' | '-'))).unwrap_or(letters.len());
    let (letters, closing) = letters.split_at(end);
    let closes = closing.chars().all(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '"' | '\'' | '»' | '”' | '…'));
    closes.then_some((opening, letters, closing))
}

/// `/\p{Ll}\p{Lu}/u.test(letters)`
fn has_inner_capital(letters: &str) -> bool {
    letters.chars().zip(letters.chars().skip(1)).any(|(a, b)| is(a, LOWER) && is(b, UPPER))
}

/// An upper estimate of how many multilingual-e5-small (XLM-R SentencePiece) tokens `word` takes, from its characters alone. Measured on
/// the pinned tokenizer: English and Spanish prose ~0.25 tokens a character, Cyrillic/Arabic/Devanagari ~0.3, code and URLs ~0.45, JSON
/// ~0.55, base64 and hex up to ~0.66, Chinese/Japanese/Korean ~0.55–0.75, mathematical symbols ~1. So: a plain word of a well-covered script
/// costs half a token plus a quarter (Latin) or 0.4 a letter; any other word one token plus 0.7 a letter or digit and 1 for anything else
/// (CJK, punctuation, symbols, emoji, rarer scripts). On the samples measured it never underestimates: prose by ~1.3–1.6×, dense text (hex,
/// base64, emoji, symbols) by ~1.0–1.2×.
pub fn estimate_tokens(word: &str) -> f64 {
    if let Some((opening, letters, closing)) = plain_word(word)
        && !has_inner_capital(letters)
        && !letters.chars().any(|c| is(c, CJK))
    {
        let mut cost = 0.5 + opening.chars().count() as f64 + closing.chars().count() as f64;
        let mut count = 0;
        let mut common = true;
        for char in letters.chars() {
            count += 1;
            if matches!(char, '\'' | '’' | '-') || is(char, MARK | LATIN) {
                cost += 0.25;
            } else if is(char, WELL_COVERED) {
                cost += 0.4;
            } else {
                cost += 1.0;
                common = false;
            }
        }
        // Long or rare-script words, and Latin "words" with too few vowels to be words (ids, hashes, keyboard mashing: XLM-R spells them
        // out), fall through to the dense estimate.
        if count <= 24 && common && !consonant_run(letters) {
            return cost;
        }
    }
    let mut cost = 1.0;
    for char in word.chars() {
        cost += dense_char_cost(char);
    }
    cost
}

/// A Latin word of 4+ letters under 25% vowels ("xkcd", "tlrmnbvc"; few real words, "strengths").
fn consonant_run(letters: &str) -> bool {
    let bare: String = str16::nfd(letters).chars().filter(|c| !is(*c, MARK)).collect();
    let latin: Vec<char> = bare.to_lowercase().chars().filter(char::is_ascii_lowercase).collect();
    if latin.len() < 4 {
        return false;
    }
    let vowels = latin.iter().filter(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')).count();
    (vowels as f64) < latin.len() as f64 * 0.25
}

/// One character of a dense word (see [`estimate_tokens`]).
fn dense_char_cost(char: char) -> f64 {
    let found = classes(char);
    if found & CJK != 0 {
        return 1.0;
    }
    if found & MARK != 0 {
        return 0.3;
    }
    if found & NUMERIC != 0 || (found & LETTER != 0 && found & (LATIN | WELL_COVERED) != 0) {
        return 0.7;
    }
    1.0
}

#[derive(Clone, Copy)]
struct Unit {
    start: usize,
    end: usize,
    cost: f64,
}

/// The body's words with their estimated tokens; a word past [`PIECE_BUDGET`] cut into pieces that fit it.
fn chunk_units(body: &str) -> Vec<Unit> {
    let mut units = Vec::new();
    // Where the last word ended, in bytes and in UTF-16 units.
    let (mut byte, mut unit) = (0, 0);
    for (at, word) in words(body) {
        let start = unit + str16::len(&body[byte..at]);
        let length = str16::len(word);
        (byte, unit) = (at + word.len(), start + length);
        let cost = estimate_tokens(word);
        if cost <= PIECE_BUDGET {
            units.push(Unit { start, end: start + length, cost });
            continue;
        }
        // Cut at code point boundaries; each piece costs as a dense word of its own (never less than its own estimate).
        let mut piece_start = 0;
        let mut piece_cost = 1.0;
        let mut offset = 0;
        for char in word.chars() {
            let char_cost = dense_char_cost(char);
            if offset > piece_start && piece_cost + char_cost > PIECE_BUDGET {
                units.push(Unit { start: start + piece_start, end: start + offset, cost: piece_cost });
                piece_start = offset;
                piece_cost = 1.0;
            }
            piece_cost += char_cost;
            offset += char.len_utf16();
        }
        units.push(Unit { start: start + piece_start, end: start + length, cost: piece_cost });
    }
    units
}

/// Overlapping word windows over the body (one span for a short body): at most 180 words (40 shared with the next window) and at most
/// [`CHUNK_TOKEN_BUDGET`] estimated tokens, so token-dense text (code, JSON, URLs, non-Latin scripts) gets shorter windows instead of being
/// truncated by the model; a run without spaces longer than a window is cut inside. The spans cover every non-space character of the body.
pub fn chunk_body(body: &str) -> Vec<TextSpan> {
    let units = chunk_units(body);
    let mut total = 0.0;
    for unit in &units {
        total += unit.cost;
    }
    if units.len() <= CHUNK_WORDS && total <= CHUNK_TOKEN_BUDGET {
        return vec![TextSpan { start: 0, end: str16::len(body) }];
    }
    let mut spans = Vec::new();
    let mut first = 0;
    loop {
        let mut last = first;
        let mut cost = units[first].cost;
        while last + 1 < units.len() && last + 1 - first < CHUNK_WORDS && cost + units[last + 1].cost <= CHUNK_TOKEN_BUDGET {
            last += 1;
            cost += units[last].cost;
        }
        spans.push(TextSpan { start: units[first].start, end: units[last].end });
        if last == units.len() - 1 {
            break;
        }
        // The next window starts up to 40 units (and the overlap's share of the budget) back.
        let mut next = last + 1;
        let mut overlap = 0.0;
        while next - 1 > first && last + 1 - (next - 1) <= CHUNK_OVERLAP && overlap + units[next - 1].cost <= CHUNK_OVERLAP_BUDGET {
            next -= 1;
            overlap += units[next].cost;
        }
        first = next;
    }
    spans
}

const SNIPPET_MAX: usize = 240;

fn cut(text: String) -> String {
    let max = SNIPPET_MAX;
    if str16::len(&text) <= max {
        return text;
    }
    let slice = head_units(&text, max - 1);
    let kept = match str16::last_index_of(&slice, " ") {
        Some(space) if space as f64 > max as f64 * 0.6 => str16::slice(&slice, 0, space as i64),
        _ => slice.clone(),
    };
    format!("{}…", str16::trim_end(&kept))
}

/// Sentence-ish pieces: lines, then sentence ends.
fn passages(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in re!(r"\n+").split(text) {
        for piece in re!(r"(?<=[.!?])\s+(?=\S)").split(line) {
            let clean = one_line(piece);
            if !clean.is_empty() {
                out.push(clean);
            }
        }
    }
    out
}

/// A duration as a text states one: "48 hours", "1–2 days", "3-5 days", "15-30 min", "7-day".
pub static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    re!(r"\b\d+(?:[.,]\d+)?(?:\s*[-–]\s*\d+(?:[.,]\d+)?)?[\s-]*(?:hrs?|hours?|days?|weeks?|wks?|mins?|minutes?|months?)\b", "i").clone()
});
/// A number as a text states one, in figures or as a small number word ("5 tiktok accounts", "2–3 accounts", "two accounts").
pub static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| re!(r"\b\d+(?:[.,]\d+)?\b|\b(?:two|three|four|five|six|seven|eight|nine|ten|twice|dozen)\b", "i").clone());

/// What a stated duration counts for, in query words, when the query asks how long: it is the answer.
const DURATION_WEIGHT: f64 = 2.0;
/// What a stated number counts for, in query words, beside at least one of them, when the query asks how many: half a word, so a passage
/// holding more of the query's nouns still wins ("a new device for each US number/TikTok account" over "scroll TikTok at least 10min every
/// day").
const NUMBER_WEIGHT: f64 = 0.5;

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
/// once), plus 2 for a stated duration when the query asks how long, or 0.5 for a stated number beside a
/// term it holds when the query asks how many.
pub fn passage_score(text: &str, groups: &[Vec<String>], shape: Option<AnswerShape>) -> f64 {
    let tokens: HashSet<String> = tokenize(text).into_iter().collect();
    let held = groups.iter().filter(|group| group.iter().any(|term| tokens.contains(term))).count() as f64;
    if shape == Some(AnswerShape::Duration) && DURATION.test(text) {
        return held + DURATION_WEIGHT;
    }
    if shape == Some(AnswerShape::Count) && held > 0.0 && NUMBER.test(text) {
        return held + NUMBER_WEIGHT;
    }
    held
}

/// One or two lines from `body` (inside `span` when given): the passage that answers the query best ([`passage_score`]), followed by the next
/// one while it fits; the span's opening otherwise.
pub fn best_snippet(body: &str, query_terms: &[Vec<String>], span: Option<TextSpan>, shape: Option<AnswerShape>) -> String {
    let region = span.map_or(body.into(), |span| str16::slice(body, span.start as i64, span.end as i64));
    let pieces = passages(&region);
    let mut best = 0;
    let mut best_score = 0.0;
    if !query_terms.is_empty() || shape == Some(AnswerShape::Duration) {
        for (index, piece) in pieces.iter().enumerate() {
            let seen = passage_score(piece, query_terms, shape);
            if seen > best_score {
                best_score = seen;
                best = index;
            }
        }
    }
    let Some(found) = pieces.get(best) else { return String::new() };
    match pieces.get(best + 1) {
        Some(next) if str16::len(found) + 1 + str16::len(next) <= SNIPPET_MAX => cut(format!("{found} {next}")),
        _ => cut(found.clone()),
    }
}

#[cfg(test)]
#[path = "text_chunk_test.rs"]
mod text_chunk_test;
