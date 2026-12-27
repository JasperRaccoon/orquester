//! The tokenizer models: `WordPiece`, `Unigram`, `BPE` and the vocabulary-only `Legacy`.
use super::js::{array_of, or, property_of_undefined, string};
use rt_core::{Error, Result};
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;

pub type Token = Arc<str>;

enum Kind {
    WordPiece { prefix: String, max_input_chars_per_word: f64 },
    Unigram(Unigram),
    Bpe(Bpe),
    Legacy,
}

/// The package's `TokenizerModel`.
pub struct Model {
    kind: Kind,
    pub tokens_to_ids: HashMap<Token, i64>,
    ids_to_tokens: HashMap<i64, Token>,
    pub unk_token_id: Option<i64>,
    unk_token: Option<Token>,
    fuse_unk: bool,
}

impl Model {
    /// `create_tokenizer_model(model, config)`.
    pub fn new(model: &Value, config: &Value) -> Result<Self> {
        let Some(fields) = model.as_object() else { return Err(property_of_undefined("type")) };
        match fields.get("type").and_then(Value::as_str) {
            Some("WordPiece") => Self::word_piece(fields),
            Some("Unigram") => Self::unigram(fields),
            Some("BPE") => Self::bpe(fields),
            _ => match fields.get("vocab") {
                Some(Value::Array(_)) => Self::unigram(fields),
                Some(Value::Object(_)) if fields.contains_key("continuing_subword_prefix") && fields.contains_key("unk_token") => {
                    if fields.contains_key("merges") { Self::bpe(fields) } else { Self::word_piece(fields) }
                }
                Some(Value::Object(vocab)) => {
                    let vocab = match config.get("target_lang").and_then(Value::as_str).filter(|l| !l.is_empty()) {
                        Some(lang) => vocab.get(lang).and_then(Value::as_object).ok_or_else(|| Error::type_error("Cannot convert undefined or null to object"))?,
                        None => vocab,
                    };
                    let mut m = Self::with_vocab(Kind::Legacy, fields, vocab);
                    m.set_unk(config.get("unk_token"));
                    Ok(m)
                }
                _ => Err(Error::new(format!("Unknown TokenizerModel type: {}", string(fields.get("type"))))),
            },
        }
    }

    fn with_vocab(kind: Kind, fields: &Map<String, Value>, vocab: &Map<String, Value>) -> Self {
        let mut m = Self {
            kind,
            tokens_to_ids: HashMap::with_capacity(vocab.len()),
            ids_to_tokens: HashMap::with_capacity(vocab.len()),
            unk_token_id: None,
            unk_token: None,
            fuse_unk: or(fields.get("fuse_unk"), false),
        };
        for (token, id) in vocab {
            if let Some(id) = id.as_i64() {
                m.add(token, id);
            }
        }
        m
    }
    fn set_unk(&mut self, token: Option<&Value>) {
        self.unk_token = token.and_then(Value::as_str).map(Token::from);
        self.unk_token_id = self.unk_token.as_deref().and_then(|t| self.tokens_to_ids.get(t)).copied();
    }
    /// Adds (or renames) a vocabulary entry, as the constructor does for every added token.
    pub fn add(&mut self, token: &str, id: i64) {
        let token = Token::from(token);
        self.tokens_to_ids.insert(token.clone(), id);
        self.ids_to_tokens.insert(id, token);
    }
    pub fn id_to_token(&self, id: i64) -> Option<&str> {
        self.ids_to_tokens.get(&id).map(|t| &**t)
    }

    fn vocab_of(fields: &Map<String, Value>) -> Result<&Map<String, Value>> {
        fields.get("vocab").and_then(Value::as_object).ok_or_else(|| Error::type_error("Cannot convert undefined or null to object"))
    }

    fn word_piece(fields: &Map<String, Value>) -> Result<Self> {
        let kind = Kind::WordPiece {
            // `prefix + substr` with a missing prefix reads "undefined…" in JS, which never matches.
            prefix: string(fields.get("continuing_subword_prefix")),
            max_input_chars_per_word: fields.get("max_input_chars_per_word").and_then(Value::as_f64).unwrap_or(100.0),
        };
        let mut m = Self::with_vocab(kind, fields, Self::vocab_of(fields)?);
        m.set_unk(fields.get("unk_token"));
        Ok(m)
    }

