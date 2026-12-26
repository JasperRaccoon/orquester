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
use crate::agent_profile::convert::{
    CODEX_COMMAND_NOTE, command_name_for, command_skill_name, command_to_skill_document, dropped_keys_note, map_frontmatter, with_name,
};
use crate::agent_profile::preview_reads::{read_git_commit, read_preview_tree};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_import_1::agent_profile::import::git_clone::{GitCloneFn, GitCloneOptions, default_git_clone};
use orq_agent_profile_import_1::agent_profile::import::git_url::parse_git_import_url;
use orq_agent_profile_import_1::agent_profile::import::scan::{ImportScan, ScannedImportCandidate, scan_import_tree, to_skill_name};
use orq_agent_profile_import_1::agent_profile::import::zip::{ZipLimits, extract_zip};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PortableItem, ProfileLogger};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_2::agent_profile::infra::{
    Frontmatter, FrontmatterYamlOptions, MarkdownDocument, RedactCliOutputOptions, SKILL_FILE, assert_inside, parse_markdown_document,
    redact_cli_output, serialize_markdown_document,
};
use orq_api_5::api_pkg::agent_profile::{
    AgentProfileAgentId, ProfileDocumentKind, ProfileImportCandidate, ProfileImportDetailCandidate, ProfileImportDetailResponse,
    ProfileImportScanResponse, ProfileImportSource, ProfilePreviewTree,
};
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, Stats, WriteFileOptions, lstat, mkdir, mkdtemp, read_file_to_string, readdir, readdir_types, rm};
use rt::fs::{write_file, write_file_with};
use rt::path::{basename, extname, join};
use rt::{LocalBoxFuture, Promise, num, str16};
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

impl ImportsState {
    /// Ends an import; idempotent. Starts now, whether or not the promise is awaited.
    fn release(self: &Rc<Self>, record: &Rc<ImportRecord>) -> Promise<()> {
        if let Some(released) = &*record.released.borrow() {
            return released.clone();
        }
        if self.imports.borrow().get(&record.id).is_some_and(|open| Rc::ptr_eq(open, record)) {
            self.imports.borrow_mut().shift_remove(&record.id);
        }
        let (state, root) = (self.clone(), record.root.clone());
        let released = rt::spawn(async move { state.remove(&root).await });
        *record.released.borrow_mut() = Some(released.clone());
        released
    }

    async fn remove(&self, path: &str) {
        if let Err(error) = rm(path, RmOptions::RECURSIVE_FORCE).await {
            self.logger.warn(&format!("agent-profile imports: could not remove {path}: {}", error.message()));
        }
    }
}

/// An item built from a candidate, and what the conversion changed.
struct BuiltItem {
    item: PortableItem,
    notes: Vec<String>,
}

