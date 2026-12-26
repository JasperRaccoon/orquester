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
use indexmap::{IndexMap, IndexSet};
use orq_config_3::config_pkg::{
    KnowledgeClusterLabelRecord, KnowledgeClusterLabelsFile, empty_knowledge_cluster_labels_file, read_knowledge_cluster_labels_file,
    serialize_knowledge_cluster_labels_file,
};
use orq_knowledge_linking_1::knowledge::ports::{KnowledgeRoundTask, KnowledgeRoundTaskOptions, KnowledgeRoundTaskSource};
use orq_knowledge_linking_1::knowledge::store::errors::KnowledgeLogger;
use orq_knowledge_transfer_1::knowledge::store::fs::write_file_atomic;
use rt::console::Console;
use rt::date::Date;
use rt::events::{Emitter, Subscription};
use rt::json::{self, Value};
use rt::{LocalBoxFuture, Promise, Result, crypto, fs, num, re, sort, str16};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::{Rc, Weak};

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

/// A name as compared: no case, accents, "@", possessive ("Candy Crush's" is "Candy Crush") or apostrophes.
fn fold(text: &str) -> String {
    let text = re!(r"[\u0300-\u036f]", "g").replace(&str16::nfkd(text), "").to_lowercase();
    let text = re!(r"^@+").replace(&text, "");
    let text = re!(r"['‘’]s\b", "g").replace(&text, "");
    let text = re!(r"['‘’]", "g").replace(&text, "");
    let text = re!(r"[^a-z0-9]+", "g").replace(&text, " ");
    str16::trim(&text).to_owned()
}

