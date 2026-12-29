//! Port of apps/daemon/src/knowledge/search/concept-merge-checks.ts
//!
//! LLM-confirmed concept merges: same-type concepts that are almost certainly one thing to the embedder but that the automatic rule's name guards
//! refused ("48-hour account warm-up" / "Warm up the account for 48 hours before posting", "Proxy risk check" / "Check proxy fraud score on
//! IPQualityScore and Scamalytics") are asked about, one pair per task, in linking's idle rounds (a `KnowledgeRoundTaskSource`, step
//! [`CONCEPT_CHECK_STEP`]). An answer that they are the same becomes a merge with `source: "checked"` (`KnowledgeConceptMerges::record_check`;
//! undone like any merge, and then never made again); either answer is remembered in `concept-merges.json` (`checks`), so a pair is asked once per
//! pair of names.
//!
//! Candidates ([`concept_check_candidates`]): same type (never Person: the deterministic Person rule covers handles, and names alone cannot tell two
//! people apart); cosine ≥ the model's bar ([`E5_SMALL_CONCEPT_CHECK_BARS`]: higher for concepts that share no entry); refused by a name guard that
//! an LLM can overrule: `lexical`, `list`, `numbers` only when one name has no number, `negation` only when both names negate (one negated name is
//! never the same as a plain one, whichever guard refused them); at least one name word in common; not merged together already, not in an undone
//! merge, not checked at these names (by the ids, or a "different" answer for the same type and names under other ids: myKG gives a concept a new one). Names that nearly coincide ([`CONCEPT_CHECK_ALIKE_WORDS`]+ words in common, at least half of their words) are
//! asked about at a lower bar (`alike_names`), with or without a shared entry: two entries often name one thing in two wordings ("US App Store
//! download and warm-up" / "… plus warm-up"). Concepts of two different entries that share an anchor: a distinctive Tool, Organization or Product
//! both link to or name ([`concept_anchors`]: "Only Gmail is safe" / "Use Gmail only", "Buy a clean ISP proxy with an IPQS/Scamalytics check" /
//! "Check IP quality on IPQS/Scamalytics before creating the account"): are asked about at a lower bar still (`anchored`), past the merge bar's own
//! guard too (`similarity`), but never when one name has numbers the other lacks, and never for the anchor types themselves. Sharing an entry first
//! (myKG often extracts one thing twice from one entry), then closest first; at most [`CONCEPT_CHECK_MAX_PER_ROUND`] a round. Linking's rounds follow
//! one another while a round answered something (`linking/service.ts`), so the candidates are asked about round after round until none is left.
//!
//! Each concept is shown with an excerpt of one of its entries: the passage naming it best among its first entries ([`concept_excerpt_for`]), not an
//! entry's opening. A check records its input version ([`CONCEPT_CHECK_INPUT_VERSION`]). The prompt's same-specificity rule says that two tactics
//! recommending the same action with the same tools are the same however they are phrased ("buy X with a Y check" / "check X on Y"), and that a
//! difference of numbers, conditions or tools keeps them apart.
use super::concept_merges::{
    ConceptCheckState, ConceptLookup, ConceptMergeRefusal, ConceptMergeThresholds, concept_merge_refusal, concept_name_negations, concept_name_numbers,
    concept_name_tokens, undone_merge_pairs,
};
use super::concept_vectors::{ConceptPause, ConceptVectorMap, PAUSE_EVERY_ROWS, dot, pause_with};
use super::graph::{GraphConcept, GraphEdge};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{KnowledgeConceptMergeCheck, KnowledgeConceptMergeRejection};
use orq_knowledge_linking_1::knowledge::install::pins::EMBEDDING_MODEL_ID;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::validate::head_units;
use orq_knowledge_transfer_1::knowledge::search::text::{fold_accents, is_short_word, is_spaceless, one_line, script_words};
use rt::events::Subscription;
use rt::json::{self, Value};
use rt::sort::{sort, sort_by};
use rt::{LocalBoxFuture, Result, num, re, str16};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