const PRIVATE_DIR: MkdirOptions = MkdirOptions { recursive: true, mode: 0o700 };
fn item_file() -> WriteFileOptions {
    WriteFileOptions::new().mode(0o644)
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
        let agent = agent.into();
        self.sweep().await;
        let source = parse_git_import_url(url)?;
        let clone_url = source.clone_url;
        self.open_import(agent, async |root: String| {
            let tree = join(&[&root, "tree"]);
            let options = GitCloneOptions { timeout_ms: self.limits.clone_timeout_ms, ..GitCloneOptions::default() };
            if let Err(error) = (self.clone)(clone_url.clone(), source.r#ref.clone(), tree.clone(), options).await {
                if error.is::<AgentProfileError>() {
                    return Err(error);
                }
                let why = redact_cli_output(error.message(), &RedactCliOutputOptions::default());
                return Err(profile_errors::import_failed(format!("Could not clone {clone_url}: {why}")).into());
            }
            if !lstat_or_null(&tree).await.is_some_and(|st| st.is_directory()) {
                return Err(profile_errors::import_failed(format!("Cloning {clone_url} produced no checkout.")).into());
            }
            let commit = read_git_commit(&tree).await;
            rm(&join(&[&tree, ".git"]), RmOptions::RECURSIVE_FORCE).await?;
            self.assert_checkout_size(&tree).await?;
            let scan_root = sub_folder(&tree, source.sub_path.as_deref()).await?;
            let root_name = source.sub_path.as_deref().map_or_else(|| source.repo_name.clone(), basename);
            let scan = scan_import_tree(&scan_root, &root_name).await?;
            Ok((scan, ProfileImportSource::Git { url: clone_url, ref_: source.r#ref, commit }))
        })
        .await
    }

    /// Reads an uploaded `.zip` or `.md` (`file_path`, the caller's; `name` as the client named it) into a new import.
    pub async fn scan_upload(&self, agent: impl Into<ImportTarget>, name: &str, file_path: &str) -> rt::Result<ProfileImportScanResponse> {
        let agent = agent.into();
        self.sweep().await;
        let file_name = basename(&name.replace('\\', "/"));
        if file_name.is_empty() || file_name.contains('\0') {
            return Err(profile_errors::import_failed("The upload has no usable file name.").into());
        }
        let extension = extname(&file_name).to_lowercase();
        let stem = str16::slice(&file_name, 0, str16::len(&file_name) as i64 - str16::len(&extension) as i64);
        let origin = ProfileImportSource::Upload { name: file_name.clone() };
        if extension == ".zip" {
            return self
                .open_import(agent, async |root: String| {
                    let tree = join(&[&root, "tree"]);
                    mkdir(&tree, MkdirOptions::new().mode(0o700)).await?;
                    let limits = ZipLimits { max_entries: self.limits.max_zip_entries, max_bytes: self.limits.max_zip_bytes };
                    extract_zip(file_path, &tree, limits).await?;
                    Ok((scan_import_tree(&tree, &stem).await?, origin))
                })
                .await;
        }
        if extension == ".md" {
            return self
                .open_import(agent, async |root: String| {
                    if lstat(file_path).await?.size > self.limits.max_markdown_bytes {
                        let message = format!("The file is larger than {} bytes.", self.limits.max_markdown_bytes);
                        return Err(profile_errors::import_failed(message).into());
                    }
                    let text = read_file_to_string(file_path).await?;
                    if let Err(error) = parse_document(&text) {
                        return Err(profile_errors::import_failed(format!("{file_name} could not be read: {}", error.message())).into());
                    }
                    let tree = join(&[&root, "tree"]);
                    if file_name.to_lowercase() == SKILL_FILE.to_lowercase() {
                        // The scan names it from its frontmatter, else from this folder: `skill`.
                        mkdir(&join(&[&tree, "skill"]), PRIVATE_DIR).await?;
                        write_file_with(&join(&[&tree, "skill", SKILL_FILE]), &text, item_file()).await?;
                    } else {
                        let Some(command) = to_skill_name(&stem) else {
                            return Err(profile_errors::import_failed(format!("\"{file_name}\" cannot be made into a command name.")).into());
                        };
                        mkdir(&join(&[&tree, "commands"]), PRIVATE_DIR).await?;
                        write_file_with(&join(&[&tree, "commands", &format!("{command}.md")]), &text, item_file()).await?;
                    }
                    Ok((scan_import_tree(&tree, &stem).await?, origin))
                })
                .await;
        }
        Err(profile_errors::import_failed("Upload a .zip archive or a .md file.").into())
    }

    /// The picked candidates (`picks` are their refs; duplicates count once) as items for `agent`. Single-use.
    pub async fn take(&self, agent: impl Into<ImportTarget>, import_id: &str, picks: &[String]) -> rt::Result<ProfileImportTake> {
        let agent = agent.into();
        self.sweep().await;
        let record = self.open_record(agent, import_id)?;
        if picks.is_empty() {
            return Err(profile_errors::invalid("Pick at least one item to import.").into());
        }
        let mut chosen = Vec::new();
        for r#ref in picks.iter().collect::<IndexSet<_>>() {
            let Some(candidate) = record.candidates.get(r#ref) else {
                return Err(profile_errors::invalid(format!("The import has no item \"{ref}\".")).into());
            };
            chosen.push(candidate);
        }
        record.taken_at.set(Some(self.now_ms()));
        let mut items = Vec::new();
        let mut notes = Vec::new();
        for candidate in chosen {
            let built = match self.build_item(&record, agent, candidate).await {
                Ok(built) => built,
                Err(error) => {
                    self.state.release(&record).await;
                    return Err(error);
                }
            };
            items.push(built.item);
            notes.extend(built.notes.iter().map(|note| format!("{}: {note}", candidate.name)));
        }
        let (state, record) = (self.state.clone(), record.clone());
        Ok(ProfileImportTake::new(items, notes, Rc::new(move || Box::pin(state.release(&record)))))
    }

    /// An open scan in full: each candidate's files as [`Self::take`] will hand them over. Writes nothing.
    pub async fn inspect(&self, agent: impl Into<ImportTarget>, import_id: &str) -> rt::Result<ProfileImportDetailResponse> {
        let agent = agent.into();
        self.sweep().await;
        let record = self.open_record(agent, import_id)?;
        let existing = (self.existing)(agent).await?;
        let mut candidates = Vec::new();
        for (r#ref, candidate) in &record.candidates {
            let tree = read_preview_tree(&assert_inside(&record.root, &candidate.found.path).await?).await?;
            let (tree, notes) = as_imported(&record, agent, candidate, tree).await?;
            candidates.push(ProfileImportDetailCandidate {
                tree,
                r#ref: r#ref.clone(),
                kind: candidate.kind,
                name: candidate.name.clone(),
                exists: existing.contains(&item_key(candidate)),
                notes: (!notes.is_empty()).then_some(notes),
                written_name: None,
            });
        }
        Ok(ProfileImportDetailResponse { import_id: import_id.to_owned(), source: record.origin.clone(), candidates })
    }

    /// Removes every import, the directory with them; later calls are refused. A failed removal is logged.
    pub async fn stop(&self) {
        self.stopped.set(true);
        self.state.imports.borrow_mut().clear();
        self.state.remove(&self.dir).await;
    }

    fn now_ms(&self) -> i64 {
        (self.now)().get_time() as i64
    }

    /// The import `import_id` of `agent`, not taken yet.
    fn open_record(&self, agent: ImportTarget, import_id: &str) -> rt::Result<Rc<ImportRecord>> {
        let record = self.state.imports.borrow().get(import_id).cloned();
        let open = record.filter(|record| record.agent == agent && record.taken_at.get().is_none());
        Ok(open.ok_or_else(|| profile_errors::import_not_found(import_id))?)
    }

    /// Runs `fetch` in a new import's directory and offers what it found; a failure removes the directory.
    async fn open_import(
        &self,
        agent: ImportTarget,
        fetch: impl AsyncFnOnce(String) -> rt::Result<(ImportScan, ProfileImportSource)>,
    ) -> rt::Result<ProfileImportScanResponse> {
        if self.stopped.get() {
            return Err(stopping());
        }
        let open = self.state.imports.borrow().len() + self.pending.borrow().len();
        if open as i64 >= self.limits.max_open_imports {
            return Err(profile_errors::import_failed("Too many imports are open. Finish one, or wait a few minutes and try again.").into());
        }
        let id = rt::crypto::random_uuid();
        let root = join(&[&self.dir, &id]);
        self.pending.borrow_mut().insert(id.clone());
        let opened = self.fill_import(agent, &id, &root, fetch).await;
        if opened.is_err() {
            self.state.remove(&root).await;
        }
        self.pending.borrow_mut().shift_remove(&id);
        opened
    }

    async fn fill_import(
        &self,
        agent: ImportTarget,
        id: &str,
        root: &str,
        fetch: impl AsyncFnOnce(String) -> rt::Result<(ImportScan, ProfileImportSource)>,
    ) -> rt::Result<ProfileImportScanResponse> {
        mkdir(root, PRIVATE_DIR).await?;
        let (scan, origin) = fetch(root.to_owned()).await?;
        let existing = (self.existing)(agent).await?;
        let mut notes = scan.notes;
        let mut candidates: IndexMap<String, StoredCandidate> = IndexMap::new();
        let mut codex_commands = 0;
        for found in scan.candidates {
            let (kind, name) = match (found.kind, agent) {
                (ProfileDocumentKind::Command, ImportTarget::Agent(AgentProfileAgentId::Codex)) => {
                    codex_commands += 1;
                    (ProfileDocumentKind::Skill, command_skill_name(&found.name))
                }
                (ProfileDocumentKind::Command, ImportTarget::Agent(agent)) => (found.kind, command_name_for(&found.name, agent)),
                // For `portable`, kept as found: the profile stores commands as commands (spec §4.1).
                _ => (found.kind, found.name.clone()),
            };
            candidates.insert(found.r#ref.clone(), StoredCandidate { kind, name, description: found.description.clone(), found });
        }
        if codex_commands > 0 {
            let what = if codex_commands == 1 { "1 command is".to_owned() } else { format!("{codex_commands} commands are") };
            notes.push(format!("Codex has no custom commands: {what} offered as skills."));
        }
        if candidates.is_empty() {
            let why: String = notes.iter().take(3).map(|note| format!(" {note}")).collect();
            return Err(profile_errors::import_failed(format!("No skills or commands found.{why}")).into());
        }
        if self.stopped.get() {
            return Err(stopping());
        }
        let wire = candidates
            .iter()
            .map(|(r#ref, candidate)| ProfileImportCandidate {
                r#ref: r#ref.clone(),
                kind: candidate.kind,
                name: candidate.name.clone(),
                description: candidate.description.clone(),
                exists: existing.contains(&item_key(candidate)),
            })
            .collect();
        let origin_type = match &origin {
            ProfileImportSource::Git { .. } => "git",
            ProfileImportSource::Upload { .. } => "upload",
        };
        let message = format!("agent-profile import {id} ({agent}, {origin_type}): {} candidate(s)", candidates.len());
        let record = ImportRecord {
            id: id.to_owned(),
            agent,
            root: root.to_owned(),
            origin,
            candidates,
            expires_at: self.now_ms() + self.ttl_ms,
            taken_at: Cell::new(None),
            released: RefCell::new(None),
        };
        self.state.imports.borrow_mut().insert(id.to_owned(), Rc::new(record));
        self.state.logger.info(&message);
        Ok(ProfileImportScanResponse { import_id: id.to_owned(), candidates: wire, notes })
    }

    async fn build_item(&self, record: &ImportRecord, agent: ImportTarget, candidate: &StoredCandidate) -> rt::Result<BuiltItem> {
        let path = assert_inside(&record.root, &candidate.found.path).await?;
        let name = candidate.name.clone();
        let found_skill = candidate.found.kind == ProfileDocumentKind::Skill;
        let ImportTarget::Agent(agent) = agent else {
            if found_skill {
                return Ok(BuiltItem { item: PortableItem::Skill { name, dir: path }, notes: Vec::new() });
            }
            let document = read_document(&path).await?;
            let item = PortableItem::Command { name, frontmatter: document.frontmatter, body: document.body };
            return Ok(BuiltItem { item, notes: Vec::new() });
        };
        if found_skill {
            let file = join(&[&path, SKILL_FILE]);
            let document = read_document(&file).await?;
            let mapped = map_frontmatter(&document.frontmatter, ProfileDocumentKind::Skill, agent);
            write_file(&file, serialize_document(&with_name(mapped.frontmatter, &name), &document.body)?).await?;
            return Ok(BuiltItem { item: PortableItem::Skill { name, dir: path }, notes: dropped_keys_note(&mapped.dropped, agent) });
        }
        let document = read_document(&path).await?;
        if candidate.kind == ProfileDocumentKind::Skill {
            let skill = command_to_skill_document(&candidate.found.name, &document.frontmatter);
            mkdir(&join(&[&record.root, "converted"]), PRIVATE_DIR).await?;
            let dir = mkdtemp(&join(&[&record.root, "converted", &format!("{}-", skill.skill_name)])).await?;
            write_file_with(&join(&[&dir, SKILL_FILE]), serialize_document(&skill.frontmatter, &document.body)?, item_file()).await?;
            let mut notes = vec![CODEX_COMMAND_NOTE.to_owned()];
            notes.extend(dropped_keys_note(&skill.dropped, agent));
            return Ok(BuiltItem { item: PortableItem::Skill { name: skill.skill_name, dir }, notes });
        }
        let mapped = map_frontmatter(&document.frontmatter, ProfileDocumentKind::Command, agent);
        let item = PortableItem::Command { name, frontmatter: mapped.frontmatter, body: document.body };
        Ok(BuiltItem { item, notes: dropped_keys_note(&mapped.dropped, agent) })
    }

    /// Removes expired imports (a taken one gets one more TTL), and any directory under `dir` the store does not know (an import or a
    /// converter copy, `convert-*`, a previous run leaked) once it is older than the TTL.
    async fn sweep(&self) {
        let now = self.now_ms();
        let records: Vec<_> = self.state.imports.borrow().values().cloned().collect();
        for record in records {
            let deadline = record.taken_at.get().map_or(record.expires_at, |taken_at| taken_at + self.ttl_ms);
            if deadline <= now {
                self.state.release(&record).await;
            }
        }
        let Ok(names) = readdir(&self.dir).await else { return };
        for name in names {
            if self.state.imports.borrow().contains_key(&name) || self.pending.borrow().contains(&name) {
                continue;
            }
            let path = join(&[&self.dir, &name]);
            if lstat_or_null(&path).await.is_some_and(|st| st.mtime_ms() + self.ttl_ms as f64 <= now as f64) {
                self.state.remove(&path).await;
            }
        }
    }

    async fn assert_checkout_size(&self, tree: &str) -> rt::Result<()> {
        let max = self.limits.max_clone_bytes;
        let mut total = 0;
        let mut entries = 0;
        let mut stack = vec![tree.to_owned()];
        while let Some(dir) = stack.pop() {
            for entry in readdir_types(&dir).await? {
                entries += 1;
                if entries > MAX_CHECKOUT_ENTRIES {
                    return Err(profile_errors::import_failed(format!("The repository holds more than {MAX_CHECKOUT_ENTRIES} files.")).into());
                }
                let path = join(&[&dir, &entry.name]);
                if entry.is_directory() {
                    stack.push(path);
                } else if entry.is_file() {
                    total += lstat(&path).await?.size;
                    if total > max {
                        let mb = num::to_string(num::round(max as f64 / 1024.0 / 1024.0));
                        return Err(profile_errors::import_failed(format!("The repository is larger than {mb} MB.")).into());
                    }
                }
            }
        }
        Ok(())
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

fn stopping() -> rt::Error {
    profile_errors::import_failed("Imports are not available while the daemon stops.").into()
}

/// `"<kind>:<name>"`, as [`ExistingItemsFn`] answers them.
fn item_key(candidate: &StoredCandidate) -> String {
    format!("{}:{}", candidate.kind.as_str(), candidate.name)
}

fn parse_document(text: &str) -> rt::Result<MarkdownDocument> {
    parse_markdown_document(text, FrontmatterYamlOptions::default())
}

async fn read_document(path: &str) -> rt::Result<MarkdownDocument> {
    parse_document(&read_file_to_string(path).await?)
}

fn serialize_document(frontmatter: &Frontmatter, body: &str) -> rt::Result<String> {
    serialize_markdown_document(frontmatter, body, FrontmatterYamlOptions::default())
}

/// A candidate's tree as [`ProfileImportStore::take`] will hand it over: its main document (`SKILL.md`, or the command file) with the
/// frontmatter mapped for `agent` exactly as `build_item` maps it (the `name` key, dropped keys, a Codex command made a skill), so the card
/// shows what is written. Nothing is written here. Also answers the notes on dropped keys.
async fn as_imported(
    record: &ImportRecord,
    agent: ImportTarget,
    candidate: &StoredCandidate,
    mut tree: ProfilePreviewTree,
) -> rt::Result<(ProfilePreviewTree, Vec<String>)> {
    let ImportTarget::Agent(agent) = agent else { return Ok((tree, Vec::new())) };
    let path = assert_inside(&record.root, &candidate.found.path).await?;
    let (main, text, renamed, notes);
    if candidate.found.kind == ProfileDocumentKind::Skill {
        main = SKILL_FILE.to_owned();
        let document = read_document(&join(&[&path, SKILL_FILE])).await?;
        let mapped = map_frontmatter(&document.frontmatter, ProfileDocumentKind::Skill, agent);
        text = serialize_document(&with_name(mapped.frontmatter, &candidate.name), &document.body)?;
        renamed = None;
        notes = dropped_keys_note(&mapped.dropped, agent);
    } else {
        main = tree.files.first().map_or_else(|| basename(&path), |file| file.path.clone());
        let document = read_document(&path).await?;
        if candidate.kind == ProfileDocumentKind::Skill {
            let skill = command_to_skill_document(&candidate.found.name, &document.frontmatter);
            text = serialize_document(&skill.frontmatter, &document.body)?;
            renamed = Some(SKILL_FILE.to_owned());
            notes = std::iter::once(CODEX_COMMAND_NOTE.to_owned()).chain(dropped_keys_note(&skill.dropped, agent)).collect();
        } else {
            let mapped = map_frontmatter(&document.frontmatter, ProfileDocumentKind::Command, agent);
            text = serialize_document(&mapped.frontmatter, &document.body)?;
            // Shown as the command it becomes (`git/pr` for Claude, `git-pr` for Grok), not the source path.
            renamed = Some(format!("{}.md", candidate.name));
            notes = dropped_keys_note(&mapped.dropped, agent);
        }
    }
    for file in tree.files.iter_mut().filter(|file| file.path == main) {
        if let Some(renamed) = &renamed {
            file.path.clone_from(renamed);
        }
        file.size = text.len() as i64;
        file.sha256 = rt::crypto::sha256_hex(&text);
        file.text = Some(text.clone());
    }
    Ok((tree, notes))
}

/// `tree/<sub_path>`, refusing a missing folder or one reached through a symlink.
async fn sub_folder(tree: &str, sub_path: Option<&str>) -> rt::Result<String> {
    let Some(sub_path) = sub_path else { return Ok(tree.to_owned()) };
    let mut current = tree.to_owned();
    for segment in sub_path.split('/') {
        current = join(&[&current, segment]);
        let st = lstat_or_null(&current).await;
        if st.is_some_and(|st| st.is_symbolic_link()) {
            return Err(profile_errors::import_failed(format!("\"{sub_path}\" goes through a symlink.")).into());
        }
        if !st.is_some_and(|st| st.is_directory()) {
            return Err(profile_errors::import_failed(format!("The repository has no folder \"{sub_path}\".")).into());
        }
    }
    assert_inside(tree, &current).await
}

async fn lstat_or_null(path: &str) -> Option<Stats> {
    lstat(path).await.ok()
}

#[cfg(test)]
#[path = "import_test.rs"]
mod import_test;
