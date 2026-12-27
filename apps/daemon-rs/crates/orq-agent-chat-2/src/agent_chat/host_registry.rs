//! Port of apps/daemon/src/agent-chat/host-registry.ts
//!
//! Host updates (spec 2026-11-01 P2.2): the daemon's record of every agent host generation and its role,
//! `<appdir>/daemon/agent-hosts.json` (`agent_host_registry_path`), and the foreign-threads file a host boots with
//! (`agent_host_foreign_threads_path`, P2.3 R15).
//!
//! The registry is how a restarted daemon finds the hosts it left running (P2.4 R29), so it is written before every step a crash
//! could leave half-done (I5): atomically (tmp + rename), 0600. It is tolerant like every other persisted store here: an entry
//! this daemon cannot parse is kept out of the live set but written back unchanged, and unknown fields of an entry it understands,
//! or of the file, survive its rewrite.
use indexmap::IndexSet;
use orq_config_3::config_pkg::{AGENT_HOST_REGISTRY_ENTRY_SCHEMA, AGENT_HOST_REGISTRY_SCHEMA, AgentHostRegistry, AgentHostRegistryEntry};
use rt::path::dirname;
use rt::{Error, ErrorClass, fs, json};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::Cell;

/// The registry file as read, and as handed back to be written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HostRegistryFile {
    /// The entries this daemon understands, one per generation (the first of duplicates wins).
    pub entries: Vec<AgentHostRegistryEntry>,
    /// Entries it could not parse (or duplicates): never live, always written back as they were.
    pub unparsed: Vec<Value>,
    /// Top-level fields besides `hosts` and `pendingAdoptions`, written back as they were.
    pub extra: Map<String, Value>,
    /// Threads whose adoption by the primary had not completed (P2.5 I5); absent = none.
    pub pending_adoptions: Option<Vec<String>>,
}

/// The registry file could not be read or is not a registry. Distinct from "missing".
#[derive(Clone, Debug)]
pub struct HostRegistryUnreadableError {
    pub message: String,
    pub cause: Option<Error>,
}
impl HostRegistryUnreadableError {
    pub fn new(message: impl Into<String>, cause: Option<Error>) -> Self {
        Self { message: message.into(), cause }
    }
}
impl ErrorClass for HostRegistryUnreadableError {
    fn name(&self) -> Cow<'static, str> {
        "HostRegistryUnreadableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn cause(&self) -> Option<Error> {
        self.cause.clone()
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["cause", "name"]
    }
}

/// The registry at `path`, or `None` when there is none: the single-host layout, generation 0 the primary. Fails with
/// [`HostRegistryUnreadableError`] for a file that exists but cannot be used.
pub async fn read_host_registry(path: &str) -> rt::Result<Option<HostRegistryFile>> {
    let unreadable = |message: String, cause: Option<Error>| Err(HostRegistryUnreadableError::new(message, cause).into());
    let raw = match fs::read_file_to_string(path).await {
        Ok(raw) => raw,
        Err(error) if error.code() == Some("ENOENT") => return Ok(None),
        Err(error) => return unreadable(format!("cannot read {path}"), Some(error)),
    };
    let value: Value = match json::parse(&raw) {
        Ok(value) => value,
        Err(error) => return unreadable(format!("{path} is not JSON"), Some(error)),
    };
    let Ok(file) = AGENT_HOST_REGISTRY_SCHEMA.safe_parse_as::<AgentHostRegistry>(&value) else {
        return unreadable(format!("{path} is not an agent host registry"), None);
    };
    let mut entries: Vec<AgentHostRegistryEntry> = Vec::new();
    let mut unparsed = Vec::new();
    for record in file.hosts {
        match AGENT_HOST_REGISTRY_ENTRY_SCHEMA.safe_parse_as::<AgentHostRegistryEntry>(&record) {
            Ok(entry) if entries.iter().all(|seen| seen.generation != entry.generation) => entries.push(entry),
            _ => unparsed.push(record),
        }
    }
    Ok(Some(HostRegistryFile {
        entries,
        unparsed,
        extra: file.extra,
        pending_adoptions: Some(file.pending_adoptions.unwrap_or_default()),
    }))
}

/// Write the registry atomically (tmp + rename), 0600; entries first, by generation.
pub async fn write_host_registry(path: &str, registry: &HostRegistryFile) -> rt::Result<()> {
    let mut entries: Vec<&AgentHostRegistryEntry> = registry.entries.iter().collect();
    entries.sort_by_key(|entry| entry.generation);
    let hosts = entries.into_iter().map(json::to_value).chain(registry.unparsed.iter().cloned()).collect::<Vec<_>>();
    let pending = sorted_set(registry.pending_adoptions.iter().flatten().cloned());
    let mut file = registry.extra.clone();
    file.insert("hosts".into(), hosts.into());
    if !pending.is_empty() {
        file.insert("pendingAdoptions".into(), pending.into());
    }
    write_atomic(path, format!("{}\n", json::stringify_pretty(&file, 2))).await
}

/// P2.3 R15: the `{ "threadIds": string[] }` file a host boots with, naming every thread another live host owns (I3). Sorted,
/// without duplicates. Atomic and 0600, like the token beside it.
pub async fn write_foreign_threads(path: &str, thread_ids: impl IntoIterator<Item = String>) -> rt::Result<()> {
    write_atomic(path, format!("{}\n", json::stringify(&serde_json::json!({ "threadIds": sorted_set(thread_ids) })))).await
}

/// The highest generation any registry record names, parsed or not: a generation a newer daemon recorded is never handed out
/// again. -1 when none does.
pub fn highest_recorded_generation(registry: &HostRegistryFile) -> i64 {
    let mut highest = -1;
    for entry in &registry.entries {
        highest = highest.max(entry.generation);
    }
    for record in &registry.unparsed {
        let generation = record.get("generation").and_then(Value::as_f64);
        if let Some(generation) = generation.filter(|n| n.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(n)) {
            highest = highest.max(generation as i64);
        }
    }
    highest
}

/// `[...new Set(list)].sort()`.
fn sorted_set(list: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut list: Vec<String> = list.into_iter().collect::<IndexSet<_>>().into_iter().collect();
    rt::sort::sort(&mut list);
    list
}

thread_local! {
    static TMP_COUNTER: Cell<u64> = const { Cell::new(0) };
}

async fn write_atomic(path: &str, content: String) -> rt::Result<()> {
    fs::mkdir(&dirname(path), fs::MkdirOptions::RECURSIVE).await?;
    let counter = TMP_COUNTER.get() + 1;
    TMP_COUNTER.set(counter);
    let tmp = format!("{path}.{}.{counter}.tmp", rt::process::pid());
    fs::write_file_with(&tmp, content, fs::WriteFileOptions::default().mode(0o600)).await?;
    let _ = fs::chmod(&tmp, 0o600).await;
    fs::rename(&tmp, path).await
}

#[cfg(test)]
#[path = "host_registry_test.rs"]
mod host_registry_test;
