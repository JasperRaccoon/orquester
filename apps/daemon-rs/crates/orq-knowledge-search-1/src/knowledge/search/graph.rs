//! Port of apps/daemon/src/knowledge/search/graph.ts
use super::bm25::{Bm25Field, Bm25Index};
use super::concept_families::{KnowledgeConceptFamilyLookup, family_words};
use super::concept_merges::common_name_words;
use super::contradictions::{ContradictionGraph, is_survey_entry};
use super::same_question::{SameQuestion, SameQuestionConcept, same_question_by_vectors, same_question_with_families};
use super::visibility::{KnowledgeScope, entry_in_scope, visible_collections};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    KNOWLEDGE_GRAPH_MAX_NODES, KnowledgeConcept, KnowledgeConceptAttribute, KnowledgeConceptNeighbor, KnowledgeConceptRef, KnowledgeEdge,
    KnowledgeEntryMeta, KnowledgeGraphNode, KnowledgeGraphResponse, KnowledgeGraphTotals, KnowledgeSimilarConcept,
};
use orq_config_3::config_pkg::{KnowledgeConceptMergeRecord, is_knowledge_entry_id};
use orq_knowledge_linking_1::knowledge::ports::KnowledgeGraphPort;
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::search::text::tokenize;
use rt::console::console;
use rt::crypto::{self, Hash};
use rt::events::Subscription;
use rt::json::Value;
use rt::{Result, fs, intl, json, num, path, re, sort, str16};
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::{Bound, Deref};
use std::rc::{Rc, Weak};

/// A concept as held in memory: the contract's fields (it derefs to them) plus the entries it came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConcept {
    pub concept: KnowledgeConcept,
    /// Entry ids from the node's `source_files` (only files named `<entryId>.md`).
    pub entry_ids: Vec<String>,
    /// Set on a concept other concepts were merged into. A scoped caller is shown only what the sources a visible
    /// entry backs say (their names, descriptions, attributes, aliases, confidence): the fields above are the unions, read by unscoped callers
    /// only.
    pub merge: Option<GraphConceptMerge>,
}
impl GraphConcept {
    pub fn id(&self) -> &str {
        &self.concept.concept_ref.id
    }
    pub fn name(&self) -> &str {
        &self.concept.concept_ref.name
    }
    /// Its `type`.
    pub fn concept_type(&self) -> &str {
        &self.concept.concept_ref.r#type
    }
}
impl Deref for GraphConcept {
    type Target = KnowledgeConcept;
    fn deref(&self) -> &KnowledgeConcept {
        &self.concept
    }
}

/// [`GraphConcept::merge`]: every concept of the merge as myKG wrote it, the kept one first, each with the entries it came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConceptMerge {
    pub id: String,
    pub sources: Vec<Rc<GraphConceptSource>>,
}

/// One concept of a merge as myKG wrote it: what it brought (it derefs to it), and the entries behind it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphConceptSource {
    pub concept: KnowledgeConcept,
    pub entry_ids: Vec<String>,
}
impl GraphConceptSource {
    pub fn id(&self) -> &str {
        &self.concept.concept_ref.id
    }
    pub fn name(&self) -> &str {
        &self.concept.concept_ref.name
    }
}
impl Deref for GraphConceptSource {
    type Target = KnowledgeConcept;
    fn deref(&self) -> &KnowledgeConcept {
        &self.concept
    }
}

/// One of myKG's edges a merged-graph edge stands for (a merge folds repeated edges into one).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEdgeSource {
    pub id: String,
    /// Its ends as myKG wrote them, before merges.
    pub from: String,
    pub to: String,
    pub confidence: f64,
    pub entry_ids: Option<Vec<String>>,
    pub context: Option<String>,
}

/// An edge as held in memory (it derefs to the contract's fields).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GraphEdge {
    pub edge: KnowledgeEdge,
    /// Entry ids from the edge's `source_files`, or `None` when the edge carries no provenance at all (then it is visible iff both ends, as
    /// myKG wrote them, are). An edge whose files map to no entry has an empty list and is never visible.
    pub entry_ids: Option<Vec<String>>,
    /// myKG's `context` attribute of a `contradicts` edge (what the two disagree on); `None` otherwise.
    pub context: Option<String>,
    /// Set when a merge re-pointed this edge or folded repeated ones into it: each edge of myKG's with its own ends and provenance, so a scoped
    /// caller gets the id, confidence and context of the ones it can see only (the fields above are the first one's id and the unions).
    pub sources: Option<Vec<GraphEdgeSource>>,
}
impl Deref for GraphEdge {
    type Target = KnowledgeEdge;
    fn deref(&self) -> &KnowledgeEdge {
        &self.edge
    }
}

/// A merge the overlay applies (`concept-merges.json`): `merged` concepts of `type` folded into `into`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptMergeOverlay {
    pub id: String,
    pub r#type: String,
    pub into: String,
    pub merged: Vec<String>,
    pub similarity: f64,
    pub created_at: String,
}
impl From<&KnowledgeConceptMergeRecord> for ConceptMergeOverlay {
    fn from(record: &KnowledgeConceptMergeRecord) -> Self {
        Self {
            id: record.id.clone(),
            r#type: record.r#type.clone(),
            into: record.into.clone(),
            merged: record.merged.clone(),
            similarity: record.similarity,
            created_at: record.created_at.clone(),
        }
    }
}

/// A merge in effect on the current graph: only its concepts that exist (at least one folded one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectiveConceptMerge {
    pub id: String,
    pub r#type: String,
    pub into: KnowledgeConceptRef,
    pub merged: Vec<KnowledgeConceptRef>,
    pub similarity: f64,
    pub created_at: String,
}

/// A concept (by the graph's id) and how close it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SimilarConceptHit {
    pub id: String,
    pub similarity: f64,
}

/// Similar concepts of a concept (by meaning), best first; ids of concepts in the current graph.
pub type SimilarConceptsProvider = Rc<dyn Fn(&str) -> Vec<SimilarConceptHit>>;
/// Where [`KnowledgeGraph::backing_concepts`] reads from.
pub type BackingConceptsProvider = Rc<dyn Fn(&str) -> Rc<[String]>>;
/// Two concepts' cosine from a calibrated model's concept vectors; `None` when either has none.
pub type ConceptSimilarityProvider = Rc<dyn Fn(&str, &str) -> Option<f64>>;

/// myKG's graph as read, before the merge overlay: valid concepts and edges only.
#[derive(Default)]
struct BaseGraph {
    concepts: IndexMap<String, Rc<GraphConcept>>,
    edges: Rc<[Rc<GraphEdge>]>,
}

#[derive(Default)]
struct Snapshot {
    concepts: IndexMap<String, Rc<GraphConcept>>,
    edges: Rc<[Rc<GraphEdge>]>,
    adjacency: HashMap<String, Vec<Rc<GraphEdge>>>,
    entry_concepts: HashMap<String, Rc<[String]>>,
    /// Unmerged concepts by id; a merged concept per source ([`source_key`]).
    bm25: Bm25Index,
    /// BM25 keys beyond one per concept (a search asks for that many more, then folds sources).
    extra_search_keys: usize,
    /// Folded concept id → the concept it was merged into.
    merged_into: HashMap<String, String>,
    merges: Rc<[EffectiveConceptMerge]>,
}
impl Snapshot {
    fn canonical<'a>(&'a self, id: &'a str) -> &'a str {
        self.merged_into.get(id).map_or(id, String::as_str)
    }
    fn concepts_of(&self, entry_id: &str) -> Rc<[String]> {
        self.entry_concepts.get(entry_id).cloned().unwrap_or_default()
    }
}

/// Similar concepts a concept detail lists.
const SIMILAR_CONCEPTS_LIMIT: usize = 5;
/// A name of at most this many words is short: its vector says little more than its type, so "TikTok" (Channel) scores 0.95–0.96 against ChatGPT,
/// Snapchat and iOS. Two concepts one of which is short are listed as similar only when their names are related ([`names_related`]) or their
/// similarity is at least [`SHORT_NAME_SIMILAR_MIN`].
const SHORT_NAME_WORDS: usize = 3;
/// 4,161 real concepts: 4,543 similar pairs with a short name, 2,287 with no related name; 347 of those at 0.95 or more, nearly all siblings (Statsig ~
/// Optimizely 0.984, Supabase ~ Convex 0.984, Reddit ~ Google 0.957); 3 at 0.985 or more (GBRAID ~ WBRAID 0.994).
const SHORT_NAME_SIMILAR_MIN: f64 = 0.985;
/// Two longer names that are not related ([`names_related`]) are listed as similar only at or above this: on the live graph, pairs sharing no topic
/// word were nearly all look-alikes, the highest at 0.963, none at 0.97.
const SIMILAR_UNRELATED_MIN: f64 = 0.97;

/// `ke_xxx.md`, `input/ke_xxx.md`, `session_a/ke_xxx.md`, `ke_xxx.md::3` → `ke_xxx`.
fn entry_id_of_source_file(source_file: &str) -> Option<String> {
    let file = source_file.split("::").next().unwrap_or_default().replace('\\', "/");
    let file = path::basename(&file);
    let stem = file.strip_suffix(".md").unwrap_or(&file);
    is_knowledge_entry_id(stem).then(|| stem.to_owned())
}

