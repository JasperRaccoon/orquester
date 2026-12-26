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
use orq_api_5::api_pkg::{
    Workflow, WorkflowNode, WorkflowReference, WorkflowReferenceNode, WorkflowReferenceUse, members_of, saved_prompt_id_of_node,
    session_profile_id_of_node,
};
use rt::str16;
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
const UNREADABLE_RECORD: &str = "a workflow definition this Orquester build cannot read mentions it";

/// Every string in a value (keys too), depth-first: what an unreadable record could reference.
fn strings_of(value: &Value, out: &mut Vec<String>, depth: usize) {
    if depth > 64 {
        return;
    }
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| strings_of(item, out, depth + 1)),
        Value::Object(fields) => {
            for (key, item) in fields {
                out.push(key.clone());
                strings_of(item, out, depth + 1);
            }
        }
        _ => {}
    }
}

type NodesById = IndexMap<String, Vec<WorkflowReferenceNode>>;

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

/// The blocks of `nodes` that name something (`key_of`), by what they name.
fn nodes_by_key(nodes: &[WorkflowNode], key_of: fn(&WorkflowNode) -> Option<&str>) -> NodesById {
    let mut map = NodesById::new();
    for node in nodes {
        if let Some(key) = key_of(node) {
            map.entry(key.to_owned()).or_default().push(WorkflowReferenceNode { id: node.id.clone(), name: node.name.clone() });
        }
    }
    map
}

fn add_user<'a>(users: &mut IndexMap<String, IndexSet<String>>, keys: impl IntoIterator<Item = &'a String>, id: &str) {
    for key in keys {
        users.entry(key.clone()).or_default().insert(id.to_owned());
    }
}

fn drop_user<'a>(users: &mut IndexMap<String, IndexSet<String>>, keys: impl IntoIterator<Item = &'a String>, id: &str) {
    for key in keys {
        if let Some(set) = users.get_mut(key) {
            set.shift_remove(id);
            if set.is_empty() {
                users.shift_remove(key);
            }
        }
    }
}

impl State {
    fn index(&mut self, workflow: &Workflow) {
        let calls: IndexSet<String> = members_of(Some(&workflow.project), &workflow.nodes).child_ids.into_iter().collect();
        let prompts = nodes_by_key(&workflow.nodes, saved_prompt_id_of_node);
        let profiles = nodes_by_key(&workflow.nodes, session_profile_id_of_node);
        let id = &workflow.id;
        add_user(&mut self.callers_of, &calls, id);
        add_user(&mut self.prompt_users, prompts.keys(), id);
        add_user(&mut self.profile_users, profiles.keys(), id);
        let seq = match self.entries.get(id) {
            Some(previous) => previous.seq,
            None => {
                self.seq += 1;
                self.seq
            }
        };
        let info = WorkflowReference {
            workflow_id: id.clone(),
            name: workflow.name.clone(),
            enabled: workflow.enabled,
            revision: workflow.revision,
            project: workflow.project.clone(),
            workspace: None,
        };
        self.entries.insert(id.clone(), Entry { info, seq, calls: calls.into_iter().collect(), prompts, profiles });
    }

    /// Drop `id`'s edges (its entry stays until replaced or deleted).
    fn unindex(&mut self, id: &str) {
        let Some(entry) = self.entries.get(id) else { return };
        drop_user(&mut self.callers_of, &entry.calls, id);
        drop_user(&mut self.prompt_users, entry.prompts.keys(), id);
        drop_user(&mut self.profile_users, entry.profiles.keys(), id);
    }

