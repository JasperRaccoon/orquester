//! Port of apps/daemon/src/knowledge/search/excerpts.ts
//!
//! Excerpts of long entry bodies for the LLM checks: instead of a body's opening, the passages that bear on what the check compares it with.
//! Deterministic: the same body and query give the same excerpt. Offsets, lengths and budgets are UTF-16 units.
//!
//! A body is split into passages ([`split_passages`]): its lines (paragraphs, numbered steps, bullets), a line longer than [`PASSAGE_MAX_CHARS`] cut
//! at sentence ends, and a passage shorter than [`PASSAGE_MIN_CHARS`] (a heading, a short step) joined with the next one.
//!
//! [`relevant_excerpt`] keeps a body that fits its budget whole. A longer one is shown as its opening (about [`EXCERPT_OPENING_CHARS`]) and, within
//! the budget, passages taken greedily and shown in document order with "[…]" where text is left out: first, for each focus concept (a concept the
//! pair was found through), the best passage naming it; then the passage with the best marginal score while one fits and scores above 0. A passage
//! scores the other side's words it has (BM25 over the body's own passages, idf squared: a word the body repeats everywhere says little, a rare one
//! shared with the other side is where they meet), a concept name's words weighing more, plus a bonus per concept it names; a word or concept already
//! shown (the opening included) counts [`DECAY`] as much again per passage that showed it, so the excerpts cover more points.
use indexmap::{IndexMap, IndexSet};
use orq_knowledge_transfer_1::knowledge::search::text::{TextSpan, tokenize};
use rt::str16;
use std::collections::{HashMap, HashSet};

/// A passage shorter than this joins the next one (headings, short steps).
pub const PASSAGE_MIN_CHARS: usize = 200;
/// A line longer than this is cut at sentence ends (a sentence longer still, at a space).
pub const PASSAGE_MAX_CHARS: usize = 700;
/// An excerpt always starts with the body's first passages up to about this many characters.
pub const EXCERPT_OPENING_CHARS: usize = 300;
/// What separates two excerpts (and ends an excerpt that stops before the body does).
pub const EXCERPT_GAP: &str = "[…]";
/// A passage names a concept when it has at least this share of the name's words (and two of them, or the only one).
pub const CONCEPT_MENTION_SHARE: f64 = 0.6;
/// A named concept's score, per unit of its weight (about one distinctive word's).
const MENTION_BONUS: f64 = 2.0;
/// What a word or concept counts for again, per passage already showing it.
pub const DECAY: f64 = 0.5;
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// The passages of a body, as offsets into it, in order (see the module header).
pub fn split_passages(body: &str) -> Vec<TextSpan> {
    passages_of(&str16::units(body))
}

const LF: u16 = b'\n' as u16;
const SPACE: u16 = b' ' as u16;

/// `/\s/` on one unit.
fn is_space(unit: u16) -> bool {
    char::from_u32(unit.into()).is_some_and(str16::is_whitespace)
}

fn passages_of(body: &[u16]) -> Vec<TextSpan> {
    let mut units = Vec::new();
    let mut at = 0;
    for line in body.split(|unit| *unit == LF) {
        let (mut start, mut end) = (at, at + line.len());
        at = end + 1;
        while start < end && is_space(body[start]) {
            start += 1;
        }
        while end > start && is_space(body[end - 1]) {
            end -= 1;
        }
        if end > start {
            split_long(body, start, end, &mut units);
        }
    }
    let mut out: Vec<TextSpan> = Vec::new();
    for unit in units {
        match out.last_mut() {
            Some(last) if last.end - last.start < PASSAGE_MIN_CHARS && unit.end - last.start <= PASSAGE_MAX_CHARS => last.end = unit.end,
            _ => out.push(unit),
        }
    }
    // A short last passage joins the one before when it fits.
    if let [.., before, last] = out.as_mut_slice()
        && last.end - last.start < PASSAGE_MIN_CHARS
        && last.end - before.start <= PASSAGE_MAX_CHARS
    {
        before.end = last.end;
        out.pop();
    }
    out
}