/// `None` only when the record carries no `source_files` list at all; an empty list is empty.
fn entry_ids_of(source_files: Option<&Value>) -> Option<Vec<String>> {
    let files = source_files?.as_array()?;
    let ids: IndexSet<String> = files.iter().filter_map(Value::as_str).flat_map(|file| file.split('|')).filter_map(entry_id_of_source_file).collect();
    Some(ids.into_iter().collect())
}

fn confidence_of(value: Option<&Value>) -> f64 {
    let n = value.map_or(f64::NAN, num::number_value);
    if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 }
}

fn attribute_text(value: &Value) -> Option<String> {
    match value {
        Value::Null | Value::Object(_) => None,
        Value::String(text) => json::non_empty(Some(str16::trim(text))).map(str::to_owned),
        Value::Number(_) | Value::Bool(_) => Some(json::string(value)),
        Value::Array(values) => {
            let parts: Vec<String> = values.iter().filter_map(attribute_text).collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        }
    }
}

/// The attribute's `{value, confidence}` with a text value, or `None` (myKG writes nulls for unknown attributes).
fn attribute_of(raw: &Value) -> Option<KnowledgeConceptAttribute> {
    if let Some(value) = raw.as_object().and_then(|raw| raw.get("value")) {
        let confidence = raw.get("confidence").filter(|confidence| !confidence.is_null());
        return Some(KnowledgeConceptAttribute { value: attribute_text(value)?, confidence: confidence.map_or(0.5, |confidence| confidence_of(Some(confidence))) });
    }
    Some(KnowledgeConceptAttribute { value: attribute_text(raw)?, confidence: 0.5 })
}