    fn unigram(fields: &Map<String, Value>) -> Result<Self> {
        let vocab = array_of(fields.get("vocab"), "config.vocab")?;
        let mut m = Self::with_vocab(Kind::Legacy, fields, &Map::new());
        let mut scores = Vec::with_capacity(vocab.len());
        for (i, entry) in vocab.iter().enumerate() {
            let token = entry.get(0).and_then(Value::as_str).ok_or_else(|| Error::type_error("config.vocab entries must be [token, score]"))?;
            m.add(token, i as i64);
            scores.push(entry.get(1).and_then(Value::as_f64).unwrap_or(f64::NAN));
        }
        let Some(min_score) = scores.iter().copied().reduce(|min, s| if s < min { s } else { min }) else {
            return Err(Error::new("Array must not be empty"));
        };
        let unk_score = min_score - 10.0;
        m.unk_token_id = fields.get("unk_id").and_then(Value::as_i64);
        if let Some(score) = m.unk_token_id.and_then(|i| scores.get_mut(usize::try_from(i).ok()?)) {
            *score = unk_score;
        }
        m.unk_token = m.unk_token_id.and_then(|i| m.ids_to_tokens.get(&i)).cloned();
        m.fuse_unk = true;
        // The last of a repeated token wins, as in the JS map.
        let mut sorted: Vec<(Token, f64)> = m.tokens_to_ids.iter().filter(|(t, _)| !t.is_empty()).map(|(t, i)| (t.clone(), scores[*i as usize])).collect();
        sorted.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        m.kind = Kind::Unigram(Unigram::new(sorted, unk_score));
        Ok(m)
    }

    fn bpe(fields: &Map<String, Value>) -> Result<Self> {
        let vocab = Self::vocab_of(fields)?;
        let merges = fields.get("merges").and_then(Value::as_array).ok_or_else(|| property_of_undefined("0"))?;
        let mut ranks = HashMap::with_capacity(merges.len());
        for (rank, merge) in merges.iter().enumerate() {
            let pair = match merge {
                Value::String(s) => {
                    let mut parts = s.split(' ');
                    parts.next().zip(parts.next())
                }
                _ => merge.get(0).and_then(Value::as_str).zip(merge.get(1).and_then(Value::as_str)),
            };
            if let Some((a, b)) = pair {
                ranks.insert((Token::from(a), Token::from(b)), rank);
            }
        }
        let text = |key: &str| fields.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        let kind = Kind::Bpe(Bpe {
            ranks,
            end_of_word_suffix: text("end_of_word_suffix"),
            continuing_subword_suffix: text("continuing_subword_suffix"),
            byte_fallback: or(fields.get("byte_fallback"), false),
            ignore_merges: or(fields.get("ignore_merges"), false),
        });
        let mut m = Self::with_vocab(kind, fields, vocab);
        m.set_unk(fields.get("unk_token"));
        Ok(m)
    }

    /// `model(tokens)`: the pre-tokens cut into vocabulary tokens.
    pub fn call(&self, tokens: Vec<String>) -> Vec<Token> {
        let mut out = Vec::new();
        for token in tokens {
            match &self.kind {
                Kind::WordPiece { prefix, max_input_chars_per_word } => self.encode_word_piece(&token, prefix, *max_input_chars_per_word, &mut out),
                Kind::Unigram(u) => u.encode(&token, &mut out),
                Kind::Bpe(b) => self.encode_bpe(b, token, &mut out),
                Kind::Legacy => out.push(token.into()),
            }
        }
        if self.fuse_unk { self.fuse(out) } else { out }
    }

    /// `fuse_unk`: a run of unknown tokens becomes one.
    fn fuse(&self, tokens: Vec<Token>) -> Vec<Token> {
        let known = |t: &str| self.tokens_to_ids.get(t).copied();
        let mut fused: Vec<Token> = Vec::with_capacity(tokens.len());
        let mut after_unknown = false;
        for token in tokens {
            let unknown = known(&token).or(self.unk_token_id) == self.unk_token_id;
            match fused.last_mut().filter(|_| unknown && after_unknown) {
                Some(last) => {
                    if known(last) != self.unk_token_id {
                        *last = format!("{last}{token}").into();
                    }
                }
                None => fused.push(token),
            }
            after_unknown = unknown;
        }
        fused
    }

