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

/// Words that say nothing about which figure a number is ("in", "per", "the").
const GLUE: &[&str] = &[
    "the", "a", "an", "of", "for", "to", "and", "or", "with", "by", "at", "from", "as", "is", "in", "on", "per", "its", "it", "your", "you", "about", "than",
];

/// A name's words (letters and digits), folded: no accents, lower case, apostrophes dropped.
pub fn phrase_words(phrase: &str) -> Vec<String> {
    todo!()
}

/// Whether `text` names `phrase`: its words in order, nothing but spaces or punctuation between them, not inside longer words ("Find My iPhone" in
/// "Find My → Find My iPhone → off", not "Proxy" in "proxyless"). A phrase of one word under 3 letters names nothing.
pub fn names_phrase(text: &str, phrase: &str) -> bool {
    todo!()
}

/// What [`claim_figure`] answers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaimFigure {
    pub numbers: Vec<String>,
    pub words: Vec<String>,
}

/// A claim name's numbers ("231 configurable settings" → 231; "$1.3M" → 1.3) and its other words (3+ letters), each once.
pub fn claim_figure(claim: &str) -> ClaimFigure {
    todo!()
}

/// Whether `text` states a claim's figure: one sentence holds every number of the claim's name and at least half of its other words (one at least),
/// each standing alone ("Candy Crush (231 configurable settings)" for "231 configurable settings in Candy Crush"; not a URL ending in 462231). A name
/// without a number states no figure.
pub fn states_claim_number(text: &str, claim: &str) -> bool {
    todo!()
}