pub const CONCEPT_CHECK_STEP: &str = "concept-check";
/// Concept pairs asked about per round at most.
pub const CONCEPT_CHECK_MAX_PER_ROUND: usize = 40;
/// Characters (UTF-16 units) of an entry shown beside a concept.
pub const CONCEPT_CHECK_EXCERPT_CHARS: usize = 360;
/// A concept's entries searched (in order) for the passage that names it best.
pub const CONCEPT_CHECK_EXCERPT_ENTRIES: usize = 3;
/// The version of a check's input, recorded with it (`input_version`). 1 (absent): the sentence of the concept's first entry with the most of its name's words.
/// 2: the passage naming it best, by its name or an alias whole, else the largest share of one's words, among its first [`CONCEPT_CHECK_EXCERPT_ENTRIES`] entries
/// ([`concept_excerpt`]). Version 1 answers are not asked again: on the live graph every one of them showed a sentence with the concept's words. 3: the same
/// input, with the prompt's same-action rule ([`CONCEPT_CHECK_SYSTEM`]); earlier answers are not asked again (none of the pairs that rule is for had been asked).
pub const CONCEPT_CHECK_INPUT_VERSION: i64 = 3;
/// Characters of an answer's `reason`, as [`CONCEPT_CHECK_SYSTEM`] says.
const REASON_MAX: usize = 300;
/// Types never checked (see the module header).
const SKIP_TYPES: &[&str] = &["Person"];
/// Guards an LLM may overrule (`Type`, `Similarity` and `Person` it may not).
const CHECKABLE: &[ConceptMergeRefusal] =
    &[ConceptMergeRefusal::Lexical, ConceptMergeRefusal::List, ConceptMergeRefusal::Numbers, ConceptMergeRefusal::Negation];

/// A model's cosine bars for asking about a pair (concept vectors, as [`ConceptMergeThresholds`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ConceptCheckBars {
    /// The two concepts come from at least one same entry.
    pub shared_entry: f64,
    /// They share no entry.
    pub alone: f64,
    /// Their names nearly coincide ([`CONCEPT_CHECK_ALIKE_WORDS`]+ name words in common, at least half of their words), whether or not they share an entry. `None`:
    /// no lower bar for them.
    pub alike_names: Option<f64>,
    /// They share an anchor ([`concept_anchors`]: a distinctive Tool, Organization or Product they link to or name), whether or not they share an entry or name
    /// words. `None`: no anchor path.
    pub anchored: Option<f64>,
}

/// Name words two concepts must have in common for the `alike_names` bar; and at least half of their words (Jaccard).
pub const CONCEPT_CHECK_ALIKE_WORDS: usize = 3;
const ALIKE_MIN_JACCARD: f64 = 0.5;

fn alike_names(x: &IndexSet<String>, y: &IndexSet<String>) -> bool {
    let shared = x.iter().filter(|token| y.contains(*token)).count();
    shared >= CONCEPT_CHECK_ALIKE_WORDS && shared as f64 / (x.len() + y.len() - shared) as f64 >= ALIKE_MIN_JACCARD
}

/// multilingual-e5-small, calibrated on a live graph (4,161 concepts, 126 entries). e5 packs concept texts of one type together, so a bar of 0.93 is far too
/// low: 10,789 same-type pairs at ≥ 0.93 are refused by a name guard, mostly siblings ("Copilot" ~ "Stable Diffusion" 0.965). Duplicates almost always share an
/// entry (myKG extracts one thing twice, under two wordings, from one document): "48-hour account warm-up" ~ "Warm up the account for 48 hours before posting"
/// 0.985. With the filters of the module header, ≥ 0.96 sharing an entry or ≥ 0.975 alone leaves ~430 pairs: about eleven rounds once, then only what new
/// entries bring.
///
/// `alike_names`: two entries often name one thing in two wordings, at 0.94–0.975 with no shared entry ("US App Store download and warm-up" ~ "… plus warm-up"
/// 0.964). Names sharing 3+ words and half of their words, at ≥ 0.94, add 101 pairs: three rounds.
///
/// `anchored`: tactics of different entries say one thing in other words ("Only Gmail is safe" ~ "Use Gmail only" 0.957, "NordVPN for US TikTok" ~ "Use NordVPN
/// to target US audience on TikTok" 0.905) with too few words in common for the `alike_names` bar, but naming (or linked to) the same tools. At ≥ 0.90, the
/// numbers guard never overruled there: 197 pairs, five rounds. 0.88 would add 138 more, mostly a case study's own claims.
pub const E5_SMALL_CONCEPT_CHECK_BARS: ConceptCheckBars = ConceptCheckBars { shared_entry: 0.96, alone: 0.975, alike_names: Some(0.94), anchored: Some(0.9) };