    fn mentioned_by_opaque<'a>(&self, ids: impl IntoIterator<Item = &'a str> + Clone) -> bool {
        self.opaque.iter().flatten().any(|text| ids.clone().into_iter().any(|id| text.contains(id)))
    }

    fn callers(&self, id: &str) -> CallersAnswer {
        let version = self.version;
        let unknown = |reason: &str| CallersAnswer { version, callers: None, unknown_reason: Some(reason.to_owned()) };
        if let Some(reason) = &self.unavailable {
            return unknown(reason);
        }
        let mut found: Vec<WorkflowReference> = Vec::new();
        let mut seen: IndexSet<&str> = IndexSet::from([id]);
        let mut frontier: Vec<&str> = vec![id];
        while !frontier.is_empty() {
            let mut level: Vec<&Entry> = Vec::new();
            for child in frontier {
                for parent in self.callers_of.get(child).into_iter().flatten() {
                    if seen.insert(parent) {
                        level.extend(self.entries.get(parent));
                    }
                }
            }
            level.sort_by_key(|entry| entry.seq);
            found.extend(level.iter().map(|entry| entry.info.clone()));
            frontier = level.iter().map(|entry| entry.info.workflow_id.as_str()).collect();
        }
        // An unreadable record that names the workflow, or any of its callers, may run it.
        if self.mentioned_by_opaque(seen.iter().copied()) {
            return unknown(UNREADABLE_RECORD);
        }
        CallersAnswer { version, callers: Some(found), unknown_reason: None }
    }

    fn uses(&self, id: &str, users: &IndexMap<String, IndexSet<String>>, blocks: fn(&Entry) -> &NodesById) -> PromptUsesAnswer {
        let mut entries: Vec<&Entry> = users.get(id).into_iter().flatten().filter_map(|workflow_id| self.entries.get(workflow_id)).collect();
        entries.sort_by_key(|entry| entry.seq);
        let workflows = entries
            .into_iter()
            .map(|entry| WorkflowReferenceUse { reference: entry.info.clone(), nodes: blocks(entry).get(id).cloned().unwrap_or_default() })
            .collect();
        let unknown_reason = match &self.unavailable {
            // An empty reason is dropped here, unlike in `callers`.
            Some(reason) => Some(reason.clone()).filter(|reason| !reason.is_empty()),
            None => self.mentioned_by_opaque([id]).then(|| UNREADABLE_RECORD.to_owned()),
        };
        PromptUsesAnswer { version: self.version, workflows, unknown_reason }
    }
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
        let state = &mut *self.0.borrow_mut();
        state.entries.clear();
        state.callers_of.clear();
        state.prompt_users.clear();
        state.profile_users.clear();
        state.opaque = source
            .unreadable
            .iter()
            .map(|record| {
                let mut strings = Vec::new();
                strings_of(record, &mut strings, 0);
                strings
            })
            .collect();
        state.unavailable = source.unavailable.map(str::to_owned);
        for workflow in source.workflows {
            state.index(workflow);
        }
        state.version += 1;
    }

    /// A definition saved (created, replaced, patched, duplicated).
    pub fn set(&self, workflow: &Workflow) {
        let state = &mut *self.0.borrow_mut();
        state.unindex(&workflow.id);
        state.index(workflow);
        state.version += 1;
    }

    /// A definition deleted.
    pub fn delete(&self, id: &str) {
        let state = &mut *self.0.borrow_mut();
        state.unindex(id);
        state.entries.shift_remove(id);
        state.version += 1;
    }

    /// The sub-workflow ids `id`'s blocks run (none when it is not stored).
    pub fn calls(&self, id: &str) -> Vec<String> {
        self.0.borrow().entries.get(id).map(|entry| entry.calls.clone()).unwrap_or_default()
    }

    /// Every workflow that runs `id` as a sub-workflow, directly or through others.
    pub fn callers(&self, id: &str) -> CallersAnswer {
        self.0.borrow().callers(id)
    }

    /// The callers' ids, sorted and joined by "," ("" for none); `None` when unknown. What a precondition compares.
    pub fn callers_key(&self, id: &str) -> Option<String> {
        let callers = self.callers(id).callers?;
        Some(callers_key(&callers.iter().map(|caller| caller.workflow_id.as_str()).collect::<Vec<_>>()))
    }

    /// Every stored workflow whose agent blocks use `prompt_id`, with those blocks; `unknown_reason` when it may be more.
    pub fn prompt_uses(&self, prompt_id: &str) -> PromptUsesAnswer {
        let state = self.0.borrow();
        state.uses(prompt_id, &state.prompt_users, |entry| &entry.prompts)
    }

    /// Every stored workflow whose agent blocks launch with Agent Profile `profile_id`, with those blocks; `unknown_reason` when it
    /// may be more.
    pub fn profile_uses(&self, profile_id: &str) -> ProfileUsesAnswer {
        let state = self.0.borrow();
        state.uses(profile_id, &state.profile_users, |entry| &entry.profiles)
    }
}

/// A caller set as one comparable string: the ids, each once, sorted (UTF-16), joined by ",".
pub fn callers_key<S: AsRef<str>>(ids: &[S]) -> String {
    let mut ids: Vec<&str> = ids.iter().map(S::as_ref).collect::<IndexSet<_>>().into_iter().collect();
    ids.sort_by(|a, b| str16::compare(a, b));
    ids.join(",")
}

#[cfg(test)]
#[path = "reference_index_test.rs"]
mod reference_index_test;
