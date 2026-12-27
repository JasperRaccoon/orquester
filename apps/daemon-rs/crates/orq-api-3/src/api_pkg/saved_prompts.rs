//! Port of packages/api/src/saved-prompts.ts
//!
//! Saved prompts: the right rail's prompt library, global and per project.
//!
//! Owned by the daemon so every client shares one list: persisted at `<appdir>/daemon/saved-prompts.json`, served by
//! `/api/saved-prompts`, and every change is broadcast on the `/events` channel [`SAVED_PROMPTS_CHANNEL`].
//!
//! Also the `{variable}` template rules: which names exist, which context a body pulls in, and how a body renders. Pure: the
//! caller gathers the values (the project, git, the clock, the target chat) and renders here.
//!
//! Routes without a type of their own: `DELETE /api/saved-prompts/:id` → 204 (`?expectWorkflowUses=`: see
//! [`UpdateSavedPromptRequest`]); `POST /api/saved-prompts/:id/used` → the updated [`SavedPrompt`] (`lastUsedAt` now,
//! `useCount` + 1): an Insert or a Send happened.
use indexmap::IndexMap;
use orq_config_3::config_pkg::{SavedPromptCreatedByRecord, SavedPromptRecord};
use rt::{Regex, string_enum};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

// Limits (enforced by the daemon; the editor mirrors them)

pub const SAVED_PROMPT_TITLE_MAX: usize = 120;

pub const SAVED_PROMPT_DESCRIPTION_MAX: usize = 300;

/// UTF-16 units. A prompt is a template, not a document.
pub const SAVED_PROMPT_BODY_MAX: usize = 32_000;

pub const SAVED_PROMPT_TAG_MAX: usize = 24;

pub const SAVED_PROMPT_TAGS_MAX: usize = 6;

/// Every scope together. A create past it is a 409 `SAVED_PROMPTS_FULL`.
pub const SAVED_PROMPTS_MAX: usize = 1_000;

// The record and the routes

/// `null` stays `null`; a value of another kind reads as absent.
fn repo_key_if_readable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Null => Some(None),
        Value::String(key) => Some(Some(key)),
        _ => None,
    })
}