/// The bars of a calibrated model; `None`: nothing is asked.
pub fn concept_check_bars_for(model_id: &str) -> Option<ConceptCheckBars> {
    (model_id == EMBEDDING_MODEL_ID).then_some(E5_SMALL_CONCEPT_CHECK_BARS)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConceptCheckCandidate {
    pub a: Rc<GraphConcept>,
    pub b: Rc<GraphConcept>,
    pub similarity: f64,
    pub shares_entry: bool,
    /// Why the rule refused them; `Similarity` for a pair found by its anchors below the merge bar.
    pub refusal: ConceptMergeRefusal,
    /// The anchors they share (concept ids) when the anchor path found them (`None`: the name paths).
    pub anchors: Option<Vec<String>>,
}

/// Types an anchor can be ([`concept_anchors`]): a named thing a claim is about.
pub const CONCEPT_ANCHOR_TYPES: &[&str] = &["Tool", "Organization", "Product"];
/// Types the anchor path never pairs: two named things (or people) linked to one tool are not one thing.
const ANCHOR_PATH_SKIP_TYPES: &[&str] = &["Person", "Tool", "Organization", "Product"];
/// An anchor is distinctive while at most this share of the entries link it (and at least 3).
pub const CONCEPT_ANCHOR_MAX_SHARE: f64 = 0.08;
const ANCHOR_MIN_ENTRIES: usize = 3;
/// A word of an anchor's name counts in another concept's name only when at most this many concept names have it (rare).
pub const CONCEPT_ANCHOR_WORD_MAX_NAMES: usize = 12;

/// Each concept's anchors (concept ids, as the overlay names them): the distinctive Tool, Organization and Product concepts ([`CONCEPT_ANCHOR_TYPES`]; linked by at
/// most [`CONCEPT_ANCHOR_MAX_SHARE`] of the entries, so "Apple" or "Google" anchor nothing) that it links to in myKG's edges, or whose name it holds: every word of
/// the anchor's name or of one of its aliases, one of them rare among concept names ([`CONCEPT_ANCHOR_WORD_MAX_NAMES`]): "Use Gmail only" holds "Gmail", "ISP proxy
/// plus IPQS/Scamalytics check" holds "Scamalytics" and "IPQS" (an alias of IPQualityScore). Anchors are never their own anchors.
pub fn concept_anchors(concepts: &[Rc<GraphConcept>], edges: &[Rc<GraphEdge>], canonical: &dyn Fn(&str) -> String) -> IndexMap<String, IndexSet<String>> {
    let entries: HashSet<&String> = concepts.iter().flat_map(|concept| &concept.entry_ids).collect();
    let max_entries = ANCHOR_MIN_ENTRIES.max((entries.len() as f64 * CONCEPT_ANCHOR_MAX_SHARE).floor() as usize);
    let by_id: HashMap<&str, &GraphConcept> = concepts.iter().map(|concept| (concept.id(), &**concept)).collect();
    let anchor: IndexSet<&str> = concepts
        .iter()
        .filter(|concept| CONCEPT_ANCHOR_TYPES.contains(&concept.concept_type()) && concept.entry_ids.len() <= max_entries)
        .map(|concept| concept.id())
        .collect();
    let mut out: IndexMap<String, IndexSet<String>> = IndexMap::new();
    let mut add = |concept_id: &str, anchor_id: &str| {
        let id = canonical(anchor_id);
        if id != canonical(concept_id) {
            out.entry(concept_id.to_owned()).or_default().insert(id);
        }
    };
    for edge in edges {
        let (from, to) = (edge.from.as_str(), edge.to.as_str());
        if !by_id.contains_key(from) || !by_id.contains_key(to) {
            continue;
        }
        if anchor.contains(to) {
            add(from, to);
        }
        if anchor.contains(from) {
            add(to, from);
        }
    }
    // Rare name words: how many concept names hold each word.
    let tokens_of: IndexMap<&str, IndexSet<String>> = concepts.iter().map(|concept| (concept.id(), concept_name_tokens(concept.name()))).collect();
    let mut names: HashMap<&str, usize> = HashMap::new();
    for token in tokens_of.values().flatten() {
        *names.entry(token).or_default() += 1;
    }
    let mut by_word: HashMap<String, Vec<(&str, IndexSet<String>)>> = HashMap::new();
    for id in anchor {
        let concept = by_id[id];
        for name in std::iter::once(concept.name()).chain(concept.aliases.iter().map(String::as_str)) {
            let tokens = concept_name_tokens(name);
            let rare = tokens.iter().find(|token| {
                !token.bytes().all(|byte| byte.is_ascii_digit())
                    && !is_short_word(token)
                    && names.get(token.as_str()).copied().unwrap_or(0) <= CONCEPT_ANCHOR_WORD_MAX_NAMES
            });
            if let Some(rare) = rare.cloned() {
                by_word.entry(rare).or_default().push((id, tokens));
            }
        }
    }
    for concept in concepts {
        let tokens = &tokens_of[concept.id()];
        for token in tokens {
            for (id, words) in by_word.get(token).into_iter().flatten() {
                if *id != concept.id() && words.iter().all(|word| tokens.contains(word)) {
                    add(concept.id(), id);
                }
            }
        }
    }
    out
}

#[derive(Clone)]
pub struct ConceptCheckCandidatesInput {
    /// myKG's concepts (before the merge overlay).
    pub concepts: Rc<[Rc<GraphConcept>]>,
    pub vectors: ConceptVectorMap,
    /// myKG's edges (before the overlay), for the anchor path ([`concept_anchors`]); `None`: name anchors only.
    pub edges: Option<Rc<[Rc<GraphEdge>]>>,
    pub thresholds: ConceptMergeThresholds,
    pub bars: ConceptCheckBars,
    pub rejected: Vec<KnowledgeConceptMergeRejection>,
    pub checks: Vec<KnowledgeConceptMergeCheck>,
    /// The concept a concept is merged into (the id itself when none).
    pub canonical: Rc<dyn Fn(&str) -> String>,
    /// `usize::MAX`: every one (TS's Infinity).
    pub limit: usize,
    /// Awaited every few rows.
    pub pause: Option<ConceptPause>,
}

/// A concept that may be asked about.
struct CheckRow<'a> {
    concept: &'a Rc<GraphConcept>,
    vector: &'a Rc<[f32]>,
    tokens: IndexSet<String>,
}

