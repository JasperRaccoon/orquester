//! Port of apps/daemon/src/workflows/reference-index.ts
//!
//! Automated workflows: the reference index the definitions store keeps (`WorkflowService::references`).
//!
//! What it maps, for every stored definition:
//! - workflow → the sub-workflows its `workflow` blocks run, and the reverse (who runs it, directly or through others): what a chat
//!   grant must also cover before it covers an edit or delete;
//! - saved prompt → the workflows whose agent blocks use it (and those blocks);
//! - Agent Profile → the workflows whose agent blocks launch with it (and those blocks).
//!
//! The rules are the shared ones (`members_of`, `saved_prompt_id_of_node`, `session_profile_id_of_node`), which the MCP's previews
//! use too: one source for "calls" and "uses". The index is global, not per project (a workflow in one project may run, or use a
//! prompt of, another), and each answer names every workflow's own project (its `workspace` is left `None`: the routes add it).
//!
//! It changes only with the store's map, in the same synchronous step (`WorkflowService` calls `set` / `delete` where it sets or
//! deletes the map entry, and `rebuild` from `load`), so an answer never lags a save that has landed; `version` moves with every
//! change, for callers that compare answers.
//!
//! Fail closed. A record `workflows.json` holds that this build cannot read (a newer shape, a repeated id) is kept as its strings:
//! one that mentions an id makes that id's callers, and a prompt's uses, UNKNOWN (`unknown_reason`), never "none". Before the first
//! rebuild, and while the file cannot be read at all, every answer is unknown.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{Workflow, WorkflowReference, WorkflowReferenceNode, WorkflowReferenceUse};
use serde_json::Value;
use std::cell::RefCell;
use std::rc::Rc;

/// [`WorkflowReferenceIndex::callers`]' answer.
#[derive(Clone, Debug, PartialEq)]
pub struct CallersAnswer {
    pub version: i64,
    /// `None`: unknown, and `unknown_reason` says why (it is set exactly then).
    pub callers: Option<Vec<WorkflowReference>>,
    pub unknown_reason: Option<String>,
}

/// The workflows whose agent blocks use a saved prompt.
#[derive(Clone, Debug, PartialEq)]
pub struct PromptUsesAnswer {
    pub version: i64,
    pub workflows: Vec<WorkflowReferenceUse>,
    /// Set when there may be more.
    pub unknown_reason: Option<String>,
}

/// The workflows whose agent blocks launch with an Agent Profile: the shape of [`PromptUsesAnswer`].
pub type ProfileUsesAnswer = PromptUsesAnswer;

/// What [`WorkflowReferenceIndex::rebuild`] reads of the store's state.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReferenceIndexSource<'a> {
    /// Its readable definitions.
    pub workflows: &'a [Rc<Workflow>],
    /// The records it keeps but cannot read.
    pub unreadable: &'a [Value],
    /// When the file could not be read at all, why: every answer is then unknown.
    pub unavailable: Option<&'a str>,
}

const NOT_LOADED: &str = "the workflow definitions are not loaded yet";

type NodesById = IndexMap<String, Vec<WorkflowReferenceNode>>;

#[expect(dead_code, reason = "surface stage")]
struct Entry {
    info: WorkflowReference,
    /// Insertion order: answers list workflows as the store does.
    seq: u64,
    calls: Vec<String>,
    /// promptId → the agent blocks using it.
    prompts: NodesById,
    /// Agent Profile id → the agent blocks launching with it.
    profiles: NodesById,
}

#[expect(dead_code, reason = "surface stage")]
struct State {
    entries: IndexMap<String, Entry>,
    /// child id → the workflows whose blocks run it directly.
    callers_of: IndexMap<String, IndexSet<String>>,
    /// prompt id → the workflows whose agent blocks use it.
    prompt_users: IndexMap<String, IndexSet<String>>,
    /// Agent Profile id → the workflows whose agent blocks launch with it.
    profile_users: IndexMap<String, IndexSet<String>>,
    /// The strings of each record the store keeps but cannot read.
    opaque: Vec<Vec<String>>,
    /// Why every answer is unknown, if it is.
    unavailable: Option<String>,
    seq: u64,
    version: i64,
}

/// The index, shared as `Rc<WorkflowReferenceIndex>`. Every method is one synchronous step.
pub struct WorkflowReferenceIndex(RefCell<State>);

impl Default for WorkflowReferenceIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkflowReferenceIndex {
    /// An index with nothing loaded: every answer is unknown.
    pub fn new() -> Self {
        Self(RefCell::new(State {
            entries: IndexMap::new(),
            callers_of: IndexMap::new(),
            prompt_users: IndexMap::new(),
            profile_users: IndexMap::new(),
            opaque: Vec::new(),
            unavailable: Some(NOT_LOADED.into()),
            seq: 0,
            version: 0,
        }))
    }

    /// Moves with every change.
    pub fn version(&self) -> i64 {
        self.0.borrow().version
    }

    /// Start over from the store's state.
    pub fn rebuild(&self, source: ReferenceIndexSource<'_>) {
        todo!("{source:?}")
    }

    /// A definition saved (created, replaced, patched, duplicated).
    pub fn set(&self, workflow: &Workflow) {
        todo!("{}", workflow.id)
    }

    /// A definition deleted.
    pub fn delete(&self, id: &str) {
        todo!("{id}")
    }

    /// The sub-workflow ids `id`'s blocks run (none when it is not stored).
    pub fn calls(&self, id: &str) -> Vec<String> {
        todo!("{id}")
    }

    /// Every workflow that runs `id` as a sub-workflow, directly or through others.
    pub fn callers(&self, id: &str) -> CallersAnswer {
        todo!("{id}")
    }

    /// The callers' ids, sorted and joined by "," ("" for none); `None` when unknown. What a precondition compares.
    pub fn callers_key(&self, id: &str) -> Option<String> {
        todo!("{id}")
    }

    /// Every stored workflow whose agent blocks use `prompt_id`, with those blocks; `unknown_reason` when it may be more.
    pub fn prompt_uses(&self, prompt_id: &str) -> PromptUsesAnswer {
        todo!("{prompt_id}")
    }

    /// Every stored workflow whose agent blocks launch with Agent Profile `profile_id`, with those blocks; `unknown_reason` when it
    /// may be more.
    pub fn profile_uses(&self, profile_id: &str) -> ProfileUsesAnswer {
        todo!("{profile_id}")
    }
}

/// A caller set as one comparable string: the ids, each once, sorted (UTF-16), joined by ",".
pub fn callers_key<S: AsRef<str>>(ids: &[S]) -> String {
    todo!("{}", ids.len())
}