/// One prompt. The agent tools only cast the daemon's answers, so a missing or odd field reads as its default instead of refusing
/// the prompt, except where a default would open a gate: a `projectPath` of another kind is no global prompt, and unreadable
/// `usedByWorkflows` / `usesUnknown` are not "no workflow uses it".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct SavedPrompt {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub id: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub title: String,
    /// One line under the title; `""` when none.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub description: String,
    /// The template text; its `{variable}`s render at use time.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub body: String,
    /// Free-form labels ("Review"), trimmed and unique, in the user's order.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub tags: Vec<String>,
    /// `null` = global; else the original project directory.
    pub project_path: Option<String>,
    /// Canonical Git origin identity; shared across checkouts. Absent/null for a folder-only scope.
    #[serde(default, deserialize_with = "repo_key_if_readable", skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<Option<String>>,
    /// A favourite: listed in the Pinned section, first.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub pinned: bool,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub created_at: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub updated_at: String,
    /// The last Insert or Send; `null` when never used.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub last_used_at: Option<String>,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub use_count: i64,
    /// Who created it, derived by the daemon from the creating request's principal, never from a body. Absent: the user (every
    /// prompt written before the field, every one the UI or an external client creates, and a stored `null`). An agent-created
    /// prompt cannot be pinned: `PUT` with `pinned` from any principal but `user` is 403 [`AGENT_PROMPT_PIN_REFUSED`].
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub created_by: Option<SavedPromptCreatedBy>,
    /// Keys of the stored record this build does not know (it answers and rewrites them as found).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
    /// List rows only (`GET /api/saved-prompts`): the workflows whose agent blocks reference this prompt (`prompt.kind: "saved"`).
    /// A referenced prompt is live workflow code: an agent's edit of it needs a `workflows` approval card naming them. Absent when
    /// none does.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_by_workflows: Option<Vec<SavedPromptWorkflowUse>>,
    /// List rows only: `true` when the workflow reference index cannot tell which workflows use this prompt (a definition this
    /// build cannot read may) — `usedByWorkflows` is then incomplete, and an agent's edit is treated as one of a
    /// workflow-referenced prompt. Absent when the uses are known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uses_unknown: Option<bool>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(SavedPrompt: [
    "id", "title", "description", "body", "tags", "projectPath", "repoKey", "pinned", "createdAt", "updatedAt", "lastUsedAt", "useCount",
    "createdBy", "usedByWorkflows", "usesUnknown",
]);
impl From<SavedPromptRecord> for SavedPrompt {
    /// The stored record as TS casts it. Unknown keys (a stored `usedByWorkflows` included) stay in `extra`.
    fn from(record: SavedPromptRecord) -> Self {
        let SavedPromptRecord {
            id, title, description, body, tags, project_path, repo_key, pinned, created_at, updated_at, last_used_at, use_count, created_by, extra, key_order,
        } = record;
        Self {
            id,
            title,
            description,
            body,
            tags,
            project_path,
            repo_key,
            pinned,
            created_at,
            updated_at,
            last_used_at,
            use_count,
            created_by: created_by.map(Into::into),
            extra,
            used_by_workflows: None,
            uses_unknown: None,
            key_order,
        }
    }
}
impl From<SavedPrompt> for SavedPromptRecord {
    /// The record to store: without the list-row fields.
    fn from(prompt: SavedPrompt) -> Self {
        let SavedPrompt {
            id, title, description, body, tags, project_path, repo_key, pinned, created_at, updated_at, last_used_at, use_count, created_by, extra, key_order, ..
        } = prompt;
        Self {
            id,
            title,
            description,
            body,
            tags,
            project_path,
            repo_key,
            pinned,
            created_at,
            updated_at,
            last_used_at,
            use_count,
            created_by: created_by.map(Into::into),
            extra,
            key_order,
        }
    }
}

string_enum! {
    /// [`SavedPromptCreatedBy::kind`]. `Agent`: an agent tool created it. Any other value (a newer build's kind) reads as the
    /// user's.
    pub enum SavedPromptCreatorKind { Agent = "agent", User = "user", ..Other }
}

/// [`SavedPrompt::created_by`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptCreatedBy {
    pub kind: SavedPromptCreatorKind,
    /// The chat whose agent created it.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// That chat's agent (`AgentAdapterId`).
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// That chat's title when it created the prompt.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Keys of the stored record this build does not know.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}
impl From<SavedPromptCreatedByRecord> for SavedPromptCreatedBy {
    fn from(record: SavedPromptCreatedByRecord) -> Self {
        let SavedPromptCreatedByRecord { kind, thread_id, agent, title, extra } = record;
        Self { kind: SavedPromptCreatorKind::from_name(&kind), thread_id, agent, title, extra }
    }
}
impl From<SavedPromptCreatedBy> for SavedPromptCreatedByRecord {
    fn from(by: SavedPromptCreatedBy) -> Self {
        let SavedPromptCreatedBy { kind, thread_id, agent, title, extra } = by;
        Self { kind: kind.as_str().to_owned(), thread_id, agent, title, extra }
    }
}

/// 403 code: pinning an agent-created prompt from anything but the user's own UI.
pub const AGENT_PROMPT_PIN_REFUSED: &str = "AGENT_PROMPT_PIN_REFUSED";

/// A workflow that references a saved prompt.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptWorkflowUse {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub workflow_id: String,
    #[serde(default, deserialize_with = "rt::serde_ext::lenient")]
    pub name: String,
    /// The workspace of the workflow's own project (an existing project's, or a temp project's), when known. Agent tools show
    /// another workspace's workflows to a chat below Full access only as a count.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
}