/// Two concept ids or names, whatever their order.
fn pair_key<'a>(x: &'a str, y: &'a str) -> (&'a str, &'a str) {
    if x < y { (x, y) } else { (y, x) }
}

/// Pairs worth asking about, best first (see the module header).
pub async fn concept_check_candidates(input: ConceptCheckCandidatesInput) -> Vec<ConceptCheckCandidate> {
    let bars = &input.bars;
    let low = [bars.alone, bars.alike_names.unwrap_or(f64::INFINITY), bars.anchored.unwrap_or(f64::INFINITY)].into_iter().fold(bars.shared_entry, f64::min);
    let anchors_of = match bars.anchored {
        Some(_) => concept_anchors(&input.concepts, input.edges.as_deref().unwrap_or_default(), &*input.canonical),
        None => IndexMap::new(),
    };
    // Below the merge bar the rule says "similarity" before its name guards: the anchor path asks them at its own bar.
    let anchor_thresholds =
        ConceptMergeThresholds { merge: input.thresholds.merge.min(bars.anchored.unwrap_or(input.thresholds.merge)), ..input.thresholds };
    let lookup = ConceptLookup::new(input.concepts.iter().map(|concept| (concept.id(), (&**concept).into())));
    let confirmed = input.checks.iter().filter(|check| check.same);
    let confirmed = confirmed.flat_map(|check| [(&*check.a, &*check.name_a), (&*check.b, &*check.name_b)]);
    let forbidden = undone_merge_pairs(&lookup, &input.rejected, confirmed);
    let asked: HashMap<(&str, &str), &KnowledgeConceptMergeCheck> = input.checks.iter().map(|check| (pair_key(&check.a, &check.b), check)).collect();
    let different = input.checks.iter().filter(|check| !check.same);
    let different: HashSet<(&str, (&str, &str))> = different.map(|check| (&*check.r#type, pair_key(&check.name_a, &check.name_b))).collect();
    let mut by_type: IndexMap<&str, Vec<CheckRow>> = IndexMap::new();
    for concept in input.concepts.iter() {
        if SKIP_TYPES.contains(&concept.concept_type()) {
            continue;
        }
        let Some(vector) = input.vectors.get(concept.id()) else { continue };
        by_type.entry(concept.concept_type()).or_default().push(CheckRow { concept, vector, tokens: concept_name_tokens(concept.name()) });
    }
    let mut out: Vec<ConceptCheckCandidate> = Vec::new();
    let mut rows = 0;
    for list in by_type.values() {
        for (i, x) in list.iter().enumerate() {
            rows += 1;
            if rows % PAUSE_EVERY_ROWS == 0 {
                pause_with(input.pause.as_ref()).await;
            }
            for y in &list[i + 1..] {
                let similarity = dot(x.vector, y.vector);
                if similarity < low {
                    continue;
                }
                let shares_entry = x.concept.entry_ids.iter().any(|id| y.concept.entry_ids.contains(id));
                let named = similarity >= (if shares_entry { bars.shared_entry } else { bars.alone })
                    || bars.alike_names.is_some_and(|alike| similarity >= alike && alike_names(&x.tokens, &y.tokens));
                let mut anchors: Option<Vec<String>> = None;
                if !named {
                    // Two entries naming one thing: one entry's duplicates are the shared-entry bar's.
                    if bars.anchored.is_none_or(|bar| similarity < bar) || shares_entry || ANCHOR_PATH_SKIP_TYPES.contains(&x.concept.concept_type()) {
                        continue;
                    }
                    let (Some(ours), Some(theirs)) = (anchors_of.get(x.concept.id()), anchors_of.get(y.concept.id())) else { continue };
                    let mut shared: Vec<String> = ours.iter().filter(|id| theirs.contains(*id)).cloned().collect();
                    if shared.is_empty() {
                        continue;
                    }
                    sort(&mut shared);
                    anchors = Some(shared);
                }
                let anchored = anchors.is_some();
                let thresholds = if anchored { &anchor_thresholds } else { &input.thresholds };
                let mut refusal = concept_merge_refusal(&**x.concept, &**y.concept, similarity, thresholds);
                // Below the merge bar and past every name guard: the rule would merge them at the anchor bar.
                if refusal.is_none() && anchored && similarity < input.thresholds.merge {
                    refusal = Some(ConceptMergeRefusal::Similarity);
                }
                let Some(refusal) = refusal.filter(|refusal| CHECKABLE.contains(refusal) || (anchored && *refusal == ConceptMergeRefusal::Similarity)) else {
                    continue;
                };
                // Numbers in one name only: the same claim with and without its figures on the name paths; at the anchor bar, a figure is a difference of
                // specificity ("~2,100 conversions from ChatGPT" ~ "Runpod conversions from ChatGPT").
                if refusal == ConceptMergeRefusal::Numbers
                    && (anchored || (!concept_name_numbers(x.concept.name()).is_empty() && !concept_name_numbers(y.concept.name()).is_empty()))
                {
                    continue;
                }
                // A plain name and a negated one, whatever refused them: the numbers guard is read before the negations.
                if concept_name_negations(x.concept.name()).is_empty() != concept_name_negations(y.concept.name()).is_empty() {
                    continue;
                }
                if !anchored && !x.tokens.iter().any(|token| y.tokens.contains(token)) {
                    continue;
                }
                let key = pair_key(x.concept.id(), y.concept.id());
                let undone = forbidden.get(x.concept.id()).is_some_and(|others| others.contains(y.concept.id()));
                if undone || (input.canonical)(x.concept.id()) == (input.canonical)(y.concept.id()) {
                    continue;
                }
                let (a, b) = if str16::compare(x.concept.id(), y.concept.id()).is_lt() { (x.concept, y.concept) } else { (y.concept, x.concept) };
                if asked.get(&key).is_some_and(|check| check.name_a == a.name() && check.name_b == b.name()) {
                    continue;
                }
                if different.contains(&(a.concept_type(), pair_key(a.name(), b.name()))) {
                    continue;
                }
                out.push(ConceptCheckCandidate { a: a.clone(), b: b.clone(), similarity, shares_entry, refusal, anchors });
            }
        }
    }
    let score = |candidate: &ConceptCheckCandidate| candidate.similarity + if candidate.shares_entry { 0.02 } else { 0.0 };
    sort_by(&mut out, |p, q| {
        let by_score = score(q).partial_cmp(&score(p)).unwrap_or(Ordering::Equal);
        by_score.then_with(|| str16::compare(p.a.id(), q.a.id())).then_with(|| str16::compare(p.b.id(), q.b.id()))
    });
    out.truncate(input.limit);
    out
}

// The task

/// The task's system prompt.
pub const CONCEPT_CHECK_SYSTEM: &str = concat!(
    "You decide whether two concepts extracted from a knowledge base name the same thing.\n",
    "Answer with ONLY a JSON object, no prose and no other keys: {\"same\": true | false, \"keep\": \"a\" | \"b\", \"reason\": \"<one sentence>\"}.\n",
    "- same is true only if A and B denote the same thing at the same level of specificity, so that one name could replace the other everywhere.\n",
    "- Two tactics or rules that recommend the same action with the same tools, products or services ARE the same, however each is phrased: \"Buy a clean ISP proxy with an IPQS/Scamalytics check\" and \"Check the proxy on IPQS and Scamalytics\" are the same; so are \"Use Gmail only\" and \"Only Gmail is safe\".\n",
    "- NOT the same: different numbers, quantities, thresholds or durations (48 hours vs 7 days, a score under 60 vs under 30); different conditions (before vs after creating the account, US vs any country); different or additional tools, products or providers (NordVPN vs a self-hosted VPN, IPQS vs IPRoyal's own option); one is the negation or the opposite of the other; a different scope (a part or one step vs the whole, one platform, market or product vs another, a general practice vs one specific variant of it); a list vs one of its items; two related, similar or alternative things.\n",
    "- When in doubt, answer false.\n",
    "- keep: the name that is clearer and more complete, \"a\" or \"b\" (give it even when same is false).\n",
    "- reason: one sentence of at most 300 characters.",
);

/// An excerpt as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptCheckExcerpt {
    pub title: String,
    pub text: String,
}

/// A concept as the task shows it, with a short excerpt of one of its entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptCheckSide {
    pub r#type: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub description: Option<String>,
    pub excerpt: Option<ConceptCheckExcerpt>,
}

