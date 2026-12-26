//! Port of apps/daemon/src/saved-prompts.ts
use crate::broadcaster::EventPublisher;
use crate::git::{GitOriginReader, GitService};
use fastify::Fastify;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{
    AGENT_PROMPT_PIN_REFUSED, CallerPrincipal, SAVED_PROMPT_WORKFLOW_USES_CHANGED, SavedPrompt, SavedPromptDeletedPayload, SavedPromptListResponse,
};
use orq_workflows_1::workflows::reference_index::WorkflowReferenceIndex;
use rt::console::{Logger, console};
use rt::events::Emitter;
use rt::json::{Map, Value};
use rt::{ErrorClass, Promise, Result};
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

/// The events of [`SavedPromptsService::lifecycle`]: one per changed prompt, for cascades too, and only after the change is written.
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
///   when a corrupt file cannot be moved aside. Memory and disk never disagree, and no client is told a change was saved when nothing
///   reached disk;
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
        todo!()
    }

    /// Global prompts plus this repository's prompts, falling back to folder scope without an origin. A prompt is always listed in its
    /// own folder, also when its stored key no longer matches the folder's (the origin changed, or it was keyed before a key needed the
    /// repository's top level): nothing is orphaned and nothing rewritten. Fails when `project_path` is no project.
    pub async fn list(self: &Rc<Self>, project_path: Option<&str>, options: SavedPromptListOptions) -> Result<SavedPromptListResponse> {
        todo!("{project_path:?} {options:?}")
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
    /// `principal` is the request's server-stamped caller (unified MCP design 2026-10-15 D-16; TS's default: `USER_PRINCIPAL`): an
    /// agent's create is stamped `createdBy: {kind: "agent", …}` from it, never from the body, whose `createdBy` is ignored, and may not
    /// pin the prompt (403 [`AGENT_PROMPT_PIN_REFUSED`]). Everyone else's prompt is the user's (no `createdBy`).
    pub async fn create(self: &Rc<Self>, request: &Value, principal: &CallerPrincipal) -> Result<SavedPrompt> {
        todo!("{request} {principal:?}")
    }

    /// Apply a partial edit (an `UpdateSavedPromptRequest`, checked like [`SavedPromptsService::create`]'s); `projectPath` moves the
    /// prompt between global and a project. A patch that changes nothing answers the prompt as it is: no new `updatedAt`, no write, no
    /// event. `createdBy` never changes. Pinning an agent-created prompt is the user's alone: `pinned: true` on one from any other
    /// `principal` is 403 [`AGENT_PROMPT_PIN_REFUSED`] (unpinning stays open, it only takes the prompt out of the Pinned section).
    pub async fn update(self: &Rc<Self>, id: &str, patch: &Value, principal: &CallerPrincipal, opts: WriteOptions) -> Result<SavedPrompt> {
        todo!("{id} {patch} {principal:?} {}", opts.precondition.is_some())
    }

    /// An Insert or a Send used the prompt: `lastUsedAt` now, `useCount` + 1. Not an edit, so `updatedAt` stays.
    pub async fn mark_used(self: &Rc<Self>, id: &str) -> Result<SavedPrompt> {
        todo!("{id}")
    }

    /// Removes a prompt.
    pub async fn delete(self: &Rc<Self>, id: &str, opts: WriteOptions) -> Result<()> {
        todo!("{id} {}", opts.precondition.is_some())
    }

    /// Only folder-scoped prompts go with a checkout; repository prompts outlive it.
    pub async fn delete_for_project(self: &Rc<Self>, project_path: &str) {
        todo!("{project_path}")
    }

    /// Cascade of a workspace delete: folder prompts go; shared repository prompts stay.
    pub async fn delete_for_workspace(self: &Rc<Self>, workspace_dir: &str) {
        todo!("{workspace_dir}")
    }

    /// The stored form of a prompt's project (a request's raw value), validated the way `POST /api/projects/recent` validates its path:
    /// exactly `<workspacesDir>/<workspace>/<project>` (both names through `is_valid_name`), realpath'd inside the sandbox root, an
    /// existing directory. Answered spelled the way `ProjectSummary.path` is (the raw join, symlinks NOT resolved, no trailing slash),
    /// never the realpath. This is also the fallback scope for directories without a Git origin.
    pub async fn resolve_project_path(&self, value: &Value) -> Result<String> {
        todo!("{value}")
    }
}

/// Every library change → the `/events` bus, on `SAVED_PROMPTS_CHANNEL`. `/events` streams every channel to every client, so this is
/// all it takes for the web and desktop clients to update live.
pub fn publish_saved_prompt_events(service: &SavedPromptsService, broadcaster: Rc<dyn EventPublisher>) {
    todo!("{} {}", service.file, Rc::strong_count(&broadcaster))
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

/// The right rail's library routes, `/api/saved-prompts` (channel "saved-prompts"). Both transports, like /api/todos (no secret is
/// returned). Refusals are [`SavedPromptError`]'s own status + `{ code, message }`: 400 INVALID_REQUEST / INVALID_PROJECT_PATH, 403
/// AGENT_PROMPT_PIN_REFUSED, 404 SAVED_PROMPT_NOT_FOUND, 409 SAVED_PROMPTS_FULL / WORKFLOW_USES_CHANGED, 503 SAVED_PROMPTS_UNAVAILABLE.
/// A missing `projectPath` lists the global prompts only.
///
/// Who calls is `request.principal`, stamped server-side (`request.get::<CallerPrincipal>("principal")`, the user when absent; never a
/// body field or a header a client chooses): a create by an agent is `createdBy: agent`, and only the user may pin an agent-created
/// prompt.
pub fn register_saved_prompt_routes(app: &Fastify, deps: SavedPromptRoutesDeps) {
    todo!("{} {}", std::any::type_name_of_val(app), deps.service.file)
}