/// `GET /api/saved-prompts?projectPath=` — every global prompt, plus that repository's prompts when `projectPath` is given
/// (folder-only without a remote). Unordered: the client sorts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptListQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// `"1"`: look only — no stored record is upgraded with a repository key on the way (no write, no event). The daemon's agent
    /// tools read so before an approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_only: Option<String>,
    /// `"omit"`: rows without `usedByWorkflows` (a caller that reads the workflow reference index itself).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used_by_workflows: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptListResponse {
    #[serde(default, deserialize_with = "rt::serde_ext::lenient_vec")]
    pub prompts: Vec<SavedPrompt>,
    /// The queried project's canonical Git origin identity, when available.
    #[serde(default, deserialize_with = "rt::serde_ext::lenient", skip_serializing_if = "Option::is_none")]
    pub project_repo_key: Option<String>,
}

/// `GET /api/saved-prompts/:id` → that prompt as a list row (with `usedByWorkflows`), whatever its scope — also a repository prompt
/// no current checkout lists. 404 `SAVED_PROMPT_NOT_FOUND`. The lookup a workflow run renders an agent block's saved prompt with,
/// for the workflow tools' cards.
pub type GetSavedPromptResponse = SavedPrompt;

/// `POST /api/saved-prompts` → the created [`SavedPrompt`]. No `createdBy`: the daemon derives it from the request's server-stamped
/// principal; a body field naming it is ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSavedPromptRequest {
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// `null` = global; else a project directory whose Git origin determines the shared scope, when available.
    pub project_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// `PUT /api/saved-prompts/:id` → the updated [`SavedPrompt`]. Every field is optional; `projectPath` moves the prompt between
/// global and a project.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSavedPromptRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub project_path: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// A precondition, not a change: refuse with 409 [`SAVED_PROMPT_WORKFLOW_USES_CHANGED`], nothing saved, unless the workflows
    /// whose agent blocks use this prompt (the workflow reference index, read in the same step as the write) are exactly these ids,
    /// in any order — and known. The daemon's agent tools send the uses their check or approval card judged; the right rail sends
    /// none. Also `?expectWorkflowUses=<id,id…>` (empty: none) on `DELETE /api/saved-prompts/:id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expect_workflow_uses: Option<Vec<String>>,
}

/// 409 code: the workflows using a prompt are no longer the ones an `expectWorkflowUses` named.
pub const SAVED_PROMPT_WORKFLOW_USES_CHANGED: &str = "WORKFLOW_USES_CHANGED";

// Events

/// The `/events` channel every saved-prompt change is broadcast on.
pub const SAVED_PROMPTS_CHANNEL: &str = "saved-prompts";

string_enum! {
    pub enum SavedPromptEventType {
        Upserted = "savedPrompt.upserted",
        Deleted = "savedPrompt.deleted",
    }
}

/// `savedPrompt.upserted` carries the whole [`SavedPrompt`]; `savedPrompt.deleted` this.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedPromptDeletedPayload {
    pub id: String,
    pub project_path: Option<String>,
}

// Variables

string_enum! {
    pub enum PromptVariableName {
        Project = "project",
        Workspace = "workspace",
        ProjectPath = "projectPath",
        Branch = "branch",
        ChangedFiles = "changedFiles",
        Diff = "diff",
        Date = "date",
        Time = "time",
        Agent = "agent",
        Model = "model",
    }
}