/// The task's user message.
pub fn concept_check_input(a: &ConceptCheckSide, b: &ConceptCheckSide) -> String {
    let block = |label: &str, side: &ConceptCheckSide| {
        let mut lines = vec![
            label.to_owned(),
            "=".repeat(label.len()),
            format!("Type: {}", one_line(&side.r#type)),
            format!("Name: {}", one_line(&side.name)),
        ];
        if !side.aliases.is_empty() {
            lines.push(format!("Aliases: {}", side.aliases.iter().map(|alias| one_line(alias)).collect::<Vec<_>>().join("; ")));
        }
        if let Some(description) = side.description.as_deref().filter(|description| !description.is_empty()) {
            lines.push(format!("Description: {}", one_line(description)));
        }
        if let Some(excerpt) = &side.excerpt {
            lines.push(format!("Excerpt from \"{}\": {}", one_line(&excerpt.title), excerpt.text));
        }
        lines.join("\n")
    };
    format!("{}\n\n{}\n\nAre A and B the same thing? Answer with the JSON object only.", block("CONCEPT A", a), block("CONCEPT B", b))
}

/// A name as a phrase to look for: folded, its words one space apart.
fn phrase(text: &str) -> String {
    format!(" {} ", script_words(&fold_accents(text)).collect::<Vec<_>>().join(" "))
}

/// A name or alias, as [`naming_score`] looks for it.
struct NameVariant {
    phrase: String,
    tokens: IndexSet<String>,
}

/// How well a piece of text names a concept: 2 when it has its name or an alias whole, else the largest share of one's words (0 to 1).
fn naming_score(piece: &str, variants: &[NameVariant]) -> f64 {
    let text = phrase(piece);
    let tokens = concept_name_tokens(piece);
    let mut best = 0.0_f64;
    for variant in variants {
        let name = variant.phrase.trim();
        // Without spaces between words, a name stands inside a longer run of letters ("広告" in "広告を出す").
        if !is_short_word(name) && text.contains(if is_spaceless(name) { name } else { &variant.phrase }) {
            return 2.0;
        }
        if variant.tokens.is_empty() {
            continue;
        }
        let hit = variant.tokens.iter().filter(|token| tokens.contains(*token)).count();
        best = best.max(hit as f64 / variant.tokens.len() as f64);
    }
    best
}

/// What [`concept_excerpt`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptExcerpt {
    pub text: String,
    /// 2: its name or an alias whole; else the share (0 to 1) of one's words.
    pub score: f64,
}

/// The part of an entry's body that best shows a concept (its name and aliases): the sentence (or line) that names it best (its name or an alias whole, else the
/// largest share of one's words; the first such), with what follows it, up to [`CONCEPT_CHECK_EXCERPT_CHARS`] characters, as one line; the body's start when no
/// sentence has any of its words (`score` 0).
pub fn concept_excerpt(body: &str, name: &str, aliases: &[String]) -> ConceptExcerpt {
    let names = std::iter::once(name).chain(aliases.iter().map(String::as_str));
    let variants: Vec<NameVariant> = names.map(|name| NameVariant { phrase: phrase(name), tokens: concept_name_tokens(name) }).collect();
    let pieces: Vec<String> =
        re!(r"(?<=[.!?])\s+|\n+").split(body).into_iter().map(one_line).filter(|piece| !piece.is_empty()).collect();
    let mut best = 0;
    let mut best_score = 0.0;
    for (i, piece) in pieces.iter().enumerate() {
        let score = naming_score(piece, &variants);
        if score > best_score {
            best = i;
            best_score = score;
        }
    }
    let mut text = String::new();
    for piece in pieces.iter().skip(best) {
        if str16::len(&text) >= CONCEPT_CHECK_EXCERPT_CHARS {
            break;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(piece);
    }
    if str16::len(&text) > CONCEPT_CHECK_EXCERPT_CHARS {
        text = format!("{} […]", str16::trim_end(&head_units(&text, CONCEPT_CHECK_EXCERPT_CHARS)));
    }
    ConceptExcerpt { text, score: best_score }
}

/// An entry's title and body, as excerpts read them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConceptEntryText {
    pub title: String,
    pub body: String,
}
/// Reads an entry; `None` when it is gone.
pub type ConceptEntryReader = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<ConceptEntryText>>>>;

/// What [`concept_excerpt_for`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptEntryExcerpt {
    pub title: String,
    pub text: String,
    pub score: f64,
}

