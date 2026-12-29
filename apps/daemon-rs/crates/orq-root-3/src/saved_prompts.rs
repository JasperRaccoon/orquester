//! Port of apps/daemon/src/saved-prompts.ts
use crate::broadcaster::EventPublisher;
use crate::git::{GitOriginReader, GitService};
use crate::recent_projects::describe_project_path;
use crate::workflows::git_remote::remote_url::repo_key_of;
use fastify::{Fastify, Payload, Reply};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    AGENT_PROMPT_PIN_REFUSED, CallerPrincipal, SAVED_PROMPT_BODY_MAX, SAVED_PROMPT_DESCRIPTION_MAX, SAVED_PROMPT_TAG_MAX, SAVED_PROMPT_TAGS_MAX,
    SAVED_PROMPT_TITLE_MAX, SAVED_PROMPTS_CHANNEL, SAVED_PROMPTS_MAX, SavedPrompt, SavedPromptCreatedBy, SavedPromptCreatorKind,
    SavedPromptDeletedPayload, SavedPromptEventType, SavedPromptListResponse, SavedPromptWorkflowUse, WorkflowProject, WorkflowReferenceUse,
};
use orq_config_3::config_pkg::fs::assert_inside_fs_root;
use orq_config_3::config_pkg::parse_saved_prompts_config;
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use orq_workflows_1::workflows::reference_index::{WorkflowReferenceIndex, callers_key};
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::json::{self, Map, Value};
use rt::path::{is_absolute, join, relative, resolve};
use rt::{Error, ErrorClass, Promise, Result, date, fs, str16};
use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

/// A prompt of [`STARTER_PROMPTS`].
struct StarterPrompt {
    title: &'static str,
    description: &'static str,
    tags: &'static [&'static str],
    pinned: bool,
    body: &'static str,
}

/// The prompts a first run starts with, in this order. Seeded exactly once (when `saved-prompts.json` does not exist yet) and never
/// again: the file existing is the marker, so starters the user deleted stay deleted. Bodies are stored verbatim; "Plan before
/// coding" ends in `Task: ` on purpose, for the user to type the task after inserting it.
const STARTER_PROMPTS: &[StarterPrompt] = &[
    StarterPrompt {
        title: "Review current changes",
        description: "Review the current diff for bugs, regressions, and missing tests. Prioritize findings by severity.",
        tags: &["Review"],
        pinned: true,
        body: "Review the current uncommitted changes on {branch} for bugs, regressions, and missing tests. \
               Prioritize the findings by severity and cite the file and line for each one.\n\n{diff}",
    },
    StarterPrompt {
        title: "Plan before coding",
        description: "Explore the codebase and propose a plan",
        tags: &["Plan"],
        pinned: false,
        body: "Before writing any code, explore the relevant parts of {project} and propose a step-by-step \
               implementation plan: the files you expect to change, the approach, the risks, and any open \
               questions. Wait for my go-ahead before implementing.\n\nTask: ",
    },
    StarterPrompt {
        title: "Fix failing tests",
        description: "Find the root cause and verify the fix",
        tags: &["Debug"],
        pinned: false,
        body: "Run the test suite for {project}, find the root cause of each failing test, and fix it. \
               Re-run the tests to verify the fix. Don't weaken, skip or delete tests to make them pass.",
    },
    StarterPrompt {
        title: "Create a handoff",
        description: "Summarize decisions, changes, and next steps",
        tags: &["Docs"],
        pinned: false,
        body: "Write a handoff note for this session ({date}, branch {branch}): the goal, the decisions made \
               and why, what changed (files and behaviour), what is verified and how, and the open next steps.",
    },
];

rt::string_enum! {
    /// [`SavedPromptError::code`].
    pub enum SavedPromptErrorCode {
        AgentPromptPinRefused = "AGENT_PROMPT_PIN_REFUSED",
        InvalidRequest = "INVALID_REQUEST",
        InvalidProjectPath = "INVALID_PROJECT_PATH",
        SavedPromptNotFound = "SAVED_PROMPT_NOT_FOUND",
        SavedPromptsFull = "SAVED_PROMPTS_FULL",
        SavedPromptsUnavailable = "SAVED_PROMPTS_UNAVAILABLE",
        WorkflowUsesChanged = "WORKFLOW_USES_CHANGED",
    }
}

