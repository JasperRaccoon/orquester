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
use orq_config_3::config_pkg::AgentHostRegistryEntry;
use rt::{Error, ErrorClass};
use serde_json::{Map, Value};
use std::borrow::Cow;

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
}

/// The registry at `path`, or `None` when there is none: the single-host layout, generation 0 the primary. Fails with
/// [`HostRegistryUnreadableError`] for a file that exists but cannot be used.
pub async fn read_host_registry(path: &str) -> rt::Result<Option<HostRegistryFile>> {
    todo!()
}

/// Write the registry atomically (tmp + rename), 0600; entries first, by generation.
pub async fn write_host_registry(path: &str, registry: &HostRegistryFile) -> rt::Result<()> {
    todo!()
}

/// P2.3 R15: the `{ "threadIds": string[] }` file a host boots with, naming every thread another live host owns (I3). Sorted,
/// without duplicates. Atomic and 0600, like the token beside it.
pub async fn write_foreign_threads(path: &str, thread_ids: impl IntoIterator<Item = String>) -> rt::Result<()> {
    todo!()
}

/// The highest generation any registry record names, parsed or not: a generation a newer daemon recorded is never handed out
/// again. -1 when none does.
pub fn highest_recorded_generation(registry: &HostRegistryFile) -> i64 {
    todo!()
}
