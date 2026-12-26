//! Port of apps/daemon/src/knowledge/search/cluster-labels.ts
//!
//! Topic names for the similarity graph's clusters, given by an LLM. The concept-based label (`similarity.rs` `cluster_labels`) names a cluster
//! after its most telling concept, which is often a product or a source rather than the topic ("ChatGPT" for an SEO / AI-search cluster, "Candy
//! Crush" for pricing and paywalls, "DAU" for retention). So each cluster of at least [`CLUSTER_LABEL_MIN_SIZE`] entries is asked about once: a
//! 2–5 word topic name from its top titles and concepts (a [`KnowledgeRoundTaskSource`], step [`CLUSTER_NAME_STEP`], at most
//! [`CLUSTER_NAME_MAX_PER_ROUND`] a round in linking's idle rounds).
//!
//! - The port similarity reads ([`KnowledgeClusterLabelsPort`]): `label_for(members)` answers the label of a named cluster whose members are at
//!   least [`CLUSTER_LABEL_REUSE`] the same (both ways), so a label stays as entries are added, with the entries it was named from;
//!   `request(clusters)` queues the clusters the unscoped default draw has without one (new work only for a cluster never queued before). A label is
//!   never shown to a caller who cannot see every entry it was named from (similarity checks again whenever it serves a drawn graph).
//! - Answers: exactly `{label}`, ≤ [`CLUSTER_LABEL_MAX_CHARS`] characters, 2–5 words, no quotes, not an author's name or handle, nor a product, tool
//!   or other brand name alone (the cluster's entity concepts; [`validate_cluster_label_answer`]).
//! - Persisted in `cluster-labels.json` (`knowledge_cluster_labels_path`, tolerant: `knowledge_cluster_labels.rs` of the config package), keyed by a
//!   hash of the sorted member ids.
use async_trait::async_trait;
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use rt::console::Console;
use rt::date::Date;
use rt::events::Subscription;
use rt::json::Value;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

pub const CLUSTER_NAME_STEP: &str = "cluster-name";
/// Clusters smaller than this keep their concept label.
pub const CLUSTER_LABEL_MIN_SIZE: usize = 3;
/// Clusters named per round at most.
pub const CLUSTER_NAME_MAX_PER_ROUND: usize = 8;
/// A label is reused for a cluster sharing at least this share of its members, both ways.
pub const CLUSTER_LABEL_REUSE: f64 = 0.8;
/// In UTF-16 units.
pub const CLUSTER_LABEL_MAX_CHARS: usize = 40;
/// Clusters waiting for a name at most (the oldest go first).
const PENDING_MAX: usize = 64;
/// Cluster keys ever queued, remembered (the least recent go first) so one evicted and drawn again is no new work.
const QUEUED_KEYS_MAX: usize = 1_024;
const TITLES_MAX: usize = 12;
const CONCEPTS_MAX: usize = 12;

/// What [`KnowledgeClusterLabelsPort::label_for`] answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeClusterLabel {
    pub label: String,
    /// The entries it was named from.
    pub sources: Rc<[String]>,
}

/// What similarity reads (optional: absent, clusters keep their concept labels).
pub trait KnowledgeClusterLabelsPort {
    /// The LLM label of the cluster with these members (or one at least [`CLUSTER_LABEL_REUSE`] the same) and the entries it was named from, or
    /// `None`. `hidden(id)`: the entry exists but the caller cannot see it — a label named from such an entry is not shown.
    fn label_for(&self, member_ids: &[String], hidden: &dyn Fn(&str) -> bool) -> Option<KnowledgeClusterLabel>;
    /// Clusters drawn (member ids, most central first) that may need a name: queued when they have none.
    fn request(&self, clusters: &[Vec<String>]);
    /// Moves whenever a label is added (part of the similarity graph's cache key).
    fn revision(&self) -> i64;
}

/// One of [`ClusterDescription::concepts`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClusterDescriptionConcept {
    pub name: String,
    pub r#type: String,
}

/// A cluster as the task shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClusterDescription {
    /// Member titles, most central first.
    pub titles: Vec<String>,
    /// Its most shared topic concepts.
    pub concepts: Vec<ClusterDescriptionConcept>,
    /// Names the label must not be alone: the members' authors and handles, the cluster's entity names.
    pub forbidden: Vec<String>,
}

