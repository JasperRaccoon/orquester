//! Port of apps/daemon/src/agent-profile/import.ts
//!
//! Agent profile: importing skills and commands from a Git URL or an upload (spec §6). A scan fetches the source into its own directory
//! under `agent_profile_imports_dir(appdir)` (`<dir>/<import_id>/`), lists what it found, and keeps the tree until the owner's picks are
//! taken, or until it expires ([`IMPORT_TTL_MS`], swept lazily on every call).
//!
//! - **Git**: see `import/git_url.rs` for the URLs accepted and refused, and `import/git_clone.rs` for the clone itself. The checkout's
//!   `.git` is deleted and the rest capped at 50 MB.
//! - **Upload**: a `.zip` is extracted (`import/zip.rs`); a `.md` file is one skill (`SKILL.md`) or one command (any other name).
//! - **Scan**: `import/scan.rs`; symlinks are never followed and a candidate holding one is skipped with a note.
//!
//! ## Candidates are what the TARGET agent will get
//! A candidate's `kind` and `name` are the item that will be created, so `exists` is checked against the right thing: **Codex** has no
//! custom commands, so each command found is offered as a **skill** named after it (`git/pr` → `git-pr`) and converted when taken, with a
//! note on the scan; **Grok**'s commands are flat: `git/pr` is offered as `git-pr`.
//!
//! ## `take` answers items converted for the agent
//! Frontmatter is mapped to the agent's fields as a copy would be (`map_frontmatter`; dropped keys become notes). A skill item's `dir` lies
//! INSIDE the import directory (its `SKILL.md` rewritten in place when the mapping changed it): the caller must not delete or move it, only
//! copy from it, and then call `release()`, which removes the whole import. An import is single-use: once taken it cannot be taken again,
//! and `release()` (idempotent) ends it. The sweep leaves a taken import alone for one more TTL, then removes it anyway.
//!
//! ## The `portable` target (Agent Profiles)
//! A scan for an Agent Profile targets no agent: its candidates are what was found (commands stay commands, names keep their one folder
//! level) and `take` answers them unconverted (a skill's directory as found; a command's frontmatter as written). `existing(Portable)` is
//! the caller's to answer (the daemon answers none: the profile layer marks `exists` against the profile itself).
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_import_1::agent_profile::import::git_clone::{GitCloneFn, default_git_clone};
use orq_agent_profile_import_1::agent_profile::import::scan::ScannedImportCandidate;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PortableItem, ProfileLogger};
use orq_api_5::api_pkg::agent_profile::{
    AgentProfileAgentId, ProfileDocumentKind, ProfileImportDetailResponse, ProfileImportScanResponse, ProfileImportSource,
};
use rt::date::Date;
use rt::{LocalBoxFuture, Promise};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

/// How long a scan's tree waits for its picks.
const IMPORT_TTL_MS: i64 = 15 * 60_000;

/// The caps of a [`ProfileImportStore`]. TS `Partial<ProfileImportLimits>`: `ProfileImportLimits { max_open_imports: 2, ..Default::default() }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileImportLimits {
    /// Deadline of a `git clone`.
    pub clone_timeout_ms: i64,
    /// Largest checkout (sum of file sizes, `.git` excluded).
    pub max_clone_bytes: i64,
    /// Most entries a zip may hold.
    pub max_zip_entries: i64,
    /// Most bytes a zip may inflate to.
    pub max_zip_bytes: i64,
    /// Largest `.md` upload.
    pub max_markdown_bytes: i64,
    /// Most imports open at once (each holds a tree on disk).
    pub max_open_imports: i64,
}

const DEFAULT_IMPORT_LIMITS: ProfileImportLimits = ProfileImportLimits {
    clone_timeout_ms: 60_000,
    max_clone_bytes: 50 * 1024 * 1024,
    max_zip_entries: 5000,
    max_zip_bytes: 100 * 1024 * 1024,
    max_markdown_bytes: 1024 * 1024,
    max_open_imports: 16,
};
impl Default for ProfileImportLimits {
    fn default() -> Self {
        DEFAULT_IMPORT_LIMITS
    }
}

/// Most entries a checkout may hold while its size is summed.
const MAX_CHECKOUT_ENTRIES: usize = 100_000;