/// The next sentence end from `from` on (`/[.!?…]+["'”’)\]]*\s/`): where it starts, and where its text ends (before the whitespace).
fn sentence_end(text: &[u16], from: usize) -> Option<(usize, usize)> {
    let mark = |unit: &u16| matches!(char::from_u32((*unit).into()), Some('.' | '!' | '?' | '…'));
    let closing = |unit: &u16| matches!(char::from_u32((*unit).into()), Some('"' | '\'' | '”' | '’' | ')' | ']'));
    let run = |at: usize, of: &dyn Fn(&u16) -> bool| at + text[at..].iter().take_while(|unit| of(unit)).count();
    let mut at = from;
    while at < text.len() {
        let marks = run(at, &mark);
        if marks == at {
            at += 1;
            continue;
        }
        let after = run(marks, &closing);
        if text.get(after).is_some_and(|unit| is_space(*unit)) {
            return Some((at, after));
        }
        at = after;
    }
    None
}

/// `lastIndexOf(" ", at)`.
fn space_before(text: &[u16], at: usize) -> Option<usize> {
    let end = (at + 1).min(text.len());
    text[..end].iter().rposition(|unit| *unit == SPACE)
}

/// One line as pieces of at most [`PASSAGE_MAX_CHARS`]: cut after a sentence end, else at a space.
fn split_long(body: &[u16], start: usize, end: usize, out: &mut Vec<TextSpan>) {
    let mut from = start;
    while end > from && end - from > PASSAGE_MAX_CHARS {
        let limit = from + PASSAGE_MAX_CHARS;
        let mut cut = None;
        let mut next = from;
        while let Some((index, after)) = sentence_end(body, next).filter(|(index, _)| *index < limit) {
            debug_assert!(after > index);
            if after > limit {
                break;
            }
            if after - from >= PASSAGE_MIN_CHARS {
                cut = Some(after);
            }
            next = after;
        }
        let cut = cut.unwrap_or_else(|| space_before(body, limit).filter(|space| *space > from + PASSAGE_MIN_CHARS).unwrap_or(limit));
        out.push(TextSpan { start: from, end: cut });
        from = cut;
        while from < end && is_space(body[from]) {
            from += 1;
        }
    }
    if end > from {
        out.push(TextSpan { start: from, end });
    }
}

/// One of [`ExcerptQuery::concepts`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExcerptConcept {
    pub name: String,
    pub weight: f64,
}

/// What an excerpt is chosen for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExcerptQuery {
    /// The other side's text (title and body): words of it in a passage count.
    pub text: String,
    /// Concept names whose words count `weight` more, and a passage naming one scores a bonus.
    pub concepts: Vec<ExcerptConcept>,
    /// Concept names whose passages are taken first (the concepts a pair was found through).
    pub focus: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Excerpt {
    /// The body (trimmed) when it fits the budget, else its excerpts joined by [`EXCERPT_GAP`].
    pub text: String,
    /// Whether text was left out.
    pub excerpted: bool,
    /// The trimmed body's length.
    pub chars: usize,
}

/// The distinct tokens of a name (empty for a name of stopwords only).
fn name_tokens(name: &str) -> Vec<String> {
    tokenize(name).into_iter().collect::<IndexSet<_>>().into_iter().collect()
}

/// Whether a passage's tokens name a concept (see [`CONCEPT_MENTION_SHARE`]).
pub fn names_concept(passage: &IndexSet<String>, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return false;
    }
    let hit = tokens.iter().filter(|token| passage.contains(*token)).count();
    hit >= tokens.len().min(2) && hit as f64 / tokens.len() as f64 >= CONCEPT_MENTION_SHARE
}

/// A passage and what it shows.
struct Scored {
    span: TextSpan,
    /// Each query word's part: BM25 with idf squared over the body's passages (a word the body repeats everywhere says little about where the two
    /// entries meet).
    terms: Vec<(String, f64)>,
    /// The concepts it names, and the focus concepts, by index.
    named: Vec<usize>,
    focused: Vec<usize>,
}