/// A concept's excerpt: of its first [`CONCEPT_CHECK_EXCERPT_ENTRIES`] entries (in order), the one whose passage names it best ([`concept_excerpt`]; a tie keeps
/// the earlier entry). `None` when none of them can be read (a failed read counts as gone).
pub async fn concept_excerpt_for(name: &str, aliases: &[String], entry_ids: &[String], entry: &ConceptEntryReader) -> Option<ConceptEntryExcerpt> {
    let mut best: Option<ConceptEntryExcerpt> = None;
    for entry_id in entry_ids.iter().take(CONCEPT_CHECK_EXCERPT_ENTRIES) {
        let Ok(Some(found)) = entry(entry_id).await else { continue };
        let excerpt = concept_excerpt(&found.body, name, aliases);
        if best.as_ref().is_none_or(|best| excerpt.score > best.score) {
            best = Some(ConceptEntryExcerpt { title: found.title, text: excerpt.text, score: excerpt.score });
        }
        if best.as_ref().is_some_and(|best| best.score >= 2.0) {
            break;
        }
    }
    best
}

/// `None` when `value` is a valid answer, else why not (the worker is asked to answer again).
pub fn validate_concept_check_answer(value: &Value) -> Option<String> {
    let Some(record) = value.as_object() else {
        return Some("The answer must be a JSON object {\"same\": …, \"keep\": …, \"reason\": …}.".to_owned());
    };
    let extra: Vec<&str> = json::keys(record).into_iter().filter(|key| !matches!(*key, "same" | "keep" | "reason")).take(3).collect();
    if !extra.is_empty() {
        return Some(format!("The answer has keys it must not have ({}): only \"same\", \"keep\" and \"reason\".", extra.join(", ")));
    }
    if !record.get("same").is_some_and(Value::is_boolean) {
        return Some("\"same\" must be true or false.".to_owned());
    }
    if !matches!(record.get("keep").and_then(Value::as_str), Some("a" | "b")) {
        return Some("\"keep\" must be \"a\" or \"b\".".to_owned());
    }
    let Some(reason) = record.get("reason").and_then(Value::as_str).filter(|reason| !str16::trim(reason).is_empty()) else {
        return Some("\"reason\" must be a one-sentence string.".to_owned());
    };
    (str16::len(reason) > REASON_MAX).then(|| format!("\"reason\" must be at most {REASON_MAX} characters."))
}