pub const CLUSTER_NAME_SYSTEM: &str = concat!(
    "You name a cluster of saved knowledge entries that are about the same topic.\n",
    "Answer with ONLY a JSON object, no prose and no other keys: {\"label\": \"<topic name>\"}.\n",
    "- The label is a topic name of 2 to 5 words and at most 40 characters, in Title case or sentence case, e.g. \"App Store review rules\", \"Paywall pricing\", \"User retention\".\n",
    "- Name what the entries are about (the shared subject), not who wrote them or where they come from.\n",
    "- Never only an author's name, a product, tool, app or brand name, or a source's name (a product name may appear inside a topic, e.g. \"ChatGPT search visibility\").\n",
    "- No quotes (an apostrophe is fine), no punctuation at the ends, no emoji.",
);

/// `None` when `value` is a valid answer for a cluster whose label must not be any of `forbidden`, else why not.
pub fn validate_cluster_label_answer(value: &Value, forbidden: &[String]) -> Option<String> {
    todo!()
}

/// A validated label, trimmed and on one-space gaps, or `None` (bad JSON included).
pub fn parse_cluster_label_answer(text: &str, forbidden: &[String]) -> Option<String> {
    todo!()
}

/// The task's user message.
pub fn cluster_name_input(description: &ClusterDescription) -> String {
    todo!()
}

/// The cache key of a member set: sha256 of the sorted ids (each once), its first 24 hex digits.
pub fn cluster_key(member_ids: &[String]) -> String {
    todo!()
}

/// Options of [`KnowledgeClusterLabels::new`].
#[derive(Clone)]
pub struct KnowledgeClusterLabelsOptions {
    /// `knowledge_cluster_labels_path(appdir)`.
    pub path: String,
    /// A cluster's titles, concepts and forbidden names (every entry, unscoped) by its member ids; `None` when none of it exists any more.
    pub describe: Rc<dyn Fn(&[String]) -> Option<ClusterDescription>>,
    /// Draws the clusters (the unscoped similarity graph) before a round takes its tasks, so they are requested.
    pub refresh: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<()>>>>,
    /// [`CLUSTER_NAME_MAX_PER_ROUND`] when `None`.
    pub limit: Option<usize>,
    /// The clock; now when `None`.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// `console` when `None`.
    pub logger: Option<Rc<dyn KnowledgeLogger>>,
}

/// The labels, the port similarity reads ([`KnowledgeClusterLabelsPort`]: `label_for`, `request`, `revision`) and the round task source
/// ([`KnowledgeRoundTaskSource`]: `tasks`, `validate`, `record`, `on_work`); see the module header.
pub struct KnowledgeClusterLabels {
    options: KnowledgeClusterLabelsOptions,
    logger: Rc<dyn KnowledgeLogger>,
}
impl KnowledgeClusterLabels {
    /// No labels until [`Self::load`].
    pub fn new(options: KnowledgeClusterLabelsOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(|| Rc::new(Console));
        Rc::new(Self { options, logger })
    }
    /// Reads the file; one that does not parse is moved aside and the labels start empty. Never fails.
    pub async fn load(&self) {
        todo!()
    }
    /// Called after a label was added.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        todo!()
    }
    /// Clusters queued for a name (tests, the live evaluation).
    pub fn waiting(&self) -> Vec<Vec<String>> {
        todo!()
    }
}
impl KnowledgeClusterLabelsPort for KnowledgeClusterLabels {
    fn label_for(&self, member_ids: &[String], hidden: &dyn Fn(&str) -> bool) -> Option<KnowledgeClusterLabel> {
        todo!()
    }
    /// Queues the clusters without a name; new work (`on_work`) only when one was never queued before: a changed cluster replacing its queued
    /// version, or one evicted (more than 64 waiting) and drawn again, is not.
    fn request(&self, clusters: &[Vec<String>]) {
        todo!()
    }
    fn revision(&self) -> i64 {
        todo!()
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeClusterLabels {
    fn step(&self) -> &str {
        CLUSTER_NAME_STEP
    }
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        todo!()
    }
    fn validate(&self, value: &Value, payload: &Value) -> Option<String> {
        todo!()
    }
    /// An answer that does not validate, or a payload it did not write, is ignored; a label that cannot be saved is only logged.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        todo!()
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        todo!()
    }
}