/// What the excerpts chosen so far show: a word or concept already shown counts [`DECAY`] times less for each passage that showed it.
struct Chosen<'a> {
    scored: &'a [Scored],
    weights: &'a [f64],
    budget: usize,
    open_end: usize,
    used: usize,
    spans: Vec<TextSpan>,
    taken: HashSet<usize>,
    shown_terms: HashMap<String, i32>,
    shown_concepts: HashMap<usize, i32>,
}
impl Chosen<'_> {
    fn show<'t>(&mut self, tokens: impl IntoIterator<Item = &'t String>, named: &[usize]) {
        for token in tokens.into_iter().collect::<HashSet<_>>() {
            *self.shown_terms.entry(token.clone()).or_default() += 1;
        }
        for concept in named {
            *self.shown_concepts.entry(*concept).or_default() += 1;
        }
    }
    /// What a passage adds to the opening.
    fn added(&self, span: TextSpan) -> usize {
        span.end - span.start.max(span.end.min(self.open_end))
    }
    fn fits(&self, i: usize) -> bool {
        let added = self.added(self.scored[i].span);
        !self.taken.contains(&i) && added > 0 && self.used + added <= self.budget
    }
    fn gain(&self, i: usize) -> f64 {
        let passage = &self.scored[i];
        let mut sum = 0.0;
        for (token, value) in &passage.terms {
            sum += value * DECAY.powi(self.shown_terms.get(token).copied().unwrap_or(0));
        }
        for concept in &passage.named {
            sum += MENTION_BONUS * self.weights[*concept] * DECAY.powi(self.shown_concepts.get(concept).copied().unwrap_or(0));
        }
        sum
    }
    fn take(&mut self, i: usize) {
        let passage = &self.scored[i];
        self.taken.insert(i);
        self.spans.push(passage.span);
        self.used += self.added(passage.span);
        self.show(passage.terms.iter().map(|(token, _)| token), &passage.named);
    }
}

fn naming(tokens: &IndexSet<String>, names: &[Vec<String>]) -> Vec<usize> {
    names.iter().enumerate().filter(|(_, name)| names_concept(tokens, name)).map(|(i, _)| i).collect()
}