rt::string_enum! {
    /// The side whose name a checker would keep.
    pub enum ConceptCheckKeep { A = "a", B = "b" }
}

/// What [`parse_concept_check_answer`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConceptCheckAnswer {
    pub same: bool,
    pub keep: ConceptCheckKeep,
    /// Trimmed.
    pub reason: String,
}

/// A validated answer, or `None` (bad JSON included).
pub fn parse_concept_check_answer(text: &str) -> Option<ConceptCheckAnswer> {
    let value = json::parse(text).ok()?;
    if validate_concept_check_answer(&value).is_some() {
        return None;
    }
    Some(ConceptCheckAnswer {
        same: json::get_bool(&value, &["same"])?,
        keep: ConceptCheckKeep::from_name(json::get_str(&value, &["keep"])?)?,
        reason: str16::trim(json::get_str(&value, &["reason"])?).to_owned(),
    })
}

/// What a concept-check task carries back with its answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConceptCheckPayload {
    pub a: String,
    pub b: String,
    pub r#type: String,
    pub name_a: String,
    pub name_b: String,
    pub similarity: f64,
    /// [`CONCEPT_CHECK_INPUT_VERSION`] when the task was written; `None` in an older build's task (1).
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub input_version: Option<i64>,
}

/// A task's payload; `None` for one this step did not write.
fn read_payload(value: &Value) -> Option<ConceptCheckPayload> {
    let text = |key: &str| json::get_str(value, &[key]).map(str::to_owned);
    let input_version = json::get_num(value, &["inputVersion"]).filter(|version| num::is_integer(*version) && *version >= 1.0);
    Some(ConceptCheckPayload {
        a: text("a")?,
        b: text("b")?,
        r#type: text("type")?,
        name_a: text("nameA")?,
        name_b: text("nameB")?,
        similarity: json::get_num(value, &["similarity"])?,
        input_version: Some(input_version.map_or(1, |version| version as i64)),
    })
}

/// A concept as its task shows it.
async fn side_of(concept: Rc<GraphConcept>, entry: ConceptEntryReader) -> ConceptCheckSide {
    let excerpt = concept_excerpt_for(concept.name(), &concept.aliases, &concept.entry_ids, &entry).await;
    ConceptCheckSide {
        r#type: concept.concept_type().to_owned(),
        name: concept.name().to_owned(),
        aliases: concept.aliases.clone(),
        description: concept.description.clone(),
        excerpt: excerpt.map(|excerpt| ConceptCheckExcerpt { title: excerpt.title, text: excerpt.text }),
    }
}