    fn push_unk(&self, out: &mut Vec<Token>) {
        out.push(self.unk_token.clone().unwrap_or_else(|| "undefined".into()));
    }

    fn encode_word_piece(&self, token: &str, prefix: &str, max_chars: f64, out: &mut Vec<Token>) {
        // Byte offset of every char, and the end.
        let at: Vec<usize> = token.char_indices().map(|(i, _)| i).chain([token.len()]).collect();
        let len = at.len() - 1;
        if len as f64 > max_chars {
            return self.push_unk(out);
        }
        let (mut start, from) = (0, out.len());
        let mut piece = String::new();
        while start < len {
            let found = (start + 1..=len).rev().find_map(|end| {
                piece.clear();
                if start > 0 {
                    piece.push_str(prefix);
                }
                piece.push_str(&token[at[start]..at[end]]);
                self.tokens_to_ids.get_key_value(piece.as_str()).map(|(t, _)| (t.clone(), end))
            });
            let Some((sub, end)) = found else {
                out.truncate(from);
                return self.push_unk(out);
            };
            out.push(sub);
            start = end;
        }
    }

    fn encode_bpe(&self, bpe: &Bpe, token: String, out: &mut Vec<Token>) {
        if bpe.ignore_merges && self.tokens_to_ids.contains_key(token.as_str()) {
            return out.push(token.into());
        }
        for t in bpe.merge(&token) {
            if self.tokens_to_ids.contains_key(&t) {
                out.push(t);
                continue;
            }
            if bpe.byte_fallback {
                let bytes: Vec<Token> = t.bytes().map(|b| format!("<0x{b:02X}>").into()).collect();
                if bytes.iter().all(|b| self.tokens_to_ids.contains_key(b)) {
                    out.extend(bytes);
                    continue;
                }
            }
            out.extend(self.unk_token.clone());
        }
    }
}

/// The unigram lattice. The vocabulary is a sorted list, narrowed char by char, in place of the
/// package's trie: the same prefixes in the same (shortest first) order.
struct Unigram {
    vocab: Vec<(Token, f64)>,
    /// First char → its range of `vocab`.
    heads: HashMap<char, (usize, usize)>,
    unk_score: f64,
}

struct Node {
    /// Char positions.
    begin: usize,
    end: usize,
    score: f64,
    backtrace_score: f64,
    prev: usize,
}

impl Unigram {
    fn new(vocab: Vec<(Token, f64)>, unk_score: f64) -> Self {
        let mut heads: HashMap<char, (usize, usize)> = HashMap::new();
        for (i, (token, _)) in vocab.iter().enumerate() {
            if let Some(c) = token.chars().next() {
                heads.entry(c).or_insert((i, i)).1 = i + 1;
            }
        }
        Self { vocab, heads, unk_score }
    }

    /// Viterbi over the lattice; between equal scores the earliest begin wins, as in JS.
    fn encode(&self, text: &str, out: &mut Vec<Token>) {
        let at: Vec<usize> = text.char_indices().map(|(i, _)| i).chain([text.len()]).collect();
        let len = at.len() - 1;
        if len == 0 {
            return;
        }
        const BOS: usize = usize::MAX;
        let mut nodes: Vec<Node> = Vec::with_capacity(len * 4);
        // The nodes ending at each position, in insertion order.
        let mut ends: Vec<Vec<usize>> = vec![Vec::new(); len + 1];
        let best = |nodes: &[Node], ends: &[Vec<usize>], pos: usize, score: f64| {
            if pos == 0 {
                return (BOS, score);
            }
            let mut found: Option<(usize, f64)> = None;
            for &l in &ends[pos] {
                let total = nodes[l].backtrace_score + score;
                if found.is_none_or(|(_, s)| total > s) {
                    found = Some((l, total));
                }
            }
            found.unwrap_or((BOS, score))
        };
        for begin in 0..len {
            let mut insert = |nodes: &mut Vec<Node>, end: usize, score: f64| {
                let (prev, backtrace_score) = best(nodes, &ends, begin, score);
                ends[end].push(nodes.len());
                nodes.push(Node { begin, end, score, backtrace_score, prev });
            };
            let rest = &text[at[begin]..];
            let mut has_single_node = false;
            let mut range = rest.chars().next().and_then(|c| self.heads.get(&c)).copied().unwrap_or((0, 0));
            for end in begin + 1..=len {
                let prefix = &rest[..at[end] - at[begin]];
                let slice = &self.vocab[range.0..range.1];
                let lo = slice.partition_point(|(t, _)| **t < *prefix);
                let hi = lo + slice[lo..].partition_point(|(t, _)| t.starts_with(prefix));
                range = (range.0 + lo, range.0 + hi);
                if range.0 == range.1 {
                    break;
                }
                let (token, score) = &self.vocab[range.0];
                if token.len() == prefix.len() {
                    insert(&mut nodes, end, *score);
                    has_single_node |= end == begin + 1;
                }
            }
            if !has_single_node {
                insert(&mut nodes, begin + 1, self.unk_score);
            }
        }
        let from = out.len();
        let mut node = best(&nodes, &ends, len, 0.0).0;
        while node != BOS {
            let n = &nodes[node];
            out.push(text[at[n.begin]..at[n.end]].into());
            node = n.prev;
        }
        out[from..].reverse();
    }
}