string_enum! {
    /// Where a variable's value comes from: the open project, git (read at use time), the clock, or the target chat.
    pub enum PromptVariableSource { Project = "project", Git = "git", Clock = "clock", Chat = "chat" }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptVariableSpec {
    pub name: PromptVariableName,
    pub source: PromptVariableSource,
    /// What the editor's variable list says about it.
    pub description: &'static str,
}

const fn spec(name: PromptVariableName, source: PromptVariableSource, description: &'static str) -> PromptVariableSpec {
    PromptVariableSpec { name, source, description }
}

/// Every variable a saved prompt can use, in the order the editor lists them.
pub const PROMPT_VARIABLES: &[PromptVariableSpec] = &[
    spec(PromptVariableName::Project, PromptVariableSource::Project, "The project's name"),
    spec(PromptVariableName::Workspace, PromptVariableSource::Project, "The workspace's name"),
    spec(PromptVariableName::ProjectPath, PromptVariableSource::Project, "The project's absolute path"),
    spec(PromptVariableName::Branch, PromptVariableSource::Git, "The current git branch"),
    spec(
        PromptVariableName::ChangedFiles,
        PromptVariableSource::Git,
        "The repository's files with uncommitted changes, one per line (as the Git tab lists them)",
    ),
    spec(
        PromptVariableName::Diff,
        PromptVariableSource::Git,
        "The project folder's uncommitted changes as one patch (capped), plus its untracked files",
    ),
    spec(PromptVariableName::Date, PromptVariableSource::Clock, "Today's date (YYYY-MM-DD)"),
    spec(PromptVariableName::Time, PromptVariableSource::Clock, "The time now (HH:MM)"),
    spec(PromptVariableName::Agent, PromptVariableSource::Chat, "The chat's agent"),
    spec(PromptVariableName::Model, PromptVariableSource::Chat, "The chat's model"),
];

/// Whether `name` is a variable a saved prompt can use ([`PromptVariableName::from_name`] gives it).
pub fn is_prompt_variable_name(name: &str) -> bool {
    PromptVariableName::from_name(name).is_some()
}

/// `{{name}}` (an escape: the literal text `{name}`) or `{name}`. Only a KNOWN name is ever a variable, so code braces
/// (`{ a: 1 }`, `{foo}`, `${x}`) in a prompt pass through untouched.
fn token() -> &'static Regex {
    rt::re!(r"\{\{([A-Za-z][A-Za-z0-9]*)\}\}|\{([A-Za-z][A-Za-z0-9]*)\}", "g")
}

/// The known variables `body` uses, each once, in first-use order. An escaped `{{name}}` does not count.
pub fn prompt_variables_used(body: &str) -> Vec<PromptVariableName> {
    let mut used = Vec::new();
    for found in token().match_all(body) {
        if let Some(name) = found.get(2).and_then(PromptVariableName::from_name)
            && !used.contains(&name)
        {
            used.push(name);
        }
    }
    used
}

/// The inverse of rendering for text that must stay literal: every `{name}` of a KNOWN variable becomes the escape
/// `{{name}}`, so a sent prompt saved as a template renders back exactly as it was sent. Everything else is untouched; an
/// existing `{{name}}` escape is doubled once more, so it too renders back as written.
pub fn escape_prompt_variables(text: &str) -> String {
    token().replace_with(text, |found| {
        let whole = found.str(0);
        match found.get(1).or_else(|| found.get(2)) {
            Some(name) if is_prompt_variable_name(name) => format!("{{{whole}}}"),
            _ => whole.to_owned(),
        }
    })
}

/// The values a template renders with (TS `Partial<Record<PromptVariableName, string>>`).
pub type PromptVariableValues = IndexMap<PromptVariableName, String>;

/// Render a template: every `{name}` of a known variable becomes its value, `{{name}}` of a known variable becomes the
/// literal `{name}`, and everything else (unknown names, a known name with no value supplied) stays exactly as written.
pub fn render_prompt_template(body: &str, values: &PromptVariableValues) -> String {
    token().replace_with(body, |found| {
        let whole = found.str(0);
        if let Some(escaped) = found.get(1) {
            return if is_prompt_variable_name(escaped) { format!("{{{escaped}}}") } else { whole.to_owned() };
        }
        let value = found.get(2).and_then(PromptVariableName::from_name).and_then(|name| values.get(&name));
        value.cloned().unwrap_or_else(|| whole.to_owned())
    })
}

#[cfg(test)]
#[path = "saved_prompts_test.rs"]
mod saved_prompts_test;