/// A refusal the routes answer verbatim: `status` with `{ code, message }`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedPromptError {
    /// 400, 403, 404, 409 or 503.
    pub status: i64,
    pub code: SavedPromptErrorCode,
    pub message: String,
}
impl SavedPromptError {
    pub fn new(status: i64, code: SavedPromptErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for SavedPromptError {
    fn name(&self) -> Cow<'static, str> {
        "SavedPromptError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().to_owned())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

/// [`SavedPromptsService::update`]'s and [`SavedPromptsService::delete`]'s options.
#[derive(Clone, Default)]
pub struct WriteOptions {
    /// A write's guard: run in the same synchronous step as the map change it guards; an error refuses it.
    pub precondition: Option<Rc<dyn Fn() -> Result<()>>>,
}

/// [`SavedPromptsService::list`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SavedPromptListOptions {
    /// No record is upgraded with a repository key on the way (no write, no event): for a caller that only needs to look, before any
    /// approval.
    pub read_only: bool,
}

/// What [`SavedPromptsService::new`] takes.
#[derive(Clone)]
pub struct SavedPromptsServiceOptions {
    /// `<appdir>/daemon/saved-prompts.json`.
    pub file: String,
    /// A project prompt's path must be exactly `<workspacesDir>/<workspace>/<project>`… Getters, read at every use like the routes read
    /// `resolved`: `PUT /api/config/daemon` can move both at runtime, without a restart.
    pub workspaces_dir: Rc<dyn Fn() -> String>,
    /// …and must realpath inside this sandbox root (the file browser's `fsRoot`).
    pub fs_root: Rc<dyn Fn() -> String>,
    /// A `GitService` of its own when `None`.
    pub git: Option<Rc<dyn GitOriginReader>>,
    /// `console` when `None`; only `warn` and `error` are used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// The events of [`SavedPromptsService::lifecycle`]: one per changed prompt, for cascades too, and only after its write has ended.
#[derive(Clone, Default)]
pub struct SavedPromptsLifecycle {
    /// "upserted": the whole prompt.
    pub upserted: Emitter<SavedPrompt>,
    /// "deleted".
    pub deleted: Emitter<SavedPromptDeletedPayload>,
}

/// The daemon-owned saved-prompt library behind `/api/saved-prompts`: global prompts plus per-project ones, shared by every client.
/// In-memory map mirrored to `saved-prompts.json` with an atomic tmp+rename write (the todo and recent-projects durability model),
/// with differences that all protect the user's prompts rather than a derived list:
///
/// - a file that does not parse (or names a version this build does not know) is MOVED ASIDE to `saved-prompts.json.corrupt-<stamp>`
///   rather than overwritten by the next write, and the daemon starts empty: never seeded, because the prompts it would seed over may
///   be in that file;
/// - a file that cannot even be READ (permissions, I/O) may be a perfectly good library, so it is neither moved nor written over: the
///   library starts empty and read-only, every mutation a 503 `SAVED_PROMPTS_UNAVAILABLE` refused before it touches memory, as it is
///   when a corrupt file cannot be moved aside (a later failed write is only logged: see `persist`);
/// - whatever the file holds that this build cannot use (a record in a newer shape, an unknown top-level key) is written back verbatim
///   by every write: never listed, never counted toward the cap, never touched by a cascade;
/// - writes are serialized, so overlapping mutations can never land on disk out of order.
///
/// Records are never mutated in place: a change replaces the map entry, so an object already handed to a route or an event stays what
/// it was. Shared as `Rc<SavedPromptsService>`.
pub struct SavedPromptsService {
    prompts: RefCell<IndexMap<String, SavedPrompt>>,
    pub lifecycle: SavedPromptsLifecycle,
    /// The tail of the write chain.
    writes: RefCell<Promise<()>>,
    /// Why the library is read-only this run. Set only by `load`, when the file on disk may hold the user's prompts and cannot be
    /// replaced safely (unreadable, or corrupt and not movable): nothing is written over it.
    blocked_reason: RefCell<Option<String>>,
    /// The file's `prompts` entries this build cannot use, written back verbatim after the library.
    rejected: RefCell<Vec<Value>>,
    /// The file's unknown top-level keys, written back verbatim beside `version` and `prompts`.
    extra: RefCell<Map<String, Value>>,
    file: String,
    workspaces_dir: Rc<dyn Fn() -> String>,
    fs_root: Rc<dyn Fn() -> String>,
    logger: Rc<dyn Logger>,
    git: Rc<dyn GitOriginReader>,
}

impl SavedPromptsService {
    /// An empty library; [`SavedPromptsService::load`] reads the file.
    pub fn new(options: SavedPromptsServiceOptions) -> Rc<Self> {
        Rc::new(Self {
            prompts: RefCell::default(),
            lifecycle: SavedPromptsLifecycle::default(),
            writes: RefCell::new(Promise::resolved(())),
            blocked_reason: RefCell::default(),
            rejected: RefCell::default(),
            extra: RefCell::default(),
            file: options.file,
            workspaces_dir: options.workspaces_dir,
            fs_root: options.fs_root,
            logger: options.logger.unwrap_or_else(console),
            git: options.git.unwrap_or_else(|| GitService::new()),
        })
    }

    /// Read the library. A missing file is a first run: the starters are seeded and written at once, so the file (the "seeded" marker)
    /// exists from then on. A file that does not parse is quarantined; one that cannot be read at all makes the library read-only for
    /// this run (see the type's notes).
    pub async fn load(self: &Rc<Self>) {
        self.prompts.borrow_mut().clear();
        self.rejected.borrow_mut().clear();
        *self.extra.borrow_mut() = Map::new();
        *self.blocked_reason.borrow_mut() = None;
        let text = match fs::read_file_to_string(&self.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => {
                self.seed();
                self.persist().await;
                return;
            }
            Err(error) => {
                let code = error.code().unwrap_or("unknown error");
                self.block(format!("saved-prompts.json could not be read ({code})"), &error.to_string());
                return;
            }
        };

        let parsed = match json::parse(&text).and_then(|value| parse_saved_prompts_config(&value)) {
            Ok(parsed) => parsed,
            Err(error) => return self.quarantine(error.message()).await,
        };
        for record in parsed.prompts {
            self.prompts.borrow_mut().insert(record.id.clone(), record.into());
        }
        let unread = parsed.rejected.len();
        *self.rejected.borrow_mut() = parsed.rejected;
        *self.extra.borrow_mut() = parsed.extra;
        if unread > 0 {
            self.logger.warn(&format!(
                "saved-prompts.json: {unread} prompt(s) this build cannot read (malformed, a newer shape, or a repeated id) are not listed; \
                 they stay in the file untouched."
            ));
        }
        self.bind_repositories().await;
    }

    /// Global prompts plus this repository's prompts, falling back to folder scope without an origin. A prompt is always listed in its
    /// own folder, also when its stored key no longer matches the folder's (the origin changed, or it was keyed before a key needed the
    /// repository's top level): nothing is orphaned and nothing rewritten. Fails when `project_path` is no project.
    pub async fn list(self: &Rc<Self>, project_path: Option<&str>, options: SavedPromptListOptions) -> Result<SavedPromptListResponse> {
        let project = match project_path {
            Some(path) => Some(self.resolve_project_path(&path.into()).await?),
            None => None,
        };
        let project_repo_key = repository_key(&*self.git, project.as_deref()).await;
        // Also picks up a remote added since startup, or an old record whose
        // directory was temporarily unavailable when the library loaded.
        if project_repo_key.is_some() && !options.read_only {
            self.bind_repositories().await;
        }
        let listed = |prompt: &&SavedPrompt| {
            prompt.project_path.is_none()
                || (project.is_some() && (prompt.project_path == project || bound_to(prompt).is_some_and(|key| Some(key) == project_repo_key.as_deref())))
        };
        let prompts = self.prompts.borrow().values().filter(listed).cloned().collect();
        Ok(SavedPromptListResponse { prompts, project_repo_key })
    }

    /// One prompt by id, whatever its scope.
    pub fn get(&self, id: &str) -> Option<SavedPrompt> {
        self.prompts.borrow().get(id).cloned()
    }

    /// Every prompt's id, global and per project (workflow validation names a prompt by id).
    pub fn all_ids(&self) -> Vec<String> {
        self.prompts.borrow().keys().cloned().collect()
    }

    /// Adds a prompt. `request` is a `CreateSavedPromptRequest` as it came off the wire: every field is checked here (400), and
    /// `Value::Null` is a request without a body.
    ///
    /// `principal` is the request's server-stamped caller (TS's default: `USER_PRINCIPAL`): an
    /// agent's create is stamped `createdBy: {kind: "agent", …}` from it, never from the body, whose `createdBy` is ignored, and may not
    /// pin the prompt (403 [`AGENT_PROMPT_PIN_REFUSED`]). Everyone else's prompt is the user's (no `createdBy`).
    pub async fn create(self: &Rc<Self>, request: &Value, principal: &CallerPrincipal) -> Result<SavedPrompt> {
        self.require_writable()?;
        let fields = fields_of(request)?;
        let title = normalize_title(fields.get("title"))?;
        let body = normalize_body(fields.get("body"))?;
        let description = fields.get("description").map_or(Ok(String::new()), normalize_description)?;
        let tags = fields.get("tags").map_or(Ok(Vec::new()), normalize_tags)?;
        let pinned = fields.get("pinned").map_or(Ok(false), normalize_pinned)?;
        let created_by = created_by_of(principal);
        if pinned && created_by.is_some() {
            return Err(pin_refused());
        }
        // An omitted projectPath is a global prompt, the same as an explicit null.
        let project_path = match fields.get("projectPath") {
            None | Some(Value::Null) => None,
            Some(path) => Some(self.resolve_project_path(path).await?),
        };
        let repo_key = repository_key(&*self.git, project_path.as_deref()).await;

        // Counted after the last await, so two racing creates cannot both take the last slot.
        if self.prompts.borrow().len() >= SAVED_PROMPTS_MAX {
            let message = format!("The prompt library is full ({SAVED_PROMPTS_MAX} prompts). Delete one to add another.");
            return Err(SavedPromptError::new(409, SavedPromptErrorCode::SavedPromptsFull, message).into());
        }
        let now = date::now_iso();
        let prompt = SavedPrompt {
            id: rt::crypto::random_uuid(),
            title,
            description,
            body,
            tags,
            project_path,
            repo_key: repo_key.map(Some),
            pinned,
            created_at: now.clone(),
            updated_at: now,
            last_used_at: None,
            use_count: 0,
            created_by,
            extra: Map::new(),
            used_by_workflows: None,
            uses_unknown: None,
            key_order: Default::default(),
        };
        Ok(self.store(prompt).await)
    }

    /// Apply a partial edit (an `UpdateSavedPromptRequest`, checked like [`SavedPromptsService::create`]'s); `projectPath` moves the
    /// prompt between global and a project. A patch that changes nothing answers the prompt as it is: no new `updatedAt`, no write, no
    /// event. `createdBy` never changes. Pinning an agent-created prompt is the user's alone: `pinned: true` on one from any other
    /// `principal` is 403 [`AGENT_PROMPT_PIN_REFUSED`] (unpinning stays open, it only takes the prompt out of the Pinned section).
    pub async fn update(self: &Rc<Self>, id: &str, patch: &Value, principal: &CallerPrincipal, opts: WriteOptions) -> Result<SavedPrompt> {
        self.require_writable()?;
        self.require(id)?;
        let fields = fields_of(patch)?;
        let title = fields.get("title").map(|value| normalize_title(Some(value))).transpose()?;
        let body = fields.get("body").map(|value| normalize_body(Some(value))).transpose()?;
        let description = fields.get("description").map(normalize_description).transpose()?;
        let tags = fields.get("tags").map(normalize_tags).transpose()?;
        let pinned = fields.get("pinned").map(normalize_pinned).transpose()?;
        let scope = match fields.get("projectPath") {
            None => None,
            Some(path) => {
                let project = if path.is_null() { None } else { Some(self.resolve_project_path(path).await?) };
                let key = repository_key(&*self.git, project.as_deref()).await;
                Some((project, key))
            }
        };

        // Re-read after the await: the prompt may have been deleted meanwhile.
        let current = self.require(id)?;
        // From here to the map write nothing awaits: the precondition holds for the write it guards.
        if let Some(precondition) = &opts.precondition {
            precondition()?;
        }
        let by_agent = current.created_by.as_ref().is_some_and(|by| by.kind == SavedPromptCreatorKind::Agent);
        if pinned == Some(true) && !matches!(principal, CallerPrincipal::User) && by_agent {
            return Err(pin_refused());
        }
        let mut next = current.clone();
        if let Some(title) = title {
            next.title = title;
        }
        if let Some(body) = body {
            next.body = body;
        }
        if let Some(description) = description {
            next.description = description;
        }
        if let Some(tags) = tags {
            next.tags = tags;
        }
        if let Some(pinned) = pinned {
            next.pinned = pinned;
        }
        if let Some((project, key)) = scope {
            next.project_path = project;
            next.repo_key = Some(key);
        }
        if same_content(&current, &next) {
            return Ok(current);
        }
        next.updated_at = date::now_iso();
        Ok(self.store(next).await)
    }

    /// An Insert or a Send used the prompt: `lastUsedAt` now, `useCount` + 1. Not an edit, so `updatedAt` stays.
    pub async fn mark_used(self: &Rc<Self>, id: &str) -> Result<SavedPrompt> {
        self.require_writable()?;
        let mut next = self.require(id)?;
        next.last_used_at = Some(date::now_iso());
        next.use_count += 1;
        Ok(self.store(next).await)
    }

    /// Removes a prompt.
    pub async fn delete(self: &Rc<Self>, id: &str, opts: WriteOptions) -> Result<()> {
        self.require_writable()?;
        let current = self.require(id)?;
        if let Some(precondition) = &opts.precondition {
            precondition()?;
        }
        self.prompts.borrow_mut().shift_remove(id);
        self.persist().await;
        self.emit_deleted(&current);
        Ok(())
    }

    /// Only folder-scoped prompts go with a checkout; repository prompts outlive it.
    pub async fn delete_for_project(self: &Rc<Self>, project_path: &str) {
        let target = resolve(&[project_path]);
        self.remove_where(|prompt| bound_to(prompt).is_none() && prompt.project_path.as_ref().is_some_and(|path| resolve(&[path]) == target)).await;
    }

    /// Cascade of a workspace delete: folder prompts go; shared repository prompts stay.
    pub async fn delete_for_workspace(self: &Rc<Self>, workspace_dir: &str) {
        let root = resolve(&[workspace_dir]);
        self.remove_where(|prompt| bound_to(prompt).is_none() && prompt.project_path.as_ref().is_some_and(|path| is_inside(&root, &resolve(&[path])))).await;
    }

    /// Upgrade existing project prompts in place, retaining ids, usage and unknown fields.
    async fn bind_repositories(self: &Rc<Self>) {
        let unbound = |prompt: &SavedPrompt| if bound_to(prompt).is_none() { prompt.project_path.clone() } else { None };
        let paths: IndexSet<String> = self.prompts.borrow().values().filter_map(unbound).collect();
        let keys = rt::promise::all_settled(paths.into_iter().map(|path| {
            let this = self.clone();
            async move {
                // Persisted paths can be stale or outside the current sandbox. Validate
                // before reading Git config, just as create and list do.
                let project = this.resolve_project_path(&Value::from(path.as_str())).await.ok();
                (path, repository_key(&*this.git, project.as_deref()).await)
            }
        }));
        let keys: IndexMap<String, Option<String>> = keys.await.into_iter().collect();
        let mut changed = Vec::new();
        for prompt in self.prompts.borrow_mut().values_mut() {
            let key = unbound(prompt).and_then(|path| keys.get(&path).cloned().flatten()).filter(|key| !key.is_empty());
            if let Some(key) = key {
                prompt.repo_key = Some(Some(key));
                changed.push(prompt.clone());
            }
        }
        if changed.is_empty() {
            return;
        }
        self.persist().await;
        for prompt in &changed {
            self.lifecycle.upserted.emit(prompt);
        }
    }

    fn require(&self, id: &str) -> Result<SavedPrompt> {
        self.get(id).ok_or_else(|| not_found(id))
    }

    /// Every mutation's first step: a read-only library refuses before memory is touched.
    fn require_writable(&self) -> Result<()> {
        let blocked = self.blocked_reason.borrow();
        let Some(reason) = &*blocked else { return Ok(()) };
        let message = format!("Saved prompts are read-only: {reason}. Nothing is saved until the file is fixed and the daemon restarts.");
        Err(SavedPromptError::new(503, SavedPromptErrorCode::SavedPromptsUnavailable, message).into())
    }

    /// Make the library read-only for this run: the file on disk is never written over.
    fn block(&self, reason: String, error: &str) {
        self.logger.error(&format!("{reason}: {error}. Saved prompts are read-only until it is fixed and the daemon restarts."));
        *self.blocked_reason.borrow_mut() = Some(reason);
    }

    /// Replaces (or adds) a prompt, and says so once it is written.
    async fn store(self: &Rc<Self>, prompt: SavedPrompt) -> SavedPrompt {
        self.prompts.borrow_mut().insert(prompt.id.clone(), prompt.clone());
        self.persist().await;
        self.lifecycle.upserted.emit(&prompt);
        prompt
    }

    async fn remove_where(self: &Rc<Self>, matches: impl Fn(&SavedPrompt) -> bool) {
        // A read-only library holds nothing, and a cascade must not fail the delete it follows.
        if self.blocked_reason.borrow().is_some() {
            return;
        }
        let removed: Vec<SavedPrompt> = self.prompts.borrow().values().filter(|prompt| matches(prompt)).cloned().collect();
        if removed.is_empty() {
            return;
        }
        for prompt in &removed {
            self.prompts.borrow_mut().shift_remove(&prompt.id);
        }
        self.persist().await;
        for prompt in &removed {
            self.emit_deleted(prompt);
        }
    }

    fn emit_deleted(&self, prompt: &SavedPrompt) {
        self.lifecycle.deleted.emit(&SavedPromptDeletedPayload { id: prompt.id.clone(), project_path: prompt.project_path.clone() });
    }

    fn seed(&self) {
        // The client lists never-used prompts newest first, so each starter is
        // stamped a millisecond before the one above it: they list in this
        // order, the order the rail's design shows them in.
        let start = date::now();
        for (index, starter) in STARTER_PROMPTS.iter().enumerate() {
            let now = date::iso(start - index as i64);
            let prompt = SavedPrompt {
                id: rt::crypto::random_uuid(),
                title: starter.title.to_owned(),
                description: starter.description.to_owned(),
                body: starter.body.to_owned(),
                tags: starter.tags.iter().map(|tag| (*tag).to_owned()).collect(),
                project_path: None,
                repo_key: None,
                pinned: starter.pinned,
                created_at: now.clone(),
                updated_at: now,
                last_used_at: None,
                use_count: 0,
                created_by: None,
                extra: Map::new(),
                used_by_workflows: None,
                uses_unknown: None,
                key_order: Default::default(),
            };
            self.prompts.borrow_mut().insert(prompt.id.clone(), prompt);
        }
    }

    /// Move a file this build cannot parse out of the way, then write the empty library in its place: the file existing is what says
    /// "already seeded", so the starters never land over a library that was only unparseable. A file that cannot be moved is never
    /// written over either (it may be the only copy of the user's prompts), and the library is read-only instead.
    async fn quarantine(self: &Rc<Self>, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.file, date::now_iso().replace([':', '.'], "-"));
        if let Err(error) = fs::rename(&self.file, &aside).await {
            let code = error.code().unwrap_or("unknown error");
            self.block(format!("saved-prompts.json is corrupt and could not be moved aside ({code})"), &format!("{detail}; {error}"));
            return;
        }
        self.logger.warn(&format!("saved-prompts.json is corrupt ({detail}); moved it to {aside} and started with an empty library."));
        self.persist().await;
    }

    /// Write the whole library (0600): the prompts, then the entries this build could not read and the unknown top-level keys, both
    /// verbatim. Writes are chained and each one serializes the map when it RUNS, not when it was queued, so the last write always
    /// carries the latest state and two overlapping mutations cannot leave the older one on disk. A failed write is logged, not
    /// returned: memory stays authoritative and the next write catches the file up.
    fn persist(self: &Rc<Self>) -> Promise<()> {
        let (this, before) = (self.clone(), self.writes.borrow().clone());
        let write = rt::spawn(async move {
            before.await;
            if this.blocked_reason.borrow().is_some() {
                return;
            }
            let mut prompts: Vec<Value> = this.prompts.borrow().values().map(json::to_value).collect();
            prompts.extend(this.rejected.borrow().iter().cloned());
            let mut data = Map::from_iter([("version".to_owned(), 1.into()), ("prompts".to_owned(), Value::Array(prompts))]);
            data.extend(this.extra.borrow().clone());
            json::order_keys(&mut data);
            let text = format!("{}\n", json::stringify_pretty(&data, 2));
            if let Err(error) = write_file_atomic(&this.file, &text, 0o600, true, WriteFileAtomicOptions::default()).await {
                this.logger.error(&format!("Failed to persist saved prompts {error:?}"));
            }
        });
        *self.writes.borrow_mut() = write.clone();
        write
    }

    /// The stored form of a prompt's project (a request's raw value): [`resolve_project_directory`]. This is also the fallback scope for
    /// directories without a Git origin.
    pub async fn resolve_project_path(&self, value: &Value) -> Result<String> {
        let check = ProjectDirectoryCheck {
            workspaces_dir: (self.workspaces_dir)(),
            fs_root: (self.fs_root)(),
            owner: "prompt",
            quote_max: 200,
            refuse: |message| invalid_project(message),
        };
        resolve_project_directory(value, check).await
    }
}

/// How [`resolve_project_directory`] checks and refuses.
pub struct ProjectDirectoryCheck {
    pub workspaces_dir: String,
    pub fs_root: String,
    /// What the project scopes ("prompt", "secret"), as the refusals name it.
    pub owner: &'static str,
    /// The most characters of the value a refusal quotes.
    pub quote_max: usize,
    pub refuse: fn(String) -> Error,
}

/// The stored form of a project path that scopes a saved prompt or a secret, validated the way `POST /api/projects/recent` validates its
/// path: exactly `<workspacesDir>/<workspace>/<project>` (both names through `is_valid_name`), realpath'd inside the sandbox root, an
/// existing directory. Answered spelled the way `ProjectSummary.path` is (the raw join, symlinks NOT resolved, no trailing slash), never
/// the realpath.
pub async fn resolve_project_directory(value: &Value, check: ProjectDirectoryCheck) -> Result<String> {
    let ProjectDirectoryCheck { workspaces_dir, fs_root, owner, quote_max, refuse } = check;
    let Some(value) = value.as_str().filter(|value| is_absolute(value)) else {
        return Err(refuse(format!("projectPath must be an absolute project directory, or null for a global {owner}.")));
    };
    let shown = excerpt(value, quote_max);
    let Some(described) = describe_project_path(&workspaces_dir, value) else {
        return Err(refuse(format!("projectPath must be a project directory, <workspaces>/<workspace>/<project>: {shown}")));
    };
    let path = join(&[&workspaces_dir, &described.workspace, &described.name]);
    if assert_inside_fs_root(&fs_root, &path).await.is_err() {
        return Err(refuse(format!("projectPath is outside the sandbox: {shown}")));
    }
    // Missing or unreadable: not a project.
    if !fs::stat(&path).await.is_ok_and(|stat| stat.is_directory()) {
        return Err(refuse(format!("projectPath is not an existing directory: {shown}")));
    }
    Ok(path)
}

/// The repo identity that shares a project's saved prompts and secrets with its other checkouts. Local Git config only: no network
/// access, and no remote credentials leave this function. Only a project that IS its repository's top level (realpath'd, so a symlinked
/// spelling still counts) has a key: git searches upward, and a plain folder inside some other repository must not take that repository's
/// origin and share what is its own; it keeps folder scope.
pub async fn repository_key(git: &dyn GitOriginReader, project: Option<&str>) -> Option<String> {
    let project = project?;
    let top = git.top_level(project).await.ok()??;
    let (top_real, project_real) = futures::try_join!(fs::realpath(&top), fs::realpath(project)).ok()?;
    if top_real != project_real {
        return None;
    }
    repo_key_of(&git.remote_url(project).await.ok()??)
}

/// Every library change → the `/events` bus, on `SAVED_PROMPTS_CHANNEL`. `/events` streams every channel to every client, so this is
/// all it takes for the web and desktop clients to update live.
pub fn publish_saved_prompt_events(service: &SavedPromptsService, broadcaster: Rc<dyn EventPublisher>) {
    let upserts = broadcaster.clone();
    service.lifecycle.upserted.on(move |prompt| upserts.publish(SAVED_PROMPTS_CHANNEL, SavedPromptEventType::Upserted.as_str(), json::to_value(prompt)));
    service.lifecycle.deleted.on(move |payload| broadcaster.publish(SAVED_PROMPTS_CHANNEL, SavedPromptEventType::Deleted.as_str(), json::to_value(payload)));
}

/// What a create by `principal` is stamped with: an agent's chat, else nothing (the user's).
fn created_by_of(principal: &CallerPrincipal) -> Option<SavedPromptCreatedBy> {
    let agent = principal.as_agent()?;
    let named = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    Some(SavedPromptCreatedBy {
        kind: SavedPromptCreatorKind::Agent,
        thread_id: Some(agent.thread_id.clone()),
        agent: named(&agent.agent),
        title: named(&agent.title),
        extra: Map::new(),
    })
}

fn pin_refused() -> Error {
    let message = "An agent-created prompt can be pinned only by the user, in the prompt library.";
    SavedPromptError::new(403, SavedPromptErrorCode::AgentPromptPinRefused, message).into()
}

/// The workflows whose agent blocks use a prompt (disabled blocks too), each once, in the store's order, as list rows name them
/// (`usedByWorkflows`). An agent's edit of a used prompt needs a `workflows` approval card; the agent tools read the index themselves and
/// fail closed when it cannot tell.
fn saved_prompt_workflow_uses(uses: Vec<WorkflowReferenceUse>, workspaces_dir: Option<&str>) -> Vec<SavedPromptWorkflowUse> {
    let named = uses.into_iter().map(|used| SavedPromptWorkflowUse {
        workspace: workflow_workspace(&used.reference.project, workspaces_dir).filter(|workspace| !workspace.is_empty()),
        workflow_id: used.reference.workflow_id,
        name: used.reference.name,
    });
    named.collect()
}

/// The workspace of a workflow's own project: a temp project's, or an existing project's under `workspaces_dir`.
fn workflow_workspace(project: &WorkflowProject, workspaces_dir: Option<&str>) -> Option<String> {
    match project {
        WorkflowProject::Other(_) => None,
        WorkflowProject::Temp { workspace, .. } => Some(workspace.clone()),
        WorkflowProject::Existing { project_path, .. } => {
            let workspaces_dir = workspaces_dir.filter(|dir| !dir.is_empty())?;
            describe_project_path(workspaces_dir, project_path).map(|described| described.workspace)
        }
    }
}

/// Where a list row's workflow uses come from; without an index, no prompt has any.
#[derive(Default)]
struct UsesLookup {
    index: Option<Rc<WorkflowReferenceIndex>>,
    workspaces_dir: Option<String>,
}

/// A prompt as a list row: `usedByWorkflows` / `usesUnknown` from `uses`, never stored values; absent when none / known.
fn list_row(mut prompt: SavedPrompt, uses: &UsesLookup) -> SavedPrompt {
    for stored in ["usedByWorkflows", "usesUnknown"] {
        prompt.extra.shift_remove(stored);
    }
    prompt.used_by_workflows = None;
    prompt.uses_unknown = None;
    if let Some(index) = &uses.index {
        let answer = index.prompt_uses(&prompt.id);
        let workflows = saved_prompt_workflow_uses(answer.workflows, uses.workspaces_dir.as_deref());
        prompt.used_by_workflows = (!workflows.is_empty()).then_some(workflows);
        prompt.uses_unknown = answer.unknown_reason.is_some().then_some(true);
    }
    prompt
}

/// What [`register_saved_prompt_routes`] needs.
#[derive(Clone)]
pub struct SavedPromptRoutesDeps {
    pub service: Rc<SavedPromptsService>,
    /// The workflow store's reference index, read per list request (`usedByWorkflows`); `None`, or answering `None`: no workflow store
    /// (the rows carry none).
    pub workflow_references: Option<Rc<dyn Fn() -> Option<Rc<WorkflowReferenceIndex>>>>,
    /// The workspaces root, read per request, to name each referencing workflow's workspace.
    pub workspaces_dir: Option<Rc<dyn Fn() -> String>>,
}

impl SavedPromptRoutesDeps {
    fn index(&self) -> Option<Rc<WorkflowReferenceIndex>> {
        self.workflow_references.as_ref().and_then(|read| read())
    }
    fn uses(&self) -> UsesLookup {
        UsesLookup { index: self.index(), workspaces_dir: self.workspaces_dir.as_ref().map(|read| read()) }
    }

    /// `expectWorkflowUses` (body; `?expectWorkflowUses=a,b` on DELETE, empty: none): the workflow uses an agent tool's check or card
    /// judged, re-read from the reference index in the write's own step.
    fn uses_precondition(&self, id: &str, expected: Option<&Value>) -> Result<WriteOptions> {
        let Some(expected) = expected else { return Ok(WriteOptions::default()) };
        let ids = expected.as_array().and_then(|ids| ids.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
        let Some(ids) = ids else { return Err(invalid("expectWorkflowUses must be a list of workflow ids.")) };
        let (deps, id, wanted) = (self.clone(), id.to_owned(), callers_key(&ids));
        let changed = |message: String| Err(SavedPromptError::new(409, SavedPromptErrorCode::WorkflowUsesChanged, message).into());
        let precondition = move || {
            // A precondition with no index to check it against cannot hold: refused, never read as "no uses".
            let Some(index) = deps.index() else {
                return changed("Orquester cannot check which workflows use this prompt (no workflow index); nothing was saved.".to_owned());
            };
            let now = index.prompt_uses(&id);
            if let Some(reason) = now.unknown_reason.filter(|reason| !reason.is_empty()) {
                return changed(format!("Orquester cannot tell which workflows use this prompt ({reason}); nothing was saved."));
            }
            if callers_key(&now.workflows.iter().map(|used| used.reference.workflow_id.as_str()).collect::<Vec<_>>()) != wanted {
                return changed("The workflows that use this prompt changed since it was read; nothing was saved. Read it again.".to_owned());
            }
            Ok(())
        };
        Ok(WriteOptions { precondition: Some(Rc::new(precondition)) })
    }
}

/// Map a saved-prompt route failure to the wire: a [`SavedPromptError`] carries its own status and code; anything else is an unexpected
/// 500.
fn saved_prompt_error(reply: &Reply, error: &Error) -> Result<Payload> {
    let (status, code) = match error.downcast_ref::<SavedPromptError>() {
        Some(error) => (error.status, error.code.as_str()),
        None => (500, "SAVED_PROMPTS_ERROR"),
    };
    reply.code(status).send(serde_json::json!({ "code": code, "message": error.message() }))
}

/// A handler's answer: `value` with `status`, or the refusal.
fn answer<T: serde::Serialize>(reply: &Reply, status: i64, value: Result<T>) -> Result<Payload> {
    match value {
        Ok(value) => reply.code(status).send_json(&value),
        Err(error) => saved_prompt_error(reply, &error),
    }
}

fn invalid(message: impl Into<String>) -> Error {
    SavedPromptError::new(400, SavedPromptErrorCode::InvalidRequest, message).into()
}

fn invalid_project(message: impl Into<String>) -> Error {
    SavedPromptError::new(400, SavedPromptErrorCode::InvalidProjectPath, message).into()
}

fn not_found(id: &str) -> Error {
    SavedPromptError::new(404, SavedPromptErrorCode::SavedPromptNotFound, format!("No saved prompt with id {}.", excerpt(id, 200))).into()
}

/// A user-supplied string quoted in an error message, bounded.
fn excerpt(value: &str, max: usize) -> String {
    if str16::len(value) > max { format!("{}…", str16::slice(value, 0, max as i64)) } else { value.to_owned() }
}

/// The request body as a field bag. Every field is checked at runtime: it is JSON off the wire.
fn fields_of(input: &Value) -> Result<&Map<String, Value>> {
    input.as_object().ok_or_else(|| invalid("The request body must be a JSON object."))
}

fn normalize_title(value: Option<&Value>) -> Result<String> {
    let Some(value) = value.and_then(Value::as_str) else { return Err(invalid("title must be a string.")) };
    let title = str16::trim(value);
    if title.is_empty() {
        return Err(invalid("title must not be empty."));
    }
    let length = str16::len(title);
    if length > SAVED_PROMPT_TITLE_MAX {
        return Err(invalid(format!("title must be at most {SAVED_PROMPT_TITLE_MAX} characters (got {length}).")));
    }
    Ok(title.to_owned())
}

/// Kept exactly as written: whitespace is part of a template (a trailing `Task: ` is deliberate).
fn normalize_body(value: Option<&Value>) -> Result<String> {
    let Some(value) = value.and_then(Value::as_str) else { return Err(invalid("body must be a string.")) };
    if str16::trim(value).is_empty() {
        return Err(invalid("body must not be empty."));
    }
    let length = str16::len(value);
    if length > SAVED_PROMPT_BODY_MAX {
        return Err(invalid(format!("body must be at most {SAVED_PROMPT_BODY_MAX} characters (got {length}).")));
    }
    Ok(value.to_owned())
}

fn normalize_description(value: &Value) -> Result<String> {
    let Some(value) = value.as_str() else { return Err(invalid("description must be a string.")) };
    let description = str16::trim(value);
    let length = str16::len(description);
    if length > SAVED_PROMPT_DESCRIPTION_MAX {
        return Err(invalid(format!("description must be at most {SAVED_PROMPT_DESCRIPTION_MAX} characters (got {length}).")));
    }
    Ok(description.to_owned())
}

/// Tags in the user's order: each trimmed, blanks dropped, duplicates dropped case-insensitively (the first spelling wins), then held to
/// the limits, so `["Review", "review "]` is one tag, not a refusal.
fn normalize_tags(value: &Value) -> Result<Vec<String>> {
    let no_list = || invalid("tags must be an array of strings.");
    let mut tags = Vec::new();
    let mut seen = IndexSet::new();
    for entry in value.as_array().ok_or_else(no_list)? {
        let tag = str16::trim(entry.as_str().ok_or_else(no_list)?);
        if tag.is_empty() {
            continue;
        }
        if str16::len(tag) > SAVED_PROMPT_TAG_MAX {
            return Err(invalid(format!("Each tag must be at most {SAVED_PROMPT_TAG_MAX} characters: \"{}\".", excerpt(tag, 40))));
        }
        if seen.insert(tag.to_lowercase()) {
            tags.push(tag.to_owned());
        }
    }
    if tags.len() > SAVED_PROMPT_TAGS_MAX {
        return Err(invalid(format!("At most {SAVED_PROMPT_TAGS_MAX} tags are allowed (got {}).", tags.len())));
    }
    Ok(tags)
}

fn normalize_pinned(value: &Value) -> Result<bool> {
    value.as_bool().ok_or_else(|| invalid("pinned must be a boolean."))
}

/// Whether an edit changed anything a user can see (the stamps aside).
fn same_content(a: &SavedPrompt, b: &SavedPrompt) -> bool {
    a.title == b.title
        && a.description == b.description
        && a.body == b.body
        && a.pinned == b.pinned
        && a.project_path == b.project_path
        && a.repo_key.as_ref().and_then(Option::as_ref) == b.repo_key.as_ref().and_then(Option::as_ref)
        && a.tags == b.tags
}

/// The prompt's repository, unless it has none: `null`, absent or "".
fn bound_to(prompt: &SavedPrompt) -> Option<&str> {
    prompt.repo_key.as_ref().and_then(Option::as_deref).filter(|key| !key.is_empty())
}

/// `path` is `root` or below it.
fn is_inside(root: &str, path: &str) -> bool {
    let rel = relative(root, path);
    rel.is_empty() || !(rel == ".." || rel.starts_with("../") || is_absolute(&rel))
}

/// The right rail's library routes, `/api/saved-prompts` (channel "saved-prompts"). Both transports, like /api/todos (no secret is
/// returned). Refusals are [`SavedPromptError`]'s own status + `{ code, message }`: 400 INVALID_REQUEST / INVALID_PROJECT_PATH, 403
/// AGENT_PROMPT_PIN_REFUSED, 404 SAVED_PROMPT_NOT_FOUND, 409 SAVED_PROMPTS_FULL / WORKFLOW_USES_CHANGED, 503 SAVED_PROMPTS_UNAVAILABLE.
/// A missing `projectPath` lists the global prompts only.
///
/// Who calls is `request.principal`, stamped server-side (`request.get::<CallerPrincipal>("principal")`, the user when absent; never a
/// body field or a header a client chooses): a create by an agent is `createdBy: agent`, and only the user may pin an agent-created
/// prompt.
pub fn register_saved_prompt_routes(app: &Fastify, deps: SavedPromptRoutesDeps) {
    let list = deps.clone();
    app.get("/api/saved-prompts", move |request, reply| {
        let deps = list.clone();
        async move {
            let query = request.query();
            let listed = async {
                // A repeated one is a list, which is no path.
                if query.has("projectPath") && query.get("projectPath").is_none() {
                    deps.service.resolve_project_path(&Value::Null).await?;
                }
                let project_path = query.get("projectPath").filter(|path| !path.is_empty());
                let mut listed = deps.service.list(project_path, SavedPromptListOptions { read_only: query.get("readOnly") == Some("1") }).await?;
                // `?usedByWorkflows=omit`: the caller reads the reference index itself, no lookup here.
                let by_prompt = if query.get("usedByWorkflows") == Some("omit") { UsesLookup::default() } else { deps.uses() };
                listed.prompts = listed.prompts.into_iter().map(|prompt| list_row(prompt, &by_prompt)).collect();
                Ok(listed)
            };
            let listed = listed.await;
            answer(&reply, 200, listed)
        }
    });

    // One prompt by id, whatever its scope: the lookup the workflow engine renders an agent block's
    // saved prompt with (`service.get`), so a workflow card shows exactly what a run would use,
    // a repository prompt no current checkout lists included.
    let one = deps.clone();
    app.get("/api/saved-prompts/:id", move |request, reply| {
        let deps = one.clone();
        async move {
            let id = request.param("id");
            answer(&reply, 200, deps.service.get(id).map(|prompt| list_row(prompt, &deps.uses())).ok_or_else(|| not_found(id)))
        }
    });

    let caller = |request: &fastify::Request| request.get::<CallerPrincipal>("principal").unwrap_or_default();

    let service = deps.service.clone();
    app.post("/api/saved-prompts", move |request, reply| {
        let service = service.clone();
        async move {
            let created = service.create(&request.body_value().unwrap_or_default(), &caller(&request)).await;
            answer(&reply, 201, created)
        }
    });

    let edit = deps.clone();
    app.put("/api/saved-prompts/:id", move |request, reply| {
        let deps = edit.clone();
        async move {
            let id = request.param("id");
            // The precondition is not a field of the prompt: taken off the patch (a non-object body is the service's to refuse).
            let mut patch = request.body_value().unwrap_or_default();
            let expected = patch.as_object_mut().and_then(|patch| patch.shift_remove("expectWorkflowUses"));
            let updated = async {
                let opts = deps.uses_precondition(id, expected.as_ref())?;
                deps.service.update(id, &patch, &caller(&request), opts).await
            };
            let updated = updated.await;
            answer(&reply, 200, updated)
        }
    });

    let remove = deps.clone();
    app.delete("/api/saved-prompts/:id", move |request, reply| {
        let deps = remove.clone();
        async move {
            let id = request.param("id");
            let query = request.query();
            let deleted = async {
                let expected = query.get("expectWorkflowUses");
                if query.has("expectWorkflowUses") && expected.is_none() {
                    return Err(invalid("expectWorkflowUses must be a comma-separated list of workflow ids."));
                }
                let expected = expected.map(|ids| Value::from_iter(ids.split(',').filter(|id| !id.is_empty())));
                let opts = deps.uses_precondition(id, expected.as_ref())?;
                deps.service.delete(id, opts).await
            };
            match deleted.await {
                Ok(()) => reply.code(204).send(()),
                Err(error) => saved_prompt_error(&reply, &error),
            }
        }
    });

    // An Insert or a Send used the prompt: `lastUsedAt` now, `useCount` + 1. No body.
    let service = deps.service;
    app.post("/api/saved-prompts/:id/used", move |request, reply| {
        let service = service.clone();
        async move {
            let used = service.mark_used(request.param("id")).await;
            answer(&reply, 200, used)
        }
    });
}

#[cfg(test)]
#[path = "saved_prompts_test.rs"]
mod saved_prompts_test;