struct Bpe {
    ranks: HashMap<(Token, Token), usize>,
    end_of_word_suffix: Option<String>,
    continuing_subword_suffix: Option<String>,
    byte_fallback: bool,
    ignore_merges: bool,
}

/// A candidate merge of the symbols at `left` and `right`, valid while both are unchanged.
struct Merge {
    score: f64,
    left: usize,
    right: usize,
    versions: (u32, u32),
}
impl PartialEq for Merge {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Merge {}
impl PartialOrd for Merge {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Merge {
    /// The lowest score is the greatest.
    fn cmp(&self, other: &Self) -> Ordering {
        other.score.total_cmp(&self.score)
    }
}

struct Symbol {
    token: Token,
    prev: Option<usize>,
    next: Option<usize>,
    /// Bumped when the symbol grows or is merged away.
    version: u32,
}

impl Bpe {
    /// The lowest-ranked pair first, the leftmost on a tie.
    fn merge(&self, token: &str) -> Vec<Token> {
        let mut symbols: Vec<Symbol> = Vec::new();
        for (i, c) in token.chars().enumerate() {
            symbols.push(Symbol { token: c.to_string().into(), prev: i.checked_sub(1), next: Some(i + 1), version: 0 });
        }
        let Some(last) = symbols.last_mut() else { return Vec::new() };
        last.next = None;
        if let Some(suffix) = &self.end_of_word_suffix {
            last.token = format!("{}{suffix}", last.token).into();
        }
        let len = symbols.len() as f64;
        let mut queue = BinaryHeap::new();
        let offer = |queue: &mut BinaryHeap<Merge>, symbols: &[Symbol], left: usize| {
            let Some(right) = symbols[left].next else { return };
            let (l, r) = (&symbols[left], &symbols[right]);
            if let Some(rank) = self.ranks.get(&(l.token.clone(), r.token.clone())) {
                queue.push(Merge { score: *rank as f64 + left as f64 / len, left, right, versions: (l.version, r.version) });
            }
        };
        for i in 0..symbols.len() {
            offer(&mut queue, &symbols, i);
        }
        while let Some(m) = queue.pop() {
            if (symbols[m.left].version, symbols[m.right].version) != m.versions {
                continue;
            }
            let next = symbols[m.right].next;
            symbols[m.right].version += 1;
            symbols[m.left].token = format!("{}{}", symbols[m.left].token, symbols[m.right].token).into();
            symbols[m.left].version += 1;
            symbols[m.left].next = next;
            if let Some(next) = next {
                symbols[next].prev = Some(m.left);
            }
            if let Some(prev) = symbols[m.left].prev {
                offer(&mut queue, &symbols, prev);
            }
            offer(&mut queue, &symbols, m.left);
        }
        let mut out = Vec::new();
        let mut at = Some(0);
        while let Some(i) = at {
            out.push(symbols[i].token.clone());
            at = symbols[i].next;
        }
        if let Some(suffix) = &self.continuing_subword_suffix {
            let inner = out.len() - 1;
            for t in &mut out[..inner] {
                *t = format!("{t}{suffix}").into();
            }
        }
        out
    }
}