/// [`ProfileImportTake::release`]: it never fails (a failed removal is logged).
pub type ProfileImportReleaseFn = Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>;

/// A taken import: its items, notes on what the conversion changed, and `release()`.
#[derive(Clone)]
pub struct ProfileImportTake {
    pub items: Vec<PortableItem>,
    pub notes: Vec<String>,
    /// Call it as `take.release().await`.
    pub release: ProfileImportReleaseFn,
}
impl ProfileImportTake {
    /// A take whose `release()` runs `release`.
    pub fn new(items: Vec<PortableItem>, notes: Vec<String>, release: ProfileImportReleaseFn) -> Self {
        Self { items, notes, release }
    }
    /// Removes the import's directory; idempotent.
    pub fn release(&self) -> LocalBoxFuture<'static, ()> {
        (self.release)()
    }
}
impl fmt::Debug for ProfileImportTake {
    /// Names only: items carry real values.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let items: Vec<_> = self.items.iter().map(|item| format!("{}:{}", item.kind(), item.name())).collect();
        f.debug_struct("ProfileImportTake").field("items", &items).field("notes", &self.notes).finish_non_exhaustive()
    }
}

/// Who a scan is for: an agent (its candidates converted for it), or `portable`, an Agent Profile, whose items keep the shape they were
/// found in (see the module header).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImportTarget {
    Agent(AgentProfileAgentId),
    Portable,
}
impl ImportTarget {
    /// The TS spelling: the agent's id, or `portable`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Agent(agent) => agent.as_str(),
            Self::Portable => "portable",
        }
    }
    /// The agent, unless the target is `portable`.
    pub const fn agent(self) -> Option<AgentProfileAgentId> {
        match self {
            Self::Agent(agent) => Some(agent),
            Self::Portable => None,
        }
    }
}
impl From<AgentProfileAgentId> for ImportTarget {
    fn from(agent: AgentProfileAgentId) -> Self {
        Self::Agent(agent)
    }
}
impl fmt::Display for ImportTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The seam the service calls (spec §6), as an `Rc<dyn ProfileImports>`.
#[async_trait(?Send)]
pub trait ProfileImports {
    /// Clones `url` and lists what it holds for `agent`.
    async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse>;
    /// `file_path` is a temp file the route owns and deletes after this resolves: its content is copied/extracted here.
    async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse>;
    /// The picked items, converted for `agent`; the caller calls the take's `release()` when done with them.
    async fn take(&self, agent: AgentProfileAgentId, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake>;
    /// An open (not yet taken) scan in full, for an approval card: its source (a git scan's URL and commit) and every candidate's files with
    /// their hashes. `None` where TS leaves the method out.
    fn inspect<'a>(
        &'a self,
        agent: AgentProfileAgentId,
        import_id: &'a str,
    ) -> Option<LocalBoxFuture<'a, rt::Result<ProfileImportDetailResponse>>> {
        None
    }
}

/// `"<kind>:<name>"` of every item the target already has.
pub type ExistingItemsFn = Rc<dyn Fn(ImportTarget) -> LocalBoxFuture<'static, rt::Result<IndexSet<String>>>>;

/// Built with [`ProfileImportStoreOptions::new`], then the optional fields by struct update.
#[derive(Clone)]
pub struct ProfileImportStoreOptions {
    /// `agent_profile_imports_dir(appdir)`, owned by the store: `stop()` removes it.
    pub dir: String,
    /// `"<kind>:<name>"` of every item the target already has (the candidates' `exists`).
    pub existing: ExistingItemsFn,
    /// Defaults to `git_clone` (`https`/`ssh` only).
    pub clone: Option<GitCloneFn>,
    /// Default: the wall clock.
    pub now: Option<Rc<dyn Fn() -> Date>>,
    /// Default: 15 minutes.
    pub ttl_ms: Option<i64>,
    pub limits: Option<ProfileImportLimits>,
    pub logger: Rc<dyn ProfileLogger>,
}
impl ProfileImportStoreOptions {
    /// The required fields; every optional one `None`.
    pub fn new(dir: impl Into<String>, existing: ExistingItemsFn, logger: Rc<dyn ProfileLogger>) -> Self {
        Self { dir: dir.into(), existing, clone: None, now: None, ttl_ms: None, limits: None, logger }
    }
}