/// A body for a check, within `budget` characters (separators aside): whole when it fits, else its opening and its passages most relevant to `query`
/// (see the module header).
pub fn relevant_excerpt(body: &str, query: &ExcerptQuery, budget: usize) -> Excerpt {
    let trimmed = str16::trim(body);
    let chars = str16::len(trimmed);
    if chars <= budget {
        return Excerpt { text: trimmed.to_owned(), excerpted: false, chars };
    }
    let text = str16::units(trimmed);
    let slice = |start: usize, end: usize| str16::from_units(&text[start..end]);
    let spans = passages_of(&text);
    // The opening: the first passages up to EXCERPT_OPENING_CHARS, or the first one cut there.
    let mut open_end = spans.iter().take_while(|span| span.end <= EXCERPT_OPENING_CHARS).last().map_or(0, |span| span.end);
    if open_end == 0 {
        open_end = opening_cut(&text, EXCERPT_OPENING_CHARS.min(budget));
    }

    // Query words: the other side's (1-letter tokens such as step numbers aside), a concept name's weighing more.
    let mut weights: HashMap<String, f64> = HashMap::new();
    for token in tokenize(&query.text) {
        if str16::len(&token) > 1 {
            weights.insert(token, 1.0);
        }
    }
    let (names, concept_weights): (Vec<Vec<String>>, Vec<f64>) =
        query.concepts.iter().map(|concept| (name_tokens(&concept.name), concept.weight)).filter(|(tokens, _)| !tokens.is_empty()).unzip();
    for (tokens, weight) in names.iter().zip(&concept_weights) {
        for token in tokens {
            let known = weights.entry(token.clone()).or_insert(0.0);
            *known = known.max(1.0 + weight);
        }
    }
    let focus: Vec<Vec<String>> = query.focus.iter().map(|name| name_tokens(name)).filter(|tokens| !tokens.is_empty()).collect();

    let tokens_of: Vec<Vec<String>> = spans.iter().map(|span| tokenize(&slice(span.start, span.end))).collect();
    let mut df: HashMap<&str, usize> = HashMap::new();
    for tokens in &tokens_of {
        for token in tokens.iter().collect::<HashSet<_>>() {
            *df.entry(token).or_default() += 1;
        }
    }
    let n = spans.len();
    let avg = tokens_of.iter().map(Vec::len).sum::<usize>() as f64 / n.max(1) as f64;
    let mut scored = Vec::with_capacity(n);
    for (span, tokens) in spans.iter().zip(&tokens_of) {
        let mut tf: IndexMap<&String, f64> = IndexMap::new();
        for token in tokens {
            *tf.entry(token).or_default() += 1.0;
        }
        let norm = K1 * (1.0 - B + (B * tokens.len() as f64) / avg.max(1.0));
        let mut terms = Vec::new();
        for (token, freq) in &tf {
            let Some(weight) = weights.get(*token) else { continue };
            let d = df.get(token.as_str()).copied().unwrap_or(0) as f64;
            let idf = (1.0 + (n as f64 - d + 0.5) / (d + 0.5)).ln();
            terms.push(((*token).clone(), (weight * idf * idf * freq * (K1 + 1.0)) / (freq + norm)));
        }
        let set: IndexSet<String> = tf.into_keys().cloned().collect();
        scored.push(Scored { span: *span, terms, named: naming(&set, &names), focused: naming(&set, &focus) });
    }

    // Greedy by marginal score, the opening included in what is shown, so the excerpts cover more of the other side.
    let mut chosen = Chosen {
        scored: &scored,
        weights: &concept_weights,
        budget,
        open_end,
        used: open_end,
        spans: vec![TextSpan { start: 0, end: open_end }],
        taken: HashSet::new(),
        shown_terms: HashMap::new(),
        shown_concepts: HashMap::new(),
    };
    let opening = tokenize(&slice(0, open_end));
    let opening_named = naming(&opening.iter().cloned().collect(), &names);
    chosen.show(&opening, &opening_named);
    // First, for each focus concept, the best passage naming it.
    for f in 0..focus.len() {
        let mut best: Option<(usize, f64)> = None;
        for (i, passage) in scored.iter().enumerate() {
            if !passage.focused.contains(&f) || !chosen.fits(i) {
                continue;
            }
            let gain = chosen.gain(i);
            if best.is_none_or(|(_, most)| gain > most) {
                best = Some((i, gain));
            }
        }
        if let Some((best, _)) = best {
            chosen.take(best);
        }
    }
    // Then the best marginal score while one fits (ties: the earlier passage).
    loop {
        let mut best = None;
        let mut best_gain = 0.0;
        for i in 0..scored.len() {
            if !chosen.fits(i) {
                continue;
            }
            let gain = chosen.gain(i);
            if gain > best_gain {
                (best, best_gain) = (Some(i), gain);
            }
        }
        let Some(best) = best else { break };
        chosen.take(best);
    }
    let mut spans = chosen.spans;
    spans.sort_by_key(|span| span.start);
    let blank = |from: &[u16]| from.iter().all(|unit| is_space(*unit));
    let mut merged: Vec<TextSpan> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            // Touching, or only whitespace between: one excerpt.
            Some(last) if span.start <= last.end || blank(&text[last.end..span.start]) => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    let parts: Vec<String> = merged.iter().map(|span| str16::trim(&slice(span.start, span.end)).to_owned()).collect();
    let shown_to = merged.last().map_or(0, |span| span.end);
    let tail = if blank(&text[shown_to..]) { String::new() } else { format!("\n{EXCERPT_GAP}") };
    Excerpt { text: format!("{}{tail}", parts.join(&format!("\n{EXCERPT_GAP}\n"))), excerpted: true, chars }
}

/// Where an opening of at most `max` characters ends: after a sentence in its second half, else at a space.
fn opening_cut(text: &[u16], max: usize) -> usize {
    let head = &text[..text.len().min(max + 1)];
    let mut cut = None;
    let mut next = 0;
    while let Some((_, after)) = sentence_end(head, next) {
        if after <= max && 2 * after >= max {
            cut = Some(after);
        }
        next = after;
    }
    // With no better end, one unit earlier when `max` splits a surrogate pair.
    let whole = max - usize::from(max > 0 && (0xD800..0xDC00).contains(&head[max - 1]));
    cut.or_else(|| space_before(head, max).filter(|space| 2 * space > max)).unwrap_or(whole)
}