fn parse_concept(node: &Value) -> Option<GraphConcept> {
    let node = node.as_object()?;
    let id = json::non_empty(node.get("id")?.as_str())?;
    let r#type = node.get("type")?.as_str()?;
    let raw_attributes: Vec<(String, &Value)> = match node.get("attributes") {
        Some(Value::Object(attributes)) => attributes.iter().map(|(key, value)| (key.clone(), value)).collect(),
        Some(Value::Array(attributes)) => attributes.iter().enumerate().map(|(i, value)| (i.to_string(), value)).collect(),
        _ => Vec::new(),
    };
    let mut attributes: IndexMap<String, KnowledgeConceptAttribute> = IndexMap::new();
    let mut name: Option<String> = None;
    let mut description: Option<String> = None;
    for (key, value) in raw_attributes {
        let Some(attribute) = attribute_of(value) else { continue };
        match key.as_str() {
            "name" => name = Some(attribute.value),
            "description" => description = Some(attribute.value),
            _ => {
                attributes.insert(key, attribute);
            }
        }
    }
    if let Some(text) = json::non_empty(node.get("description").and_then(Value::as_str).map(str16::trim)) {
        description = Some(text.to_owned());
    }
    let aliases = node.get("aliases").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let aliases = aliases.filter(|alias| !str16::trim(alias).is_empty() && !is_machine_slug(alias, r#type)).map(str::to_owned).collect();
    Some(GraphConcept {
        concept: KnowledgeConcept {
            concept_ref: KnowledgeConceptRef { id: id.to_owned(), name: name.unwrap_or_else(|| id.to_owned()), r#type: r#type.to_owned() },
            confidence: confidence_of(node.get("confidence")),
            description,
            aliases,
            attributes,
        },
        entry_ids: entry_ids_of(node.get("source_files")).unwrap_or_default(),
        merge: None,
    })
}

fn parse_edge(edge: &Value) -> Option<GraphEdge> {
    let text = |key: &str| edge.get(key).and_then(Value::as_str).map(str::to_owned);
    let (id, r#type, from, to) = (text("id")?, text("type")?, text("from")?, text("to")?);
    let context = if r#type == "contradicts" { edge.get("attributes").and_then(|attributes| attributes.get("context")).and_then(attribute_of) } else { None };
    Some(GraphEdge {
        edge: KnowledgeEdge { id, r#type, from, to, confidence: confidence_of(edge.get("confidence")) },
        entry_ids: entry_ids_of(edge.get("source_files")),
        context: context.map(|context| context.value),
        sources: None,
    })
}

async fn read_jsonl(path: &str, logger: &dyn KnowledgeLogger, what: &str, digest: &mut Hash) -> Result<Vec<Value>> {
    let text = fs::read_file_to_string(path).await?;
    digest.push(format!("{}\0", str16::len(&text)));
    digest.push(&text);
    let mut out = Vec::new();
    let mut bad = 0;
    for line in text.split('\n') {
        if str16::trim(line).is_empty() {
            continue;
        }
        match json::parse(line) {
            Ok(value) => out.push(value),
            Err(_) => bad += 1,
        }
    }
    if bad > 0 {
        logger.warn(&format!("knowledge: skipped {bad} unreadable line(s) in {what}"));
    }
    Ok(out)
}

async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok_and(|stats| stats.is_file())
}

/// myKG's records parsed: the valid concepts and the edges between them, and how many records were skipped.
fn parse_graph(nodes: &[Value], edges: &[Value]) -> (BaseGraph, usize) {
    let mut skipped = 0;
    let mut concepts: IndexMap<String, Rc<GraphConcept>> = IndexMap::new();
    for raw in nodes {
        match parse_concept(raw).filter(|concept| !concepts.contains_key(concept.id())) {
            Some(concept) => {
                concepts.insert(concept.id().to_owned(), Rc::new(concept));
            }
            None => skipped += 1,
        }
    }
    let mut edge_list: Vec<Rc<GraphEdge>> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw in edges {
        // myKG can leave an endpoint unresolved (an id no node has); such an edge is not a link.
        let edge = parse_edge(raw).filter(|edge| {
            !seen.contains(&edge.id) && edge.from != edge.to && concepts.contains_key(&edge.from) && concepts.contains_key(&edge.to)
        });
        let Some(edge) = edge else {
            skipped += 1;
            continue;
        };
        seen.insert(edge.id.clone());
        edge_list.push(Rc::new(edge));
    }
    (BaseGraph { concepts, edges: edge_list.into() }, skipped)
}

fn union_ids<'a>(lists: impl IntoIterator<Item = &'a Vec<String>>) -> Vec<String> {
    lists.into_iter().flatten().collect::<IndexSet<_>>().into_iter().cloned().collect()
}

/// Whether a name is a machine slug with the shape of a myKG id of this type ("person-personematotaro": the name of a Person myKG gave none,
/// folded in by a merge): never shown as an alias.
pub fn is_machine_slug(name: &str, r#type: &str) -> bool {
    let text = str16::trim(name);
    text.strip_prefix(&r#type.to_lowercase()).is_some_and(|rest| rest.starts_with('-')) && re!(r"^[a-z0-9]+(?:-[a-z0-9]+)+$").test(text)
}

/// A name compared without case, accents, spaces or punctuation.
fn squashed(name: &str) -> String {
    if name.is_ascii() {
        return name.bytes().filter(u8::is_ascii_alphanumeric).map(|byte| char::from(byte.to_ascii_lowercase())).collect();
    }
    let folded = re!(r"\p{M}+", "gu").replace(&str16::nfkd(name), "").to_lowercase();
    re!(r"[^\p{L}\p{N}]+", "gu").replace(&folded, "")
}

/// A name as a Person's names and entries' authors are compared: no case, accents, spaces or punctuation (a leading "@" among it).
fn person_key(value: Option<&str>) -> Option<String> {
    Some(squashed(value?)).filter(|key| str16::len(key) >= 2)
}

/// What names a Person ([`person_author_keys`]): its names and handles as compared.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonAuthorKeys {
    pub names: IndexSet<String>,
    pub handles: IndexSet<String>,
}

/// A Person's names and handles (every source of a merge): its `handle` attribute, a handle-shaped name or alias, and its names and aliases;
/// machine slugs ("person-personematotaro") are no names.
pub fn person_author_keys(person: &GraphConcept) -> PersonAuthorKeys {
    let mut keys = PersonAuthorKeys::default();
    let sources: Vec<&KnowledgeConcept> = match &person.merge {
        Some(merge) => merge.sources.iter().map(|source| &source.concept).collect(),
        None => vec![&person.concept],
    };
    for source in sources {
        keys.handles.extend(person_key(source.attributes.get("handle").map(|handle| handle.value.as_str())));
        for name in std::iter::once(&source.concept_ref.name).chain(&source.aliases) {
            if *name == source.concept_ref.id || is_machine_slug(name, person.concept_type()) {
                continue;
            }
            let Some(key) = person_key(Some(name)) else { continue };
            // A handle-shaped name.
            if re!(r"^@?[A-Za-z0-9_.-]{3,}$").test(str16::trim(name)) {
                keys.handles.insert(key.clone());
            }
            keys.names.insert(key);
        }
    }
    keys
}

/// Whether a Person wrote an entry: its handle is one of the Person's handles, or its author one of the Person's names or handles unless the
/// entry's handle is another one (a different account under the same display name is someone else).
pub fn authored_by_person(meta: &KnowledgeEntryMeta, keys: &PersonAuthorKeys) -> bool {
    if let Some(handle) = person_key(meta.handle.as_deref()) {
        if keys.handles.contains(&handle) {
            return true;
        }
        if !keys.handles.is_empty() {
            return false;
        }
    }
    person_key(meta.author.as_deref()).is_some_and(|author| keys.names.contains(&author) || keys.handles.contains(&author))
}

/// Names folded in become aliases of the kept concept: case-insensitively distinct, never its own name nor a machine slug.
fn union_aliases<'a>(name: &str, r#type: &str, names: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut seen = HashSet::from([str16::trim(name).to_lowercase()]);
    let mut out = Vec::new();
    for alias in names {
        let key = str16::trim(alias).to_lowercase();
        if key.is_empty() || seen.contains(&key) || is_machine_slug(alias, r#type) {
            continue;
        }
        seen.insert(key);
        out.push(alias.clone());
    }
    out
}

/// What a merged concept says, from these of its sources (the visible ones, in merge order: the kept concept first; at least one): the first one's id and
/// name, the highest confidence, the first description, the attributes (an earlier source's win), and every other name and alias as aliases.
fn combine_sources(first: &GraphConceptSource, sources: &[Rc<GraphConceptSource>]) -> KnowledgeConcept {
    let mut attributes = IndexMap::new();
    for source in sources.iter().rev() {
        attributes.extend(source.attributes.iter().map(|(key, value)| (key.clone(), value.clone())));
    }
    let others = sources.iter().skip(1).flat_map(|source| std::iter::once(&source.concept.concept_ref.name).chain(&source.aliases));
    KnowledgeConcept {
        concept_ref: first.concept_ref.clone(),
        confidence: sources.iter().fold(f64::NEG_INFINITY, |most, source| most.max(source.confidence)),
        description: sources.iter().find_map(|source| source.description.clone()),
        aliases: union_aliases(first.name(), &first.concept_ref.r#type, first.aliases.iter().chain(others)),
        attributes,
    }
}

/// An edge source as it stands alone.
fn edge_source_of(edge: &GraphEdge) -> GraphEdgeSource {
    GraphEdgeSource {
        id: edge.id.clone(),
        from: edge.from.clone(),
        to: edge.to.clone(),
        confidence: edge.confidence,
        entry_ids: edge.entry_ids.clone(),
        context: edge.context.clone(),
    }
}

/// What [`apply_concept_merges`] makes of a graph.
struct MergedGraph {
    concepts: IndexMap<String, Rc<GraphConcept>>,
    edges: Rc<[Rc<GraphEdge>]>,
    merged_into: HashMap<String, String>,
    effective: Vec<EffectiveConceptMerge>,
}

/// The merge overlay over myKG's graph: each merge whose kept concept exists folds in its other concepts that exist
/// (same type, not claimed by an earlier merge). The kept concept gets the union of their entries, their names and aliases as aliases, and its edges;
/// edges are re-pointed, and self-loops and repeated (type, from, to) edges dropped.
fn apply_concept_merges(base: &BaseGraph, merges: &[ConceptMergeOverlay]) -> MergedGraph {
    let mut claimed: HashSet<&str> = HashSet::new();
    let mut merged_into: HashMap<String, String> = HashMap::new();
    let mut effective: Vec<EffectiveConceptMerge> = Vec::new();
    let mut replaced: HashMap<&str, Rc<GraphConcept>> = HashMap::new();
    for merge in merges {
        let Some(keep) = base.concepts.get(&merge.into) else { continue };
        if keep.concept_type() != merge.r#type || claimed.contains(keep.id()) {
            continue;
        }
        let mut members: IndexMap<&str, &Rc<GraphConcept>> = IndexMap::new();
        for id in &merge.merged {
            let Some(member) = base.concepts.get(id) else { continue };
            if member.concept_type() == merge.r#type && !claimed.contains(id.as_str()) && member.id() != keep.id() {
                members.insert(member.id(), member);
            }
        }
        if members.is_empty() {
            continue;
        }
        claimed.insert(keep.id());
        for id in members.keys() {
            claimed.insert(id);
            merged_into.insert((*id).to_owned(), keep.id().to_owned());
        }
        let sources: Vec<Rc<GraphConceptSource>> = std::iter::once(keep)
            .chain(members.values().copied())
            .map(|concept| Rc::new(GraphConceptSource { concept: concept.concept.clone(), entry_ids: concept.entry_ids.clone() }))
            .collect();
        let combined = GraphConcept {
            concept: combine_sources(&sources[0], &sources),
            entry_ids: union_ids(sources.iter().map(|source| &source.entry_ids)),
            merge: Some(GraphConceptMerge { id: merge.id.clone(), sources }),
        };
        replaced.insert(keep.id(), Rc::new(combined));
        effective.push(EffectiveConceptMerge {
            id: merge.id.clone(),
            r#type: merge.r#type.clone(),
            into: keep.concept_ref.clone(),
            merged: members.values().map(|member| member.concept_ref.clone()).collect(),
            similarity: merge.similarity,
            created_at: merge.created_at.clone(),
        });
    }
    if effective.is_empty() {
        return MergedGraph { concepts: base.concepts.clone(), edges: base.edges.clone(), merged_into, effective };
    }
    let kept = base.concepts.iter().filter(|(id, _)| !merged_into.contains_key(*id));
    let concepts = kept.map(|(id, concept)| (id.clone(), replaced.get(id.as_str()).unwrap_or(concept).clone())).collect();
    let mut edges: IndexMap<(String, String, String), Rc<GraphEdge>> = IndexMap::new();
    for edge in base.edges.iter() {
        let from = merged_into.get(&edge.from).unwrap_or(&edge.from).clone();
        let to = merged_into.get(&edge.to).unwrap_or(&edge.to).clone();
        if from == to {
            continue;
        }
        let key = (edge.r#type.clone(), from, to);
        if let Some(same) = edges.get_mut(&key) {
            // One edge for the pair: the first's id, every source. Each source keeps its own ends and provenance: a scoped caller sees only the
            // visible ones'.
            let same = Rc::make_mut(same);
            let mut sources = same.sources.take().unwrap_or_else(|| vec![edge_source_of(same)]);
            sources.push(edge_source_of(edge));
            same.sources = Some(sources);
            same.entry_ids = match (&same.entry_ids, &edge.entry_ids) {
                (Some(ours), Some(theirs)) => Some(union_ids([ours, theirs])),
                _ => None,
            };
            same.edge.confidence = same.confidence.max(edge.confidence);
            if same.context.is_none() {
                same.context = edge.context.clone();
            }
            continue;
        }
        let mut next = edge.clone();
        if key.1 != edge.from || key.2 != edge.to {
            let next = Rc::make_mut(&mut next);
            next.sources = Some(vec![edge_source_of(edge)]);
            (next.edge.from, next.edge.to) = (key.1.clone(), key.2.clone());
        }
        edges.insert(key, next);
    }
    MergedGraph { concepts, edges: edges.into_values().collect(), merged_into, effective }
}

/// Build a snapshot from myKG's parsed graph and the merge overlay.
fn build_graph_snapshot(base: &BaseGraph, merges: &[ConceptMergeOverlay]) -> Snapshot {
    let MergedGraph { concepts, edges, merged_into, effective } = apply_concept_merges(base, merges);
    let mut adjacency: HashMap<String, Vec<Rc<GraphEdge>>> = HashMap::new();
    for edge in edges.iter() {
        for end in [&edge.from, &edge.to] {
            adjacency.entry(end.clone()).or_default().push(edge.clone());
        }
    }
    let mut entry_concepts: HashMap<String, Vec<String>> = HashMap::new();
    let mut bm25 = Bm25Index::new();
    let mut extra_search_keys = 0;
    for concept in concepts.values() {
        for entry_id in &concept.entry_ids {
            entry_concepts.entry(entry_id.clone()).or_default().push(concept.id().to_owned());
        }
        if let Some(merge) = &concept.merge {
            // Each source on its own: a scoped search matches only what a source it can see says.
            for (index, source) in merge.sources.iter().enumerate() {
                bm25.add(&source_key(concept.id(), index), &concept_fields(source));
            }
            extra_search_keys += merge.sources.len() - 1;
        } else {
            bm25.add(concept.id(), &concept_fields(concept));
        }
    }
    let entry_concepts = entry_concepts.into_iter().map(|(entry_id, list)| (entry_id, list.into())).collect();
    Snapshot { concepts, edges, adjacency, entry_concepts, bm25, extra_search_keys, merged_into, merges: effective.into() }
}

fn concept_fields(concept: &KnowledgeConcept) -> [Bm25Field; 4] {
    let values: Vec<&str> = concept.attributes.values().map(|attribute| attribute.value.as_str()).collect();
    [
        Bm25Field { tokens: tokenize(&concept.concept_ref.name), weight: 3.0 },
        Bm25Field { tokens: tokenize(&concept.aliases.join(" ")), weight: 2.0 },
        Bm25Field { tokens: tokenize(&values.join(" ")), weight: 1.0 },
        Bm25Field { tokens: tokenize(concept.description.as_deref().unwrap_or("")), weight: 1.0 },
    ]
}

/// The BM25 key of one source of a merged concept (an unmerged concept's key is its id).
fn source_key(concept_id: &str, index: usize) -> String {
    format!("{concept_id}\0{index}")
}

/// Visibility of one request over one snapshot, memoized: an entry is visible iff it exists in the store and is in scope; a concept iff at least one of
/// its entries is visible; an edge iff both ends are visible and one of myKG's edges behind it is ([`View::edge_backed`]). Concept ids are the graph's
/// own.
struct View {
    snapshot: Rc<Snapshot>,
    get_meta: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    scope: KnowledgeScope,
    entries: Memo<bool>,
    concepts: Memo<bool>,
    degrees: Memo<usize>,
    concept_entries: Memo<Rc<[String]>>,
    sources: Memo<Rc<[Rc<GraphConceptSource>]>>,
    presented: Memo<Rc<KnowledgeConcept>>,
    surveys: Memo<bool>,
    /// A Person's names and handles by its id (`None`: not a Person).
    authors: Memo<Option<Rc<PersonAuthorKeys>>>,
}

/// What was worked out once per id.
struct Memo<T>(RefCell<HashMap<String, T>>);
impl<T> Default for Memo<T> {
    fn default() -> Self {
        Self(RefCell::default())
    }
}
impl<T: Clone> Memo<T> {
    fn get(&self, id: &str, compute: impl FnOnce() -> T) -> T {
        if let Some(known) = self.0.borrow().get(id) {
            return known.clone();
        }
        let value = compute();
        self.0.borrow_mut().insert(id.to_owned(), value.clone());
        value
    }
}

impl View {
    fn new(snapshot: Rc<Snapshot>, get_meta: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>, scope: KnowledgeScope) -> Self {
        Self {
            snapshot,
            get_meta,
            scope,
            entries: Memo::default(),
            concepts: Memo::default(),
            degrees: Memo::default(),
            concept_entries: Memo::default(),
            sources: Memo::default(),
            presented: Memo::default(),
            surveys: Memo::default(),
            authors: Memo::default(),
        }
    }

    fn entry(&self, id: &str) -> bool {
        self.entries.get(id, || (self.get_meta)(id).is_some_and(|meta| entry_in_scope(&meta, &self.scope)))
    }

    fn concept(&self, id: &str) -> bool {
        self.concepts.get(id, || self.snapshot.concepts.get(id).is_some_and(|concept| self.any_entry(&concept.entry_ids)))
    }

    fn any_entry(&self, entry_ids: &[String]) -> bool {
        entry_ids.iter().any(|entry_id| self.entry(entry_id))
    }

    fn edge(&self, edge: &GraphEdge) -> bool {
        self.concept(&edge.from)
            && self.concept(&edge.to)
            && match &edge.sources {
                Some(sources) => sources.iter().any(|source| self.edge_backed(&source.from, &source.to, source.entry_ids.as_deref())),
                None => self.edge_backed(&edge.from, &edge.to, edge.entry_ids.as_deref()),
            }
    }

    /// Whether one of myKG's edges is visible: a visible entry backs it or, without provenance, both ends myKG gave it are visible (a merge into a
    /// visible concept shows no link of a hidden one).
    fn edge_backed(&self, from: &str, to: &str, entry_ids: Option<&[String]>) -> bool {
        entry_ids.map_or_else(|| self.resolve(from).is_some() && self.resolve(to).is_some(), |entry_ids| self.any_entry(entry_ids))
    }

    /// The sources of a visible merged concept that a visible entry backs, in merge order (the kept concept first when it is one of them); `None` for an
    /// unmerged concept.
    fn visible_sources(&self, concept_id: &str) -> Option<Rc<[Rc<GraphConceptSource>]>> {
        let merge = self.snapshot.concepts.get(concept_id)?.merge.as_ref()?;
        Some(self.sources.get(concept_id, || merge.sources.iter().filter(|source| self.any_entry(&source.entry_ids)).cloned().collect()))
    }

    /// A visible concept as this scope sees it: a merged one says only what its visible sources say, under the first one's id and name (the kept
    /// concept's while one of its own entries is visible, else a visible folded concept's: a hidden concept is never named). `None` when not visible.
    fn present(&self, concept_id: &str) -> Option<Rc<KnowledgeConcept>> {
        if !self.concept(concept_id) {
            return None;
        }
        let concept = self.snapshot.concepts.get(concept_id)?;
        Some(self.presented.get(concept_id, || {
            let sources = self.visible_sources(concept_id).unwrap_or_default();
            Rc::new(sources.first().map_or_else(|| concept.concept.clone(), |first| combine_sources(first, &sources)))
        }))
    }

    /// The id a visible concept goes by in this scope (see [`Self::present`]).
    fn shown_id(&self, concept_id: &str) -> String {
        self.present(concept_id).map_or_else(|| concept_id.to_owned(), |shown| shown.concept_ref.id.clone())
    }

    /// A visible concept's ref as this scope sees it.
    fn concept_ref(&self, concept_id: &str) -> Option<KnowledgeConceptRef> {
        self.present(concept_id).map(|shown| shown.concept_ref.clone())
    }

    /// The other visible sources of a merged concept shown as `shown_id` (a folded concept shows only when a visible entry backs it).
    fn other_sources(&self, concept_id: &str, shown_id: &str) -> Vec<KnowledgeConceptRef> {
        let sources = self.visible_sources(concept_id).unwrap_or_default();
        sources.iter().filter(|source| source.id() != shown_id).map(|source| source.concept_ref.clone()).collect()
    }

    /// The concept a requested id names in this scope: a folded concept's id answers the concept it was merged into, but only while it is one of that
    /// concept's visible sources (a hidden source's id names nothing). `None` when nothing visible goes by it.
    fn resolve(&self, requested: &str) -> Option<String> {
        let id = self.snapshot.canonical(requested);
        if !self.concept(id) || self.visible_sources(id).is_some_and(|sources| !sources.iter().any(|source| source.id() == requested)) {
            return None;
        }
        Some(id.to_owned())
    }

    /// An edge as this scope sees it: its ends by the ids they go by here; for a folded edge, the id, confidence and `contradicts` context of its
    /// visible sources ([`Self::edge_backed`]). `from`/`to` stay the graph's own ids when `internal_ends` (callers that walk the graph further).
    fn present_edge(&self, edge: &GraphEdge, internal_ends: bool) -> GraphEdge {
        let shown_end = |end: &String| if internal_ends { end.clone() } else { self.shown_id(end) };
        let (from, to) = (shown_end(&edge.from), shown_end(&edge.to));
        let visible = |source: &&GraphEdgeSource| self.edge_backed(&source.from, &source.to, source.entry_ids.as_deref());
        let sources: Vec<&GraphEdgeSource> = edge.sources.iter().flatten().filter(visible).collect();
        let r#type = edge.r#type.clone();
        let entry_ids = edge.entry_ids.clone();
        let Some(first) = sources.first() else {
            let edge_fields = KnowledgeEdge { id: edge.id.clone(), r#type, from, to, confidence: edge.confidence };
            return GraphEdge { edge: edge_fields, entry_ids, context: edge.context.clone(), sources: None };
        };
        let confidence = sources.iter().fold(f64::NEG_INFINITY, |most, source| most.max(source.confidence));
        GraphEdge {
            edge: KnowledgeEdge { id: first.id.clone(), r#type, from, to, confidence },
            entry_ids,
            context: sources.iter().find_map(|source| source.context.clone()),
            sources: None,
        }
    }

    fn visible_edges(&self, concept_id: &str) -> impl Iterator<Item = &Rc<GraphEdge>> {
        self.snapshot.adjacency.get(concept_id).into_iter().flatten().filter(|edge| self.edge(edge))
    }

    fn degree(&self, concept_id: &str) -> usize {
        self.degrees.get(concept_id, || self.visible_edges(concept_id).count())
    }

    fn entries_of(&self, concept_id: &str) -> Rc<[String]> {
        self.concept_entries.get(concept_id, || {
            let entry_ids = self.snapshot.concepts.get(concept_id).into_iter().flat_map(|concept| &concept.entry_ids);
            entry_ids.filter(|id| self.entry(id)).cloned().collect()
        })
    }

    /// Whether an entry surveys others rather than claiming ([`is_survey_entry`]: a synthesis, a map or audit note).
    fn survey(&self, entry_id: &str) -> bool {
        self.surveys.get(entry_id, || (self.get_meta)(entry_id).is_some_and(|meta| is_survey_entry(&meta.kind, &meta.title)))
    }

    /// The visible collections of the visible entries behind a concept. A survey (a synthesis that links every topic) counts only for a concept no other
    /// visible entry has: an all-collection synthesis does not put "IPQualityScore" in "SEO & AI Search".
    fn collections_of(&self, concept_id: &str) -> Vec<String> {
        let entries = self.entries_of(concept_id);
        let all_surveys = entries.iter().all(|entry_id| self.survey(entry_id));
        let counted = entries.iter().filter(|entry_id| all_surveys || !self.survey(entry_id)).filter_map(|entry_id| (self.get_meta)(entry_id));
        counted.flat_map(|meta| visible_collections(&meta, &self.scope)).collect::<IndexSet<_>>().into_iter().collect()
    }

    fn node(&self, concept_id: &str) -> Option<KnowledgeGraphNode> {
        let concept = self.present(concept_id)?;
        Some(KnowledgeGraphNode {
            concept_ref: concept.concept_ref.clone(),
            confidence: concept.confidence,
            collections: self.collections_of(concept_id),
            entry_count: self.entries_of(concept_id).len() as i64,
            degree: self.degree(concept_id) as i64,
        })
    }

    fn person(&self, concept_id: &str) -> Option<&Rc<GraphConcept>> {
        self.snapshot.concepts.get(concept_id).filter(|concept| is_person(concept))
    }

    /// Whether a visible edge joins a Person to something only on the word of surveys: every visible entry it comes from is a survey ([`Self::survey`]),
    /// which attributes positions to the people it cites rather than stating their own. No provenance: no. Nor when the Person's own saved post
    /// ([`Self::authored`], not a survey) is behind its other end (the Person's post states the warm-up a synthesis attributes to them); a survey the
    /// Person wrote never counts.
    fn survey_attributed(&self, edge: &GraphEdge) -> bool {
        let Some(entry_ids) = &edge.entry_ids else { return false };
        let ends = [(&edge.from, &edge.to), (&edge.to, &edge.from)];
        let mut persons = ends.into_iter().filter(|(end, _)| self.person(end).is_some()).peekable();
        if persons.peek().is_none() {
            return false;
        }
        let mut visible = entry_ids.iter().filter(|entry_id| self.entry(entry_id)).peekable();
        if visible.peek().is_none() || !visible.all(|entry_id| self.survey(entry_id)) {
            return false;
        }
        // Only the person's own saved post counts as backing, never their own survey: a research note or synthesis restates others' positions, whoever
        // wrote it.
        !persons.any(|(person, other)| self.entries_of(other).iter().any(|entry_id| !self.survey(entry_id) && self.authored(person, entry_id)))
    }

    /// Whether a Person (the graph's id) wrote an entry ([`authored_by_person`]); false for any other concept.
    fn authored(&self, person_id: &str, entry_id: &str) -> bool {
        let keys = self.authors.get(person_id, || self.person(person_id).map(|person| Rc::new(person_author_keys(person))));
        keys.is_some_and(|keys| (self.get_meta)(entry_id).is_some_and(|meta| authored_by_person(&meta, &keys)))
    }

    /// A visible edge on the wire: as this scope sees it ([`Self::present_edge`]).
    fn wire_edge(&self, edge: &GraphEdge) -> KnowledgeEdge {
        self.present_edge(edge, false).edge
    }
}

fn is_person(concept: &GraphConcept) -> bool {
    concept.concept_type().to_lowercase() == "person"
}

/// The end of an edge that is not `id`.
fn other_end<'a>(edge: &'a GraphEdge, id: &str) -> &'a String {
    if edge.from == id { &edge.to } else { &edge.from }
}

/// Topic words of a concept's name and aliases ([`family_words`]: numbers and generic words such as "use", "one", "remove" aside: "4.0 – Design" and
/// "Guideline 4.3" share no word, nor "Use an erased iPhone" and "Remove entitlements you don't actively use").
fn name_words(concept: &KnowledgeConcept) -> IndexSet<String> {
    std::iter::once(&concept.concept_ref.name).chain(&concept.aliases).flat_map(|name| family_words(name)).collect()
}

fn is_short_name(name: &str) -> bool {
    re!(r"\s+").split(str16::trim(name)).len() <= SHORT_NAME_WORDS
}

/// Whether a name contains another; a one-letter name only as a word of its own ("X" is in "X Ads", not in "Netflix").
fn name_contains(name: &str, part: &str) -> bool {
    let key = squashed(part);
    if str16::len(&key) == 1 {
        return re!(r"[^\p{L}\p{M}\p{N}]+", "u").split(name).iter().any(|word| squashed(word) == key);
    }
    !key.is_empty() && squashed(name).contains(&key)
}

/// Whether two concepts' names are related: a shared topic word (names and aliases), or one name containing the other.
pub fn names_related(a: &KnowledgeConcept, b: &KnowledgeConcept) -> bool {
    let (x, y) = (&a.concept_ref.name, &b.concept_ref.name);
    name_contains(x, y) || name_contains(y, x) || !name_words(a).is_disjoint(&name_words(b))
}

/// Options of [`KnowledgeGraph::new`].
#[derive(Clone)]
pub struct KnowledgeGraphOptions {
    /// Entry metadata (collections) for visibility: the store's `get_meta`.
    pub entries: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// What [`KnowledgeGraph::concept`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeConceptView {
    pub concept: KnowledgeConcept,
    pub collections: Vec<String>,
    /// Visible entries behind it, in the graph's order.
    pub entry_ids: Vec<String>,
    pub neighbors: Vec<KnowledgeConceptNeighbor>,
    /// Concepts merged into it that a visible entry backs.
    pub merged_from: Vec<KnowledgeConceptRef>,
    /// Visible concepts close in meaning (not merged with it), best first, up to 5; with a short name on either side, only related names (a shared
    /// topic word) or a very high similarity; with longer names, related ones or a high similarity.
    pub similar_concepts: Vec<KnowledgeSimilarConcept>,
}

/// Options of [`KnowledgeGraph::graph`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnowledgeGraphWalkOptions {
    /// A concept or entry id.
    pub focus: Option<String>,
    /// Hops around `focus`: 1..3, 2 by default.
    pub depth: Option<i64>,
    /// 1..`KNOWLEDGE_GRAPH_MAX_NODES` (the default).
    pub limit: Option<i64>,
}

/// What [`KnowledgeGraph::concept_ref`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct KnowledgeConceptRefDetail {
    pub concept_ref: KnowledgeConceptRef,
    pub description: Option<String>,
}