/// `None` when `value` is a valid answer for a cluster whose label must not be any of `forbidden`, else why not.
pub fn validate_cluster_label_answer(value: &Value, forbidden: &[String]) -> Option<String> {
    let Some(record) = value.as_object() else {
        return Some(r#"The answer must be a JSON object {"label": "<topic name>"}."#.to_owned());
    };
    let extra: Vec<&str> = json::keys(record).into_iter().filter(|key| *key != "label").take(3).collect();
    if !extra.is_empty() {
        return Some(format!(r#"The answer has keys it must not have ({}): only "label"."#, extra.join(", ")));
    }
    let Some(label) = record.get("label").and_then(Value::as_str) else {
        return Some(r#""label" must be a string."#.to_owned());
    };
    let label = str16::trim(label);
    if label.is_empty() {
        return Some(r#""label" must not be empty."#.to_owned());
    }
    if str16::len(label) > CLUSTER_LABEL_MAX_CHARS {
        return Some(format!(r#""label" must be at most {CLUSTER_LABEL_MAX_CHARS} characters."#));
    }
    // Quotes, but not an apostrophe inside or closing a word ("Founders' pricing", "App Store's rules").
    if re!(r#"["`“”«»]"#).test(label) || re!(r"^['‘’]|(^|\s)['‘’]|['‘’](?=\s*$)(?<![sS]['‘’])").test(label) || re!(r"[\r\n\t]").test(label) {
        return Some(r#""label" must have no quotes and be one line."#.to_owned());
    }
    let words = re!(r"\s+").split(label).into_iter().filter(|word| !word.is_empty()).count();
    if !(2..=5).contains(&words) {
        return Some(r#""label" must be a topic name of 2 to 5 words."#.to_owned());
    }
    let key = fold(label);
    if key.is_empty() {
        return Some(r#""label" must name the topic in words."#.to_owned());
    }
    if forbidden.iter().any(|name| fold(name) == key) {
        return Some(r#""label" must name the topic, not an author, a product, a tool or another brand alone."#.to_owned());
    }
    None
}

/// `text` trimmed and on one-space gaps.
fn one_line(text: &str) -> String {
    str16::trim(&re!(r"\s+", "g").replace(text, " ")).to_owned()
}

/// A validated label, trimmed and on one-space gaps, or `None` (bad JSON included).
pub fn parse_cluster_label_answer(text: &str, forbidden: &[String]) -> Option<String> {
    let value = json::parse(text).ok()?;
    if validate_cluster_label_answer(&value, forbidden).is_some() {
        return None;
    }
    value.get("label").and_then(Value::as_str).map(one_line)
}

/// The task's user message.
pub fn cluster_name_input(description: &ClusterDescription) -> String {
    let mut lines = vec![format!("ENTRY TITLES ({})", description.titles.len())];
    lines.extend(description.titles.iter().map(|title| format!("- {}", one_line(title))));
    lines.extend([String::new(), "SHARED CONCEPTS".to_owned()]);
    if description.concepts.is_empty() {
        lines.push("- (none)".to_owned());
    } else {
        lines.extend(description.concepts.iter().map(|c| format!("- {} ({})", one_line(&c.name), one_line(&c.r#type))));
    }
    lines.extend([String::new(), "Name the topic these entries share. Answer with the JSON object only.".to_owned()]);
    lines.join("\n")
}

/// The cache key of a member set: sha256 of the sorted ids (each once), its first 24 hex digits.
pub fn cluster_key(member_ids: &[String]) -> String {
    let mut ids: Vec<&String> = member_set(member_ids).into_iter().collect();
    sort::sort(&mut ids);
    let ids: Vec<&str> = ids.into_iter().map(String::as_str).collect();
    let mut key = crypto::sha256_hex(ids.join("\n"));
    key.truncate(24);
    key
}

fn member_set(member_ids: &[String]) -> IndexSet<&String> {
    member_ids.iter().collect()
}

fn sorted(ids: &[String]) -> Vec<String> {
    let mut ids = ids.to_vec();
    sort::sort(&mut ids);
    ids
}

fn shared_members(a: &IndexSet<String>, b: &IndexSet<String>) -> usize {
    a.iter().filter(|id| b.contains(*id)).count()
}

/// Whether two member sets share at least [`CLUSTER_LABEL_REUSE`] of each.
fn similar_members(a: &IndexSet<String>, b: &IndexSet<String>) -> bool {
    shared_members(a, b) as f64 >= CLUSTER_LABEL_REUSE * a.len().max(b.len()) as f64
}

/// What a cluster-name task carries back with its answer.
struct ClusterPayload {
    key: String,
    members: Vec<String>,
    forbidden: Vec<String>,
}

fn read_payload(value: &Value) -> Option<ClusterPayload> {
    let strings = |key: &str| -> Option<Vec<String>> { Some(value.get(key)?.as_array()?.iter().filter_map(Value::as_str).map(str::to_owned).collect()) };
    let key = value.get("key")?.as_str()?.to_owned();
    let (members, forbidden) = (strings("members")?, strings("forbidden")?);
    (!members.is_empty()).then_some(ClusterPayload { key, members, forbidden })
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

/// A cluster waiting for a name.
struct Waiting {
    members: Vec<String>,
    set: IndexSet<String>,
}

/// A named cluster and its members, to compare others with.
struct NamedCluster {
    record: KnowledgeClusterLabelRecord,
    members: IndexSet<String>,
}
fn named_clusters(labels: &[KnowledgeClusterLabelRecord]) -> Vec<Rc<NamedCluster>> {
    labels.iter().map(|record| Rc::new(NamedCluster { members: record.members.iter().cloned().collect(), record: record.clone() })).collect()
}

/// The labels, the port similarity reads ([`KnowledgeClusterLabelsPort`]: `label_for`, `request`, `revision`) and the round task source
/// ([`KnowledgeRoundTaskSource`]: `tasks`, `validate`, `record`, `on_work`); see the module header.
pub struct KnowledgeClusterLabels {
    options: KnowledgeClusterLabelsOptions,
    logger: Rc<dyn KnowledgeLogger>,
    file: RefCell<KnowledgeClusterLabelsFile>,
    records: RefCell<Vec<Rc<NamedCluster>>>,
    /// Clusters waiting for a name, by key, oldest first.
    pending: RefCell<IndexMap<String, Rc<Waiting>>>,
    /// Keys of every cluster queued lately (pending or not): a cluster seen again is not new work.
    queued: RefCell<IndexSet<String>>,
    work: Emitter<()>,
    change: Emitter<()>,
    rev: Cell<i64>,
    /// The last write: each waits for the one before.
    chain: RefCell<Promise<Result<()>>>,
    /// A write goes on even when nothing waits for it any more.
    this: Weak<Self>,
}
impl KnowledgeClusterLabels {
    /// No labels until [`Self::load`].
    pub fn new(options: KnowledgeClusterLabelsOptions) -> Rc<Self> {
        let logger = options.logger.clone().unwrap_or_else(|| Rc::new(Console));
        Rc::new_cyclic(|this| Self {
            options,
            logger,
            file: RefCell::new(empty_knowledge_cluster_labels_file()),
            records: RefCell::default(),
            pending: RefCell::default(),
            queued: RefCell::default(),
            work: Emitter::new(),
            change: Emitter::new(),
            rev: Cell::new(0),
            chain: RefCell::new(Promise::resolved(Ok(()))),
            this: this.clone(),
        })
    }
    /// Reads the file; one that does not parse is moved aside and the labels start empty. Never fails.
    pub async fn load(&self) {
        let mut file = empty_knowledge_cluster_labels_file();
        if let Ok(text) = fs::read_file_to_string(&self.options.path).await {
            match json::parse(&text) {
                Ok(value) => file = read_knowledge_cluster_labels_file(&value),
                Err(_) => {
                    let aside = format!("{}.unreadable-{}", self.options.path, num::to_string(self.now().get_time()));
                    let _ = fs::rename(&self.options.path, &aside).await;
                    self.logger.warn(&format!("knowledge: cluster-labels.json did not read; moved to {aside}"));
                }
            }
        }
        self.records.replace(named_clusters(&file.labels));
        self.file.replace(file);
        self.rev.set(self.rev.get() + 1);
    }
    /// Called after a label was added.
    pub fn on_change(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.change.on(move |()| listener())
    }
    /// Clusters queued for a name (tests, the live evaluation).
    pub fn waiting(&self) -> Vec<Vec<String>> {
        self.pending.borrow().values().map(|item| item.members.clone()).collect()
    }

    /// The best record for a member set: the most members in common, at least [`CLUSTER_LABEL_REUSE`] both ways.
    fn find(&self, set: &IndexSet<String>) -> Option<Rc<NamedCluster>> {
        let mut best: Option<(&Rc<NamedCluster>, usize)> = None;
        let records = self.records.borrow();
        for named in records.iter() {
            if !similar_members(&named.members, set) {
                continue;
            }
            let shared = shared_members(&named.members, set);
            let better = best.is_none_or(|(other, most)| {
                shared > most || (shared == most && str16::compare(&named.record.labeled_at, &other.record.labeled_at) == Ordering::Greater)
            });
            if better {
                best = Some((named, shared));
            }
        }
        best.map(|(named, _)| named.clone())
    }

    fn now(&self) -> Date {
        self.options.now.as_ref().map_or_else(Date::now, |now| now())
    }

    /// Adds a validated label and saves the file.
    async fn save(&self, task: ClusterPayload, label: String) -> Result<()> {
        let record = KnowledgeClusterLabelRecord {
            key: cluster_key(&task.members),
            members: sorted(&task.members),
            label,
            labeled_at: self.now().to_iso_string()?,
            ..Default::default()
        };
        let set: IndexSet<String> = record.members.iter().cloned().collect();
        let mut next = self.file.borrow().clone();
        next.labels.retain(|other| other.key != record.key);
        next.labels.push(record);
        if !next.read_only {
            write_file_atomic(&self.options.path, serialize_knowledge_cluster_labels_file(&next)).await?;
        }
        self.records.replace(named_clusters(&next.labels));
        self.file.replace(next);
        self.pending.borrow_mut().retain(|key, item| *key != task.key && !similar_members(&item.set, &set));
        self.rev.set(self.rev.get() + 1);
        Ok(())
    }
}
impl KnowledgeClusterLabelsPort for KnowledgeClusterLabels {
    fn label_for(&self, member_ids: &[String], hidden: &dyn Fn(&str) -> bool) -> Option<KnowledgeClusterLabel> {
        if member_ids.len() < CLUSTER_LABEL_MIN_SIZE {
            return None;
        }
        let found = self.find(&member_ids.iter().cloned().collect())?;
        if found.record.members.iter().any(|id| hidden(id)) {
            return None;
        }
        Some(KnowledgeClusterLabel { label: found.record.label.clone(), sources: found.record.members.as_slice().into() })
    }
    /// Queues the clusters without a name; new work (`on_work`) only when one was never queued before: a changed cluster replacing its queued
    /// version, or one evicted (more than 64 waiting) and drawn again, is not.
    fn request(&self, clusters: &[Vec<String>]) {
        let mut added = false;
        {
            let mut pending = self.pending.borrow_mut();
            let mut queued = self.queued.borrow_mut();
            for members in clusters {
                if members.len() < CLUSTER_LABEL_MIN_SIZE {
                    continue;
                }
                let set: IndexSet<String> = members.iter().cloned().collect();
                let key = cluster_key(members);
                if pending.contains_key(&key) || self.find(&set).is_some() {
                    continue;
                }
                // A queued cluster that is mostly the same is replaced by the newer member set.
                let before = pending.len();
                pending.retain(|_, item| !similar_members(&item.set, &set));
                let replaced = pending.len() < before;
                pending.insert(key.clone(), Rc::new(Waiting { members: members.clone(), set }));
                if !replaced && !queued.contains(&key) {
                    added = true;
                }
                queued.shift_remove(&key);
                queued.insert(key);
            }
            while pending.len() > PENDING_MAX {
                pending.shift_remove_index(0);
            }
            while queued.len() > QUEUED_KEYS_MAX {
                queued.shift_remove_index(0);
            }
        }
        if added {
            self.work.emit(&());
        }
    }
    fn revision(&self) -> i64 {
        self.rev.get()
    }
}
#[async_trait(?Send)]
impl KnowledgeRoundTaskSource for KnowledgeClusterLabels {
    fn step(&self) -> &str {
        CLUSTER_NAME_STEP
    }
    async fn tasks(&self, options: KnowledgeRoundTaskOptions) -> Result<Vec<KnowledgeRoundTask>> {
        if self.file.borrow().read_only {
            return Ok(vec![]);
        }
        if let Some(refresh) = &self.options.refresh
            && let Err(error) = refresh().await
        {
            self.logger.warn(&format!("knowledge: drawing the clusters to name failed ({error})"));
        }
        let limit = self.options.limit.unwrap_or(CLUSTER_NAME_MAX_PER_ROUND);
        let mut waiting: Vec<(String, Rc<Waiting>)> = self.pending.borrow().iter().map(|(key, item)| (key.clone(), item.clone())).collect();
        waiting.sort_by_key(|(_, item)| std::cmp::Reverse(item.members.len()));
        let mut tasks = Vec::new();
        for (key, item) in waiting {
            if tasks.len() >= limit {
                break;
            }
            if self.find(&item.set).is_some() {
                self.pending.borrow_mut().shift_remove(&key);
                continue;
            }
            let description = (self.options.describe)(&item.members).filter(|description| description.titles.len() >= CLUSTER_LABEL_MIN_SIZE);
            let Some(mut shown) = description else {
                self.pending.borrow_mut().shift_remove(&key);
                continue;
            };
            shown.titles.truncate(TITLES_MAX);
            shown.concepts.truncate(CONCEPTS_MAX);
            let task = KnowledgeRoundTask {
                label: format!("{CLUSTER_NAME_STEP} {key}"),
                system: CLUSTER_NAME_SYSTEM.to_owned(),
                user: cluster_name_input(&shown),
                payload: serde_json::json!({ "key": key, "members": sorted(&item.members), "forbidden": shown.forbidden }),
            };
            // Rounds gave up on naming it as it is: it keeps its concept label (it stays queued, so a draw does not count it as new work; a changed
            // member set is a new item).
            if !options.skip.as_ref().is_some_and(|skip| skip(&task)) {
                tasks.push(task);
            }
        }
        Ok(tasks)
    }
    fn validate(&self, value: &Value, payload: &Value) -> Option<String> {
        validate_cluster_label_answer(value, &read_payload(payload).map(|task| task.forbidden).unwrap_or_default())
    }
    /// An answer that does not validate, or a payload it did not write, is ignored; a label that cannot be saved is only logged.
    async fn record(&self, payload: &Value, answer: &str) -> Result<()> {
        let Some(task) = read_payload(payload) else {
            return Ok(());
        };
        let (Some(label), Some(this)) = (parse_cluster_label_answer(answer, &task.forbidden), self.this.upgrade()) else {
            return Ok(());
        };
        let previous = self.chain.borrow().clone();
        let run = rt::spawn(async move {
            let _ = previous.await;
            this.save(task, label).await
        });
        self.chain.replace(run.clone());
        if let Err(error) = run.await {
            self.logger.warn(&format!("knowledge: a cluster label could not be saved ({error})"));
        }
        self.change.emit(&());
        Ok(())
    }
    fn on_work(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.work.on(move |()| listener()))
    }
}

#[cfg(test)]
#[path = "cluster_labels_test.rs"]
mod cluster_labels_test;