struct StoredCandidate {
    /// What the agent will get.
    kind: ProfileDocumentKind,
    name: String,
    description: Option<String>,
    /// What was found.
    found: ScannedImportCandidate,
}

struct ImportRecord {
    id: String,
    agent: ImportTarget,
    root: String,
    /// Where the scan came from (a git scan's commit is read before `.git` is deleted).
    origin: ProfileImportSource,
    /// By `ref`.
    candidates: IndexMap<String, StoredCandidate>,
    expires_at: i64,
    taken_at: Cell<Option<i64>>,
    released: RefCell<Option<Promise<()>>>,
}

/// What a take's `release()` still needs once the store itself is gone, so it is shared with it.
struct ImportsState {
    logger: Rc<dyn ProfileLogger>,
    imports: RefCell<IndexMap<String, Rc<ImportRecord>>>,
}

/// The open imports and their trees on disk. Shared as `Rc<ProfileImportStore>`, which coerces to `Rc<dyn ProfileImports>`; its own methods
/// take any [`ImportTarget`].
pub struct ProfileImportStore {
    dir: String,
    existing: ExistingItemsFn,
    clone: GitCloneFn,
    now: Rc<dyn Fn() -> Date>,
    ttl_ms: i64,
    limits: ProfileImportLimits,
    state: Rc<ImportsState>,
    /// Scans still fetching: their directories are not orphans.
    pending: RefCell<IndexSet<String>>,
    stopped: Cell<bool>,
}

impl ProfileImportStore {
    /// `new ProfileImportStore(options)`.
    pub fn new(options: ProfileImportStoreOptions) -> Rc<Self> {
        Rc::new(Self {
            dir: options.dir,
            existing: options.existing,
            clone: options.clone.unwrap_or_else(default_git_clone),
            now: options.now.unwrap_or_else(|| Rc::new(Date::now)),
            ttl_ms: options.ttl_ms.unwrap_or(IMPORT_TTL_MS),
            limits: options.limits.unwrap_or_default(),
            state: Rc::new(ImportsState { logger: options.logger, imports: RefCell::default() }),
            pending: RefCell::default(),
            stopped: Cell::new(false),
        })
    }

    /// Clones `url` into a new import and lists its candidates.
    pub async fn scan_git(&self, agent: impl Into<ImportTarget>, url: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// Reads an uploaded `.zip` or `.md` (`file_path`, the caller's; `name` as the client named it) into a new import.
    pub async fn scan_upload(&self, agent: impl Into<ImportTarget>, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        todo!()
    }

    /// The picked candidates (`picks` are their refs; duplicates count once) as items for `agent`. Single-use.
    pub async fn take(&self, agent: impl Into<ImportTarget>, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake> {
        todo!()
    }

    /// An open scan in full: each candidate's files as [`Self::take`] will hand them over. Writes nothing.
    pub async fn inspect(&self, agent: impl Into<ImportTarget>, import_id: &str) -> rt::Result<ProfileImportDetailResponse> {
        todo!()
    }

    /// Removes every import, the directory with them; later calls are refused. A failed removal is logged.
    pub async fn stop(&self) {
        todo!()
    }
}

#[async_trait(?Send)]
impl ProfileImports for ProfileImportStore {
    async fn scan_git(&self, agent: AgentProfileAgentId, url: &str) -> rt::Result<ProfileImportScanResponse> {
        ProfileImportStore::scan_git(self, agent, url).await
    }
    async fn scan_upload(&self, agent: AgentProfileAgentId, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        ProfileImportStore::scan_upload(self, agent, name, file_path).await
    }
    async fn take(&self, agent: AgentProfileAgentId, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake> {
        ProfileImportStore::take(self, agent, import_id, picks).await
    }
    fn inspect<'a>(
        &'a self,
        agent: AgentProfileAgentId,
        import_id: &'a str,
    ) -> Option<LocalBoxFuture<'a, rt::Result<ProfileImportDetailResponse>>> {
        Some(Box::pin(ProfileImportStore::inspect(self, agent, import_id)))
    }
}