/// One entry of [`KnowledgeGraph::related_entries`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelatedEntry {
    pub id: String,
    /// Concepts in common.
    pub shared: usize,
}

/// One concept of [`KnowledgeGraph::search_concepts`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConceptSearchHit {
    /// The graph's own id.
    pub id: String,
    pub score: f64,
    /// The share of the query's distinct terms its name or aliases (as the scope sees them) hold.
    pub named: f64,
}

/// myKG's graph in memory, with every query scoped while it walks: hidden entries never make a concept, an edge or a path
/// visible. `load` swaps in a new snapshot atomically; a query holds the snapshot it started with.
///
/// The concept-merge overlay is applied to every load, and [`Self::set_concept_merges`] re-applies a changed one
/// over the graph last loaded.
///
/// Snapshots are immutable and shared (`Rc`): every list answered as an `Rc` is the snapshot's own.
pub struct KnowledgeGraph {
    entries: Rc<dyn Fn(&str) -> Option<Rc<KnowledgeEntryMeta>>>,
    logger: Rc<dyn KnowledgeLogger>,
    this: Weak<Self>,
    snapshot: RefCell<Rc<Snapshot>>,
    /// myKG's graph as last loaded, before the overlay.
    base: RefCell<Rc<BaseGraph>>,
    merges: RefCell<Rc<[ConceptMergeOverlay]>>,
    similar_provider: RefCell<Option<SimilarConceptsProvider>>,
    backing_provider: RefCell<Option<BackingConceptsProvider>>,
    vectors_ready: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    families: RefCell<Option<Rc<dyn KnowledgeConceptFamilyLookup>>>,
    backing_rev: Cell<i64>,
    similarity_provider: RefCell<Option<ConceptSimilarityProvider>>,
    /// The injected "same question" rule (concept families); `None`: [`Self::same_question_fallback`].
    same_question_rule: RefCell<Option<SameQuestion>>,
    /// The words of many concept names ([`common_name_words`]) of a load, for the fallback rule.
    common_words: RefCell<Option<(i64, Rc<IndexSet<String>>)>>,
    load_listeners: RefCell<BTreeMap<i64, Rc<dyn Fn()>>>,
    listener_seq: Cell<i64>,
    /// Numbers loads in the order they start; `applied_load` is the current base graph's.
    load_seq: Cell<i64>,
    applied_load: Cell<i64>,
    /// Moves with every snapshot swapped in (a load, or the overlay re-applied).
    applied: Cell<i64>,
    /// What myKG's files held at the last load applied (a digest), and a revision that moves only when they, or the merges in effect, change.
    base_digest: RefCell<Option<String>>,
    content: Cell<i64>,
}
impl KnowledgeGraph {
    pub fn new(options: KnowledgeGraphOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            entries: options.entries,
            logger: options.logger.unwrap_or_else(console),
            this: this.clone(),
            snapshot: RefCell::default(),
            base: RefCell::default(),
            merges: RefCell::default(),
            similar_provider: RefCell::default(),
            backing_provider: RefCell::default(),
            vectors_ready: RefCell::default(),
            families: RefCell::default(),
            backing_rev: Cell::new(0),
            similarity_provider: RefCell::default(),
            same_question_rule: RefCell::default(),
            common_words: RefCell::default(),
            load_listeners: RefCell::default(),
            listener_seq: Cell::new(0),
            load_seq: Cell::new(0),
            applied_load: Cell::new(0),
            applied: Cell::new(0),
            base_digest: RefCell::default(),
            content: Cell::new(0),
        })
    }
    /// Reads `nodes.jsonl` / `edges.jsonl` from `output_dir` (or its `output/`). Fails when there is no nodes file.
    pub async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals> {
        let seq = self.load_seq.get() + 1;
        self.load_seq.set(seq);
        let dir = if exists(&path::join(&[output_dir, "nodes.jsonl"])).await { output_dir.to_owned() } else { path::join(&[output_dir, "output"]) };
        let nodes_path = path::join(&[&dir, "nodes.jsonl"]);
        let edges_path = path::join(&[&dir, "edges.jsonl"]);
        let mut digest = crypto::sha256();
        let nodes = read_jsonl(&nodes_path, &*self.logger, "nodes.jsonl", &mut digest).await?;
        digest.push("\u{1}");
        let edges = if exists(&edges_path).await { read_jsonl(&edges_path, &*self.logger, "edges.jsonl", &mut digest).await? } else { Vec::new() };
        let content_digest = digest.digest_hex();
        let (base, skipped) = parse_graph(&nodes, &edges);
        if skipped > 0 {
            self.logger.warn(&format!("knowledge: skipped {skipped} graph record(s) (unreadable, repeated, or an edge to an unknown concept)"));
        }
        if seq < self.applied_load.get() {
            // A load that started later has already swapped in the newer graph.
            return Ok(KnowledgeGraphTotals { nodes: base.concepts.len() as i64, edges: base.edges.len() as i64 });
        }
        self.base.replace(Rc::new(base));
        self.applied_load.set(seq);
        if self.base_digest.borrow().as_ref() != Some(&content_digest) {
            self.base_digest.replace(Some(content_digest));
            self.content.set(self.content.get() + 1);
        }
        self.apply_overlay();
        // A listener added while they are called is called too, one removed is not.
        let mut last = 0;
        while let Some((id, listener)) = self.listener_after(last) {
            last = id;
            listener();
        }
        Ok(self.counts())
    }
    fn listener_after(&self, last: i64) -> Option<(i64, Rc<dyn Fn()>)> {
        let listeners = self.load_listeners.borrow();
        listeners.range((Bound::Excluded(last), Bound::Unbounded)).next().map(|(id, listener)| (*id, listener.clone()))
    }

    /// Swaps in a snapshot of the base graph with the merge overlay applied.
    fn apply_overlay(&self) {
        let snapshot = build_graph_snapshot(&self.base.borrow(), &self.merges.borrow());
        self.snapshot.replace(Rc::new(snapshot));
        self.applied.set(self.applied.get() + 1);
    }

    fn snapshot(&self) -> Rc<Snapshot> {
        self.snapshot.borrow().clone()
    }

    fn view(&self, scope: &KnowledgeScope) -> View {
        View::new(self.snapshot(), self.entries.clone(), scope.clone())
    }

    /// Replace the merge overlay and re-apply it over the graph last loaded now (the revision moves). Applied in order: a concept already claimed
    /// by an earlier merge is left out of a later one.
    pub fn set_concept_merges(&self, merges: Vec<ConceptMergeOverlay>) {
        self.merges.replace(merges.into());
        let before = json::stringify(&self.snapshot().merges);
        self.apply_overlay();
        if json::stringify(&self.snapshot().merges) != before {
            self.content.set(self.content.get() + 1);
        }
    }
    /// The merges in effect on the current graph.
    pub fn concept_merges(&self) -> Rc<[EffectiveConceptMerge]> {
        self.snapshot.borrow().merges.clone()
    }
    /// myKG's concepts as last loaded, before the merge overlay (what concept vectors and merges are computed over).
    pub fn base_concepts(&self) -> Rc<[Rc<GraphConcept>]> {
        self.base.borrow().concepts.values().cloned().collect()
    }
    /// The concepts of the current graph, after the merge overlay (a merged concept under its kept id, with every source's entries and names);
    /// unscoped. What concept summaries are written for.
    pub fn current_concepts(&self) -> Rc<[Rc<GraphConcept>]> {
        self.snapshot.borrow().concepts.values().cloned().collect()
    }
    /// myKG's edges as last loaded, before the merge overlay (the concept checks' neighbour anchors).
    pub fn base_edges(&self) -> Rc<[Rc<GraphEdge>]> {
        self.base.borrow().edges.clone()
    }
    /// Moves with every load swapped in (not with the overlay).
    pub fn load_revision(&self) -> i64 {
        self.applied_load.get()
    }
    /// Moves only when what the graph says may have changed: a load of files that differ from the last ones loaded, or a change of the merges in
    /// effect (a reload of the same files does not).
    pub fn content_revision(&self) -> i64 {
        self.content.get()
    }
    /// Called after every load swapped in a graph.
    pub fn on_load(&self, listener: Rc<dyn Fn()>) -> Subscription {
        let id = self.listener_seq.get() + 1;
        self.listener_seq.set(id);
        self.load_listeners.borrow_mut().insert(id, listener);
        let this = self.this.clone();
        Subscription::new(move || {
            if let Some(this) = this.upgrade() {
                let removed = this.load_listeners.borrow_mut().remove(&id);
                drop(removed);
            }
        })
    }
    /// Where concept details read similar concepts from (`None`: none).
    pub fn set_similar_concepts(&self, provider: Option<SimilarConceptsProvider>) {
        self.similar_provider.replace(provider);
    }
    /// Where [`Self::backing_concepts`] reads from (`None`: none), and whether concept vectors are ready (what [`Self::similar_concept_ids`] needs
    /// to answer; `None`: never).
    pub fn set_backing_concepts(&self, provider: Option<BackingConceptsProvider>, ready: Option<Rc<dyn Fn() -> bool>>) {
        self.vectors_ready.replace(if provider.is_some() { ready } else { None });
        self.backing_provider.replace(provider);
        self.backing_moved();
    }
    /// Where [`Self::concept_family`] reads concept families from (`concept_families.rs`; `None`: none). Families then answer "same question"
    /// (novelty, single source, the numbers tier); a concept in no family falls back to the vector rule. Read live, so later family changes count
    /// too.
    pub fn set_concept_families(&self, families: Option<Rc<dyn KnowledgeConceptFamilyLookup>>) {
        let rule = families.is_some().then(|| {
            let (graph, fallback) = (self.this.clone(), self.this.clone());
            same_question_with_families(
                Rc::new(move |id| graph.upgrade()?.concept_family(id)),
                Rc::new(move |a, b| fallback.upgrade().is_some_and(|graph| graph.same_question_fallback(a, b))),
            )
        });
        self.families.replace(families);
        self.set_same_question(rule);
    }
    /// The member concept ids (the graph's, itself included) of the family `concept_id` belongs to: concepts of its type answering the same
    /// question; unscoped. `None` when it has none, or before families are computed.
    pub fn concept_family(&self, concept_id: &str) -> Option<Rc<[String]>> {
        let families = self.families.borrow().clone()?;
        families.family_of(&self.canonical_concept_id(concept_id))
    }
    /// Moves whenever the families change (a cache key next to [`Self::revision`]).
    pub fn families_revision(&self) -> i64 {
        let families = self.families.borrow().clone();
        families.map_or(0, |families| families.revision())
    }
    /// Whether concept vectors from a calibrated model are complete ([`Self::set_backing_concepts`]'s `ready`).
    pub fn concept_vectors_ready(&self) -> bool {
        let ready = self.vectors_ready.borrow().clone();
        ready.is_some_and(|ready| ready())
    }
    /// Same-type concepts close in meaning to `concept_id` (the similar concepts of a concept detail, without its name rules), as the graph's ids,
    /// never itself; unscoped. `None` while concept vectors are not ready (no calibrated model, or not computed yet): unknown, not "none".
    pub fn similar_concept_ids(&self, concept_id: &str) -> Option<Vec<String>> {
        if !self.concept_vectors_ready() {
            return None;
        }
        let provider = self.similar_provider.borrow().clone()?;
        let own = self.canonical_concept_id(concept_id);
        let ids = provider(&own).into_iter().map(|hit| self.canonical_concept_id(&hit.id));
        let out: IndexSet<String> = ids.filter(|id| *id != own && self.has_concept(id)).collect();
        Some(out.into_iter().collect())
    }
    /// Where two concepts' closeness is read from (concept merges: the cosine of their vectors from a calibrated model); `None`: nowhere (the
    /// fallback "same question" rule then finds none).
    pub fn set_concept_similarity(&self, provider: Option<ConceptSimilarityProvider>) {
        self.similarity_provider.replace(provider);
        self.backing_moved();
    }
    /// The rule [`Self::same_question`] answers with (concept families: `same_question_with_families` over [`Self::same_question_fallback`]);
    /// `None`: the fallback alone.
    pub fn set_same_question(&self, rule: Option<SameQuestion>) {
        self.same_question_rule.replace(rule);
        self.backing_moved();
    }
    /// Whether two concepts answer the same question (`same_question.rs`): an entry's novelty and insights' single-source claims count such a
    /// concept on another entry as backing, pair checks' numbers tier pairs their different figures. By the injected rule, else
    /// [`Self::same_question_fallback`].
    pub fn same_question(&self, a: &SameQuestionConcept, b: &SameQuestionConcept) -> bool {
        let canonical = |concept: &SameQuestionConcept| SameQuestionConcept { id: self.canonical_concept_id(&concept.id), ..concept.clone() };
        let (a, b) = (canonical(a), canonical(b));
        let rule = self.same_question_rule.borrow().clone();
        rule.map_or_else(|| self.same_question_fallback(&a, &b), |rule| rule(&a, &b))
    }
    /// Whether [`Self::same_question`] can find two different concepts answering one question: a rule is injected, or concept merges give the
    /// fallback its vectors. Callers skip asking otherwise.
    pub fn answers_same_questions(&self) -> bool {
        self.same_question_rule.borrow().is_some() || self.similarity_provider.borrow().is_some()
    }
    /// The fallback rule (`same_question_by_vectors`): concept vectors close, a telling name word in common; none without vectors.
    pub fn same_question_fallback(&self, a: &SameQuestionConcept, b: &SameQuestionConcept) -> bool {
        let similarity = self.similarity_provider.borrow().clone();
        similarity.map_or_else(|| a.id == b.id, |similarity| same_question_by_vectors(a, b, &*similarity, &self.common_concept_words()))
    }
    /// The words of many of the loaded concept names (`common_name_words`: "tiktok", "account"), remembered per load.
    pub fn common_concept_words(&self) -> Rc<IndexSet<String>> {
        let load = self.applied_load.get();
        if let Some((_, words)) = self.common_words.borrow().as_ref().filter(|(of, _)| *of == load) {
            return words.clone();
        }
        let words = Rc::new(common_name_words(self.base.borrow().concepts.values().map(|concept| concept.name())));
        self.common_words.replace(Some((load, words.clone())));
        words
    }
    /// What the backing provider answers may have changed (its vectors were computed).
    pub fn backing_moved(&self) {
        self.backing_rev.set(self.backing_rev.get() + 1);
    }
    /// Moves with every change [`Self::backing_moved`] announces, and with the families, which change what backs a concept (a cache key next to
    /// [`Self::revision`]).
    pub fn backing_revision(&self) -> i64 {
        // Families are recomputed in the background: a new grouping changes what backs a concept.
        self.backing_rev.get() * 1_000_003 + self.families_revision()
    }
    /// Concepts that say what `concept_id` says in other words (concept merges' `backing`: same type, close in meaning and in wording), as the
    /// graph's ids, never itself; unscoped (callers ask which entries they can see link one). None without a provider.
    pub fn backing_concepts(&self, concept_id: &str) -> Vec<String> {
        let own = self.canonical_concept_id(concept_id);
        let provider = self.backing_provider.borrow().clone();
        let ids = provider.map(|provider| provider(&own)).unwrap_or_default();
        ids.iter().filter(|id| **id != own && self.has_concept(id)).cloned().collect()
    }
    /// The concept a folded concept was merged into, or the id itself.
    pub fn canonical_concept_id(&self, id: &str) -> String {
        self.snapshot.borrow().canonical(id).to_owned()
    }
    pub fn counts(&self) -> KnowledgeGraphTotals {
        let snapshot = self.snapshot.borrow();
        KnowledgeGraphTotals { nodes: snapshot.concepts.len() as i64, edges: snapshot.edges.len() as i64 }
    }
    /// Concept types → how many concepts each has.
    pub fn concept_types(&self) -> IndexMap<String, i64> {
        let mut types = IndexMap::new();
        for concept in self.snapshot.borrow().concepts.values() {
            *types.entry(concept.concept_type().to_owned()).or_default() += 1;
        }
        types
    }
    /// Moves whenever a load or [`Self::set_concept_merges`] swaps in a snapshot (even one of the same size).
    pub fn revision(&self) -> i64 {
        self.applied.get()
    }
    pub fn has_concept(&self, id: &str) -> bool {
        self.snapshot.borrow().concepts.contains_key(id)
    }
    /// The visible graph, or the neighbourhood of `focus` (`None` when it is not visible) out to `depth` hops; truncated to the `limit` most
    /// connected nodes.
    pub fn graph(&self, scope: &KnowledgeScope, options: KnowledgeGraphWalkOptions) -> Option<KnowledgeGraphResponse> {
        let view = self.view(scope);
        let max = KNOWLEDGE_GRAPH_MAX_NODES as i64;
        let limit = options.limit.unwrap_or(max).clamp(1, max) as usize;
        let mut pinned: IndexSet<String> = IndexSet::new();
        let selected: IndexSet<String> = if let Some(focus) = &options.focus {
            let depth = options.depth.unwrap_or(2).clamp(1, 3);
            let mut hops;
            if is_knowledge_entry_id(focus) {
                if !view.entry(focus) {
                    return None;
                }
                pinned.extend(view.snapshot.concepts_of(focus).iter().filter(|id| view.concept(id)).cloned());
                hops = 1; // the entry's own concepts are the first hop
            } else {
                pinned.insert(view.resolve(focus)?);
                hops = 0;
            }
            let mut reached = pinned.clone();
            let mut frontier: Vec<String> = pinned.iter().cloned().collect();
            while hops < depth && !frontier.is_empty() {
                let mut next = Vec::new();
                for id in &frontier {
                    for edge in view.visible_edges(id) {
                        let other = other_end(edge, id);
                        if reached.insert(other.clone()) {
                            next.push(other.clone());
                        }
                    }
                }
                frontier = next;
                hops += 1;
            }
            reached
        } else {
            view.snapshot.concepts.keys().filter(|id| view.concept(id)).cloned().collect()
        };
        let joins = |edge: &GraphEdge, ids: &IndexSet<String>| ids.contains(&edge.from) && ids.contains(&edge.to);
        let all_edges: Vec<&Rc<GraphEdge>> = view.snapshot.edges.iter().filter(|edge| joins(edge, &selected) && view.edge(edge)).collect();
        let totals = KnowledgeGraphTotals { nodes: selected.len() as i64, edges: all_edges.len() as i64 };
        let truncated = selected.len() > limit;
        let kept = if truncated {
            let mut kept: Vec<String> = selected.into_iter().collect();
            sort::sort_by(&mut kept, |a, b| {
                (pinned.contains(b).cmp(&pinned.contains(a)))
                    .then_with(|| view.degree(b).cmp(&view.degree(a)))
                    .then_with(|| view.entries_of(b).len().cmp(&view.entries_of(a).len()))
                    .then_with(|| str16::compare(a, b))
            });
            kept.into_iter().take(limit).collect()
        } else {
            selected
        };
        Some(KnowledgeGraphResponse {
            nodes: kept.iter().filter_map(|id| view.node(id)).collect(),
            edges: all_edges.into_iter().filter(|edge| !truncated || joins(edge, &kept)).map(|edge| view.wire_edge(edge)).collect(),
            truncated,
            totals,
        })
    }
    /// A visible concept with its visible collections, entries and neighbours, the concepts merged into it and similar ones; `None` when hidden or
    /// unknown. The id of a concept merged into another answers that one (links to it keep working) while that folded concept is visible. A merged
    /// concept says only what its visible sources say. A Person's links that only surveys make are not among the neighbours, on either end.
    pub fn concept(&self, requested: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptView> {
        let view = self.view(scope);
        let id = view.resolve(requested)?;
        let shown = view.present(&id)?;
        let mut similar_concepts: Vec<KnowledgeSimilarConcept> = Vec::new();
        let similar_provider = self.similar_provider.borrow().clone();
        for hit in similar_provider.map(|provider| provider(&id)).unwrap_or_default() {
            if similar_concepts.len() >= SIMILAR_CONCEPTS_LIMIT {
                break;
            }
            let other = view.snapshot.canonical(&hit.id);
            if other == id {
                continue;
            }
            let Some(theirs) = view.present(other) else { continue };
            let short = is_short_name(&shown.concept_ref.name) || is_short_name(&theirs.concept_ref.name);
            if hit.similarity < (if short { SHORT_NAME_SIMILAR_MIN } else { SIMILAR_UNRELATED_MIN }) && !names_related(&shown, &theirs) {
                continue;
            }
            if similar_concepts.iter().any(|similar| similar.concept.id == theirs.concept_ref.id) {
                continue;
            }
            similar_concepts.push(KnowledgeSimilarConcept { concept: theirs.concept_ref.clone(), similarity: hit.similarity });
        }
        // A person's links that only surveys make (a research note's "jason recommends …") are not that person's own position: left out, both on the person
        // and on what it would link.
        let links = view.visible_edges(&id).filter(|edge| !view.survey_attributed(edge));
        let neighbors = links
            .filter_map(|edge| Some(KnowledgeConceptNeighbor { edge: view.wire_edge(edge), concept: view.concept_ref(other_end(edge, &id))? }))
            .collect();
        Some(KnowledgeConceptView {
            concept: (*shown).clone(),
            collections: view.collections_of(&id),
            entry_ids: view.entries_of(&id).to_vec(),
            neighbors,
            merged_from: view.other_sources(&id, &shown.concept_ref.id),
            similar_concepts,
        })
    }
    /// The merges in effect whose concept the scope can see, as it sees them: `into` is the merged concept under the name it goes by here, `merged`
    /// its other visible sources (a merge with none of those is left out). Hidden concepts are never named.
    pub fn visible_concept_merges(&self, scope: &KnowledgeScope) -> Vec<EffectiveConceptMerge> {
        let view = self.view(scope);
        let mut out = Vec::new();
        for merge in view.snapshot.merges.iter() {
            let Some(into) = view.concept_ref(&merge.into.id) else { continue };
            let merged = view.other_sources(&merge.into.id, &into.id);
            if !merged.is_empty() {
                out.push(EffectiveConceptMerge { into, merged, ..merge.clone() });
            }
        }
        out
    }
    /// A visible concept's ref (and description) as the scope sees it; a folded concept's id answers its merge. `None` when not visible.
    pub fn concept_ref(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail> {
        let view = self.view(scope);
        let shown = view.present(view.snapshot.canonical(id))?;
        Some(KnowledgeConceptRefDetail { concept_ref: shown.concept_ref.clone(), description: shown.description.clone() })
    }
    /// A concept's type (unscoped: the same for every source of a merge); `None` when unknown.
    pub fn concept_type(&self, id: &str) -> Option<String> {
        let snapshot = self.snapshot.borrow();
        snapshot.concepts.get(snapshot.canonical(id)).map(|concept| concept.concept_type().to_owned())
    }
    /// For a Person (any id of it), whether it wrote an entry: the entry's handle or author is one of its handles, names or aliases
    /// ([`authored_by_person`]); `None` for any other concept.
    pub fn person_authorship(&self, id: &str) -> Option<Rc<dyn Fn(&KnowledgeEntryMeta) -> bool>> {
        let snapshot = self.snapshot.borrow();
        let person = snapshot.concepts.get(snapshot.canonical(id)).filter(|concept| is_person(concept))?;
        let keys = person_author_keys(person);
        Some(Rc::new(move |meta| authored_by_person(meta, &keys)))
    }
    /// The concepts linked to an entry as the scope sees them (all visible whenever the entry is: each has it as a source; a merged one under the
    /// name it goes by there).
    pub fn concepts_of_entry(&self, entry_id: &str, scope: &KnowledgeScope) -> Vec<KnowledgeConceptRef> {
        let snapshot = self.snapshot();
        let mut view: Option<View> = None;
        let mut out = Vec::new();
        for id in snapshot.entry_concepts.get(entry_id).iter().flat_map(|ids| ids.iter()) {
            let Some(concept) = snapshot.concepts.get(id) else { continue };
            // Unmerged: what myKG wrote (read per entry in loops, so no scoped view unless a merge needs one).
            if concept.merge.is_none() {
                out.push(concept.concept_ref.clone());
            } else {
                out.extend(view.get_or_insert_with(|| View::new(snapshot.clone(), self.entries.clone(), scope.clone())).concept_ref(id));
            }
        }
        out
    }
    /// The graph's own ids of the concepts linked to an entry (for walking the graph; never shown as such).
    pub fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]> {
        self.snapshot.borrow().concepts_of(entry_id)
    }
    /// How many concepts the entry links to (what `link_count` shows for a visible entry).
    pub fn link_count(&self, entry_id: &str) -> usize {
        self.snapshot.borrow().entry_concepts.get(entry_id).map_or(0, |ids| ids.len())
    }
    /// Other visible entries sharing concepts with `entry_id`, most shared first.
    pub fn related_entries(&self, entry_id: &str, scope: &KnowledgeScope, limit: usize) -> Vec<RelatedEntry> {
        let view = self.view(scope);
        if !view.entry(entry_id) {
            return Vec::new();
        }
        let mut counts: IndexMap<String, usize> = IndexMap::new();
        for concept_id in view.snapshot.concepts_of(entry_id).iter() {
            for other in view.entries_of(concept_id).iter().filter(|other| *other != entry_id) {
                *counts.entry(other.clone()).or_default() += 1;
            }
        }
        let mut related: Vec<(RelatedEntry, String)> = counts
            .into_iter()
            .map(|(id, shared)| {
                let saved_at = (self.entries)(&id).map(|meta| meta.saved_at.clone()).unwrap_or_default();
                (RelatedEntry { id, shared }, saved_at)
            })
            .collect();
        sort::sort_by(&mut related, |(a, a_saved), (b, b_saved)| {
            b.shared.cmp(&a.shared).then_with(|| intl::locale_compare(b_saved, a_saved)).then_with(|| str16::compare(&a.id, &b.id))
        });
        related.into_iter().take(limit).map(|(entry, _)| entry).collect()
    }
    /// BM25 over visible concepts' names, aliases, attribute values and descriptions; a merged concept matches on what its visible sources say
    /// only.
    pub fn search_concepts(&self, terms: &[String], scope: &KnowledgeScope, limit: usize) -> Vec<ConceptSearchHit> {
        let view = self.view(scope);
        let accept = |key: &str| {
            let Some((id, index)) = key.split_once('\0') else { return view.concept(key) };
            let merge = view.snapshot.concepts.get(id).and_then(|concept| concept.merge.as_ref());
            let source = merge.and_then(|merge| merge.sources.get(index.parse::<usize>().ok()?));
            source.is_some_and(|source| view.concept(id) && view.visible_sources(id).is_some_and(|sources| sources.iter().any(|seen| Rc::ptr_eq(seen, source))))
        };
        let groups: Vec<Vec<String>> = terms.iter().map(|term| vec![term.clone()]).collect();
        let mut best: IndexMap<String, f64> = IndexMap::new();
        for hit in view.snapshot.bm25.search(&groups, &accept, limit.saturating_add(view.snapshot.extra_search_keys)) {
            let id = hit.key.split_once('\0').map_or(hit.key.as_str(), |(id, _)| id);
            if !best.contains_key(id) {
                best.insert(id.to_owned(), hit.score);
            }
        }
        let distinct: IndexSet<&String> = terms.iter().collect();
        let hits = best.into_iter().take(limit).filter_map(|(id, score)| {
            let shown = view.present(&id)?;
            let names: Vec<&str> = std::iter::once(&shown.concept_ref.name).chain(&shown.aliases).map(String::as_str).collect();
            let named: HashSet<String> = tokenize(&names.join(" ")).into_iter().collect();
            let held = distinct.iter().filter(|term| named.contains(**term)).count();
            let named = if distinct.is_empty() { 0.0 } else { held as f64 / distinct.len() as f64 };
            Some(ConceptSearchHit { id, score, named })
        });
        hits.collect()
    }
    /// For one scope: a visible concept's visible neighbours by any relation (the graph's own ids), none when it is not visible; a folded concept's
    /// id answers its merge. Memoized per lookup, which keeps the snapshot of the moment.
    pub fn neighbour_lookup(&self, scope: &KnowledgeScope) -> Rc<dyn Fn(&str) -> Rc<[String]>> {
        let view = self.view(scope);
        let memo: Memo<Rc<[String]>> = Memo::default();
        Rc::new(move |requested| {
            let id = view.snapshot.canonical(requested);
            memo.get(id, || {
                if !view.concept(id) {
                    return Rc::default();
                }
                view.visible_edges(id).map(|edge| other_end(edge, id).clone()).collect()
            })
        })
    }
    /// Visible entries behind a concept (the one-hop expansion); a folded concept's id answers its merge.
    pub fn visible_entries_of(&self, concept_id: &str, scope: &KnowledgeScope) -> Vec<String> {
        let view = self.view(scope);
        view.entries_of(view.snapshot.canonical(concept_id)).to_vec()
    }
    /// Visible edges of one relation type, compared without case (`contradicts` for "Contradictions"), with whatever attributes
    /// the snapshot keeps; `around`: only those touching one of these concepts. Each as the scope sees it (a folded edge's id, confidence and
    /// context are its visible sources'), with the graph's own ids as `from`/`to`.
    pub fn visible_edges_of_type(&self, r#type: &str, scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge> {
        let view = self.view(scope);
        let wanted = r#type.to_lowercase();
        let matches = |edge: &&Rc<GraphEdge>| edge.r#type.to_lowercase() == wanted && view.edge(edge);
        let edges: Vec<&Rc<GraphEdge>> = match around {
            None => view.snapshot.edges.iter().filter(matches).collect(),
            Some(around) => {
                // An edge between two of them is met twice.
                let mut seen: HashSet<*const GraphEdge> = HashSet::new();
                let touching = around.iter().filter_map(|concept_id| view.snapshot.adjacency.get(view.snapshot.canonical(concept_id))).flatten();
                touching.filter(matches).filter(|edge| seen.insert(Rc::as_ptr(edge))).collect()
            }
        };
        edges.into_iter().map(|edge| view.present_edge(edge, true)).collect()
    }
}
#[async_trait(?Send)]
impl KnowledgeGraphPort for KnowledgeGraph {
    async fn load(&self, output_dir: &str) -> Result<KnowledgeGraphTotals> {
        KnowledgeGraph::load(self, output_dir).await
    }
    fn counts(&self) -> KnowledgeGraphTotals {
        KnowledgeGraph::counts(self)
    }
    fn concept_types(&self) -> IndexMap<String, i64> {
        KnowledgeGraph::concept_types(self)
    }
}
impl ContradictionGraph for KnowledgeGraph {
    fn visible_edges_of_type(&self, r#type: &str, scope: &KnowledgeScope, around: Option<&IndexSet<String>>) -> Vec<GraphEdge> {
        KnowledgeGraph::visible_edges_of_type(self, r#type, scope, around)
    }
    fn visible_entries_of(&self, concept_id: &str, scope: &KnowledgeScope) -> Vec<String> {
        KnowledgeGraph::visible_entries_of(self, concept_id, scope)
    }
    fn concept_ref(&self, id: &str, scope: &KnowledgeScope) -> Option<KnowledgeConceptRefDetail> {
        KnowledgeGraph::concept_ref(self, id, scope)
    }
    fn concept_ids_of_entry(&self, entry_id: &str) -> Rc<[String]> {
        KnowledgeGraph::concept_ids_of_entry(self, entry_id)
    }
}
