//! Port of apps/daemon/src/registry.ts
use indexmap::IndexMap;
use orq_api_5::api_pkg::{OpenResult, RegistryActionResult, RegistryEntry, RegistryEntryChat, RegistryKind, RegistryResponse};
use rt::events::Emitter;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

/// Runtime shape after token expansion.
#[derive(Clone, Debug)]
struct RegistryDef {
    id: String,
    name: String,
    kind: RegistryKind,
    bin: Vec<String>,
    args: Option<Vec<String>>,
    launch_via_shell: Option<bool>,
    env: Option<IndexMap<String, String>>,
    env_file: Option<String>,
    enabled: Option<bool>,
    version_flag: Option<String>,
    install_cmd: Option<String>,
    update_cmd: Option<String>,
    /// The adapter this agent opens a chat tab with.
    chat: Option<RegistryEntryChat>,
}

/// True when `name` resolves to an executable on PATH (PATHEXT-aware on Windows). Availability-only callers (the project-template catalog's
/// `requires` gate) reuse this one probe instead of shelling out to `which`.
///
/// `path` overrides which PATH is searched. Availability answers that describe what a TERMINAL TAB can run must pass `session_path()`: the
/// daemon's own PATH is deliberately narrow under systemd and excludes the per-user bin dirs (~/.local/bin, ~/.cargo/bin, ~/go/bin, …)
/// that sessions get.
pub fn is_bin_on_path(name: &str, path: Option<&str>) -> bool {
    todo!()
}

/// The answer of [`RegistryService::install`] and [`RegistryService::update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryActionStarted {
    pub started: bool,
}

/// Owns the catalog of launchable shells, agents, IDEs, file explorers and browsers. Resolves each entry's binary against PATH (and common
/// install paths) once and caches it; an entry is `enabled` only when a candidate bin was found (and it was not explicitly disabled).
pub struct RegistryService {
    /// For the background installs and version probes.
    me: Weak<RegistryService>,
    daemon_dir: String,
    entries: RefCell<IndexMap<String, RegistryEntry>>,
    /// Runtime defs, keyed by id: retained so an install can re-resolve its bin.
    defs: RefCell<IndexMap<String, RegistryDef>>,
    /// Its "changed": the updated entry, without its `env` (broadcast to clients).
    pub events: Emitter<RegistryEntry>,
}
impl RegistryService {
    /// An empty catalog until [`Self::init`]. `daemon_dir` holds the user's overrides and env files.
    pub fn new(daemon_dir: impl Into<String>) -> Rc<Self> {
        let daemon_dir = daemon_dir.into();
        Rc::new_cyclic(|me| Self { me: me.clone(), daemon_dir, entries: RefCell::default(), defs: RefCell::default(), events: Emitter::new() })
    }
    /// Load the static catalog and the overrides and resolve every binary. Installed agent versions are detected in the background; each
    /// result patches the entry and emits "changed".
    pub async fn init(&self) {
        todo!()
    }
    /// The catalog as the API sends it (no `env`).
    pub fn list(&self) -> RegistryResponse {
        todo!()
    }
    /// An entry with its `env`, as it is now (TS gives the live object).
    pub fn get(&self, id: &str) -> Option<RegistryEntry> {
        self.entries.borrow().get(id).cloned()
    }
    /// Launch an ide/file-explorer/browser on a path (fire-and-forget).
    pub fn open_target(&self, target_id: &str, path: &str) -> OpenResult {
        todo!()
    }
    /// Start an install (background); status flows via `events`. Returns immediately.
    pub fn install(&self, id: &str) -> RegistryActionStarted {
        todo!()
    }
    /// Start an update (background); same semantics as install.
    pub fn update(&self, id: &str) -> RegistryActionStarted {
        todo!()
    }
    /// Run the live version flag for an entry (manual endpoint).
    pub async fn version(&self, id: &str) -> RegistryActionResult {
        todo!()
    }
}

/// `KEY=value` lines (`export`, comments and quotes understood); what is not one is skipped.
pub fn parse_env_file(raw: &str) -> IndexMap<String, String> {
    todo!()
}
