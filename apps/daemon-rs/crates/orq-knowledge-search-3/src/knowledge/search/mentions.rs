//! Port of apps/daemon/src/knowledge/search/mentions.ts
//!
//! Whether an entry's text says what a concept of another entry says, in the text rather than in the concept graph (myKG links an entry to the
//! concepts it extracted, not to every thing it names):
//!
//! - [`names_phrase`]: a tool named in another entry's text ("Find My iPhone" is Alex's concept alone, and jason's step 4 turns "Find My iPhone →
//!   off") is not new on Alex's page;
//! - [`states_claim_number`]: a figure another entry states ("231 configurable settings in Candy Crush", restated as "Candy Crush (231 configurable
//!   settings)") is not a single source.
//!
//! Both are read through the keyword index (`KnowledgeSearch::entries_naming`, `entries_stating`): only entries holding every word are read.

use indexmap::IndexSet;
use rt::{Regex, Result, re, regex, str16};
use std::collections::HashSet;

/// Text folded for comparison: no accents, lower case, apostrophes dropped.
fn fold(text: &str) -> String {
    let bare = re!(r"\p{M}+", "gu").replace(&str16::nfkd(text), "").to_lowercase();
    re!("['’]", "g").replace(&bare, "")
}

/// Words that say nothing about which figure a number is ("in", "per", "the").
const GLUE: &[&str] = &[
    "the", "a", "an", "of", "for", "to", "and", "or", "with", "by", "at", "from", "as", "is", "in", "on", "per", "its", "it", "your", "you", "about", "than",
];

/// A name's words (letters and digits), folded: no accents, lower case, apostrophes dropped.
pub fn phrase_words(phrase: &str) -> Vec<String> {
    re!(r"[\p{L}\p{N}]+", "gu").match_strs(&fold(phrase)).into_iter().map(str::to_owned).collect()
}

/// A phrase to look for in texts ([`names_phrase`]).
pub(super) struct PhrasePattern(Option<Regex>);
impl PhrasePattern {
    pub(super) fn new(phrase: &str) -> Result<Self> {
        let words = phrase_words(phrase);
        if words.is_empty() || (words.len() == 1 && str16::len(&words[0]) < 3) {
            return Ok(Self(None));
        }
        let words: Vec<String> = words.iter().map(|word| regex::escape(word)).collect();
        let pattern = format!(r"(?<![\p{{L}}\p{{N}}]){}(?![\p{{L}}\p{{N}}])", words.join(r"[^\p{L}\p{N}]{1,3}"));
        Regex::new(&pattern, "u").map(|pattern| Self(Some(pattern)))
    }
    pub(super) fn is_in(&self, text: &str) -> bool {
        self.0.as_ref().is_some_and(|pattern| pattern.test(&fold(text)))
    }
}

/// Whether `text` names `phrase`: its words in order, nothing but spaces or punctuation between them, not inside longer words ("Find My iPhone" in
/// "Find My → Find My iPhone → off", not "Proxy" in "proxyless"). A phrase of one word under 3 letters names nothing.
pub fn names_phrase(text: &str, phrase: &str) -> bool {
    PhrasePattern::new(phrase).is_ok_and(|pattern| pattern.is_in(text))
}

/// What [`claim_figure`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimFigure {
    pub numbers: Vec<String>,
    pub words: Vec<String>,
}

/// A claim name's numbers ("231 configurable settings" → 231; "$1.3M" → 1.3) and its other words (3+ letters), each once.
pub fn claim_figure(claim: &str) -> ClaimFigure {
    let folded = fold(claim);
    let distinct = |found: Vec<&str>| found.into_iter().map(str::to_owned).collect::<IndexSet<_>>().into_iter().collect();
    let mut words = re!(r"\p{L}+", "gu").match_strs(&folded);
    words.retain(|word| str16::len(word) >= 3 && !GLUE.contains(word));
    ClaimFigure { numbers: distinct(re!(r"\d+(?:[.,]\d+)*", "g").match_strs(&folded)), words: distinct(words) }
}

/// A claim's figure to look for in texts ([`states_claim_number`]).
pub(super) struct FigurePattern {
    numbers: Vec<Regex>,
    words: Vec<String>,
}
impl FigurePattern {
    pub(super) fn new(figure: ClaimFigure) -> Result<Self> {
        let standing = |n: &String| Regex::new(&format!(r"(?<![\p{{L}}\p{{N}}.]){}(?![\p{{N}}]|[.,]\p{{N}})", regex::escape(n)), "u");
        Ok(Self { numbers: figure.numbers.iter().map(standing).collect::<Result<_>>()?, words: figure.words })
    }
    pub(super) fn is_in(&self, text: &str) -> bool {
        if self.numbers.is_empty() {
            return false;
        }
        for sentence in re!(r"(?<=[.!?])\s+|\n+").split(&fold(text)) {
            if !self.numbers.iter().all(|number| number.test(sentence)) {
                continue;
            }
            let said: HashSet<&str> = re!(r"\p{L}+", "gu").match_strs(sentence).into_iter().collect();
            let holds = |word: &&String| {
                said.contains(word.as_str()) || said.contains(format!("{word}s").as_str()) || word.strip_suffix('s').is_some_and(|one| said.contains(one))
            };
            let held = self.words.iter().filter(holds).count();
            if held >= self.words.len().div_ceil(2).max(1) {
                return true;
            }
        }
        false
    }
}

/// Whether `text` states a claim's figure: one sentence holds every number of the claim's name and at least half of its other words (one at least),
/// each standing alone ("Candy Crush (231 configurable settings)" for "231 configurable settings in Candy Crush"; not a URL ending in 462231). A name
/// without a number states no figure.
pub fn states_claim_number(text: &str, claim: &str) -> bool {
    FigurePattern::new(claim_figure(claim)).is_ok_and(|figure| figure.is_in(text))
}

#[cfg(test)]
#[path = "mentions_test.rs"]
mod mentions_test;