/// TS `Pick<KnowledgeConceptMerges, "checkState" | "recordCheck" | "onPlanned">`: what [`ConceptMergeCheckSource`] uses of the merges. An
/// `Rc<KnowledgeConceptMerges>` coerces to an `Rc` of it.
#[async_trait(?Send)]
pub trait ConceptCheckMerges {
    fn check_state(&self) -> Option<ConceptCheckState>;
    async fn record_check(&self, check: KnowledgeConceptMergeCheck) -> Result<()>;
    fn on_planned(&self, listener: Rc<dyn Fn()>) -> Subscription;
}

/// Options of [`ConceptMergeCheckSource::new`].
#[derive(Clone)]
pub struct ConceptMergeCheckSourceOptions {
    pub merges: Rc<dyn ConceptCheckMerges>,
    /// An entry's title and body (for excerpts).
    pub entry: ConceptEntryReader,
    /// The bars of a model (tests); default [`concept_check_bars_for`].
    pub bars: Option<Rc<dyn Fn(&str) -> Option<ConceptCheckBars>>>,
    /// [`CONCEPT_CHECK_MAX_PER_ROUND`] when `None`.
    pub limit: Option<usize>,
    /// Milliseconds since the epoch; `rt::time::now_ms` when `None`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub pause: Option<ConceptPause>,
}

/// The concept checks as a [`KnowledgeRoundTaskSource`] (see the module header).
pub struct ConceptMergeCheckSource {
    options: ConceptMergeCheckSourceOptions,
}
impl ConceptMergeCheckSource {
    pub fn new(options: ConceptMergeCheckSourceOptions) -> Self {
        Self { options }
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for ConceptMergeCheckSource {
    fn step(&self) -> &str {
        CONCEPT_CHECK_STEP
    }
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        let Some(state) = self.options.merges.check_state() else { return Ok(Vec::new()) };
        let bars = match &self.options.bars {
            Some(bars) => bars(&state.set.model_id),
            None => concept_check_bars_for(&state.set.model_id),
        };
        let Some(bars) = bars else { return Ok(Vec::new()) };
        let cap = self.options.limit.unwrap_or(CONCEPT_CHECK_MAX_PER_ROUND);
        let candidates = concept_check_candidates(ConceptCheckCandidatesInput {
            concepts: state.concepts,
            vectors: state.set.vectors.clone(),
            edges: state.edges,
            thresholds: state.thresholds,
            bars,
            rejected: state.rejected,
            checks: state.checks,
            canonical: state.canonical,
            // Items rounds gave up on are skipped below: the next ones take their place.
            limit: if options.skip.is_some() { usize::MAX } else { cap },
            pause: self.options.pause.clone(),
        })
        .await;
        let mut tasks = Vec::new();
        for ConceptCheckCandidate { a, b, similarity, .. } in candidates {
            if tasks.len() >= cap {
                break;
            }
            let sides = rt::promise::all_settled([&a, &b].map(|concept| side_of(concept.clone(), self.options.entry.clone()))).await;
            let [side_a, side_b] = sides.as_slice() else { continue };
            let payload = ConceptCheckPayload {
                a: a.id().to_owned(),
                b: b.id().to_owned(),
                r#type: a.concept_type().to_owned(),
                name_a: a.name().to_owned(),
                name_b: b.name().to_owned(),
                similarity: num::round(similarity * 10_000.0) / 10_000.0,
                input_version: Some(CONCEPT_CHECK_INPUT_VERSION),
            };
            let task = KnowledgeRoundTask {
                label: format!("{CONCEPT_CHECK_STEP} {} {}", a.id(), b.id()),
                system: CONCEPT_CHECK_SYSTEM.to_owned(),
                user: concept_check_input(side_a, side_b),
                payload: json::to_value(&payload),
            };
            if !options.skip.as_ref().is_some_and(|skip| skip(&task)) {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }
    fn validate(&self, value: &Value, _payload: &Value) -> Option<String> {
        validate_concept_check_answer(value)
    }
    /// An answer that does not validate, or a payload it did not write, is ignored.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        let (Some(task), Some(parsed)) = (read_payload(payload), parse_concept_check_answer(answer)) else { return Ok(()) };
        let keep = match parsed.keep {
            ConceptCheckKeep::A => &task.a,
            ConceptCheckKeep::B => &task.b,
        };
        let now = self.options.now.as_ref().map_or_else(rt::time::now_ms, |now| now());
        let check = KnowledgeConceptMergeCheck {
            keep: Some(keep.clone()),
            a: task.a,
            b: task.b,
            r#type: task.r#type,
            name_a: task.name_a,
            name_b: task.name_b,
            same: parsed.same,
            reason: parsed.reason,
            similarity: task.similarity,
            checked_at: rt::date::iso(now),
            input_version: Some(task.input_version.unwrap_or(1)),
            extra: Default::default(),
        };
        self.options.merges.record_check(check).await
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.options.merges.on_planned(listener))
    }
}
