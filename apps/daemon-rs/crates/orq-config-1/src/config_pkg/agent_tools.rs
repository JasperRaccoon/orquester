//! Port of packages/config/src/agent-tools.ts
//!
//! `<appdir>/daemon/agent-tools.json`: the in-chat Orquester tools' approval grants.
//!
//! This build reads only `grants`. Older builds also kept toolset switches here (`revision`, `enabled`, `toolsets`,
//! `toolsetDeclines`): they are kept VERBATIM with every other unknown key (`extra`); a deleted chat's rows of them still
//! go with it (`remove_thread_from_agent_tools`). Grants of unknown families or scopes are kept; an entry that does not
//! read is kept (`unreadable_grants`) and never honoured. Anything that is not a version-1 file is an error, so the daemon
//! moves it aside and starts with no grants (fail closed). Any change to an existing field's TYPE or MEANING must bump the
//! file `version`.
use rt::json::{Map as JsonMap, Value};
use serde::{Deserialize, Serialize};
use std::rc::Rc;
use zod::z;

type Map = JsonMap<String, Value>;

crate::string_enum! {
    /// Where a grant applies: this chat only, or every chat of the caller's project.
    pub enum AgentToolGrantScope {
        Chat = "chat",
        Project = "project",
    }
}

/// Per approval family, the grant scopes a `full-access` caller may be offered. A family absent here, or mapped to `[]`,
/// is never grantable. Look one up with `grant_scopes_of`.
pub static AGENT_TOOL_GRANT_SCOPES: &[(&str, &[AgentToolGrantScope])] = &[
    ("workflows", &[AgentToolGrantScope::Chat]),
    ("desktops", &[AgentToolGrantScope::Chat, AgentToolGrantScope::Project]),
    ("saved-prompts", &[AgentToolGrantScope::Chat]),
    ("cross-project", &[AgentToolGrantScope::Chat]),
    ("agent-profile", &[]),
    ("workflow-secrets", &[]),
    ("secret-files", &[]),
    // A command receiving a secret is approved per call; "Always allow" is the secret's own allowed-commands list.
    ("secrets", &[]),
    ("cross-project-read", &[]),
    ("cross-workspace-read", &[]),
    ("toolset", &[]),
    // Renting a temporary box spends money: the owner approves every one.
    ("boxes", &[]),
    // Renting a device host spends money: a card per rental the owner did not pre-approve.
    ("devices", &[]),
    // Lending logins to a box uses subscription quota and exposes tokens: the owner approves every one.
    ("accounts", &[]),
];

/// The grant scopes `family` allows at all (before the per-call rules of `find_grant`).
pub fn grant_scopes_of(family: &str) -> &'static [AgentToolGrantScope] {
    AGENT_TOOL_GRANT_SCOPES.iter().find(|(name, _)| *name == family).map_or(&[], |(_, scopes)| scopes)
}

zod::schema! {
    /// One grant. `family` and `scope` are plain strings on read so a newer build's grant survives an older build's
    /// rewrite; `find_grant` honours only the families and scopes this build knows.
    pub static AGENT_TOOL_GRANT_RECORD_SCHEMA = z::object([
        ("id", z::string().min(1).max(200)),
        ("family", z::string().min(1).max(64)),
        ("scope", z::string().min(1).max(32)),
        ("projectPath", z::string()),
        ("threadId", z::string().min(1).max(200).optional()),
        ("targetProjectPath", z::string().min(1).optional()),
        ("workflowIds", z::array(z::string().min(1).max(200)).optional()),
        ("createdAt", z::string()),
        ("lastUsedAt", z::string().optional()),
    ])
    .passthrough();
}

/// A grant as stored (`AGENT_TOOL_GRANT_RECORD_SCHEMA`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolGrantRecord {
    pub id: String,
    pub family: String,
    pub scope: String,
    /// The caller's project (canonical path) when the grant was made.
    pub project_path: String,
    /// Chat grants: the chat (= session/thread id). Deleted with that thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// `cross-project` grants: the one other-workspace project they cover.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_project_path: Option<String>,
    /// `workflows` chat grants: the workflows created or approved in that chat.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow_ids: Option<Vec<String>>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `agent-tools.json`. Not serialised as is: `serialize_agent_tools_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentToolsFile {
    /// Always 1.
    pub version: i64,
    pub grants: Vec<AgentToolGrantRecord>,
    /// Grant entries this build cannot read, kept verbatim and never honoured.
    pub unreadable_grants: Vec<Value>,
    /// Every top-level key this build does not know, exactly as found; `None` when there is none.
    pub extra: Option<Map>,
}

/// An empty version-1 file.
pub fn create_default_agent_tools_file() -> AgentToolsFile {
    AgentToolsFile { version: 1, grants: vec![], unreadable_grants: vec![], extra: None }
}

/// Reads `agent-tools.json`: tolerant of another build of the same version; an error on anything that is not a version-1
/// file, so the caller moves it aside.
pub fn parse_agent_tools_file(raw: &Value) -> rt::Result<AgentToolsFile> {
    todo!()
}

/// The file as written: unknown keys first, then the known ones; unreadable grants after the readable ones.
pub fn serialize_agent_tools_file(file: &AgentToolsFile) -> String {
    todo!()
}

/// One gated call, as the gate asks whether a grant already covers it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentToolGrantQuery {
    /// The card's family (`AdminFamily` or a boundary family).
    pub family: String,
    /// The caller's permission mode NOW: only `full-access` is ever honoured a grant.
    pub caller_runtime_mode: String,
    /// A workflow-owned caller never uses a grant.
    pub workflow_owned: bool,
    /// The calling chat.
    pub thread_id: String,
    /// The caller's own project (canonical); "" when the chat has none.
    pub project_path: String,
    /// Admin: every project the call reads or changes; any other than `project_path` makes it never granted.
    pub projects: Vec<String>,
    /// Workflow temp projects not created yet: never granted.
    pub pending_projects: Option<i64>,
    /// Workspace-level targets the call reaches: outside the caller's project, never granted.
    pub workspace_targets: Option<i64>,
    /// `cross-project`: the other-workspace project the Act targets.
    pub target_project_path: Option<String>,
    /// `workflows`: the workflow acted on; absent for a create, which a grant never covers.
    pub workflow_id: Option<String>,
    /// `workflows` family raised by a saved-prompt edit a workflow references: never granted.
    pub workflow_referenced_prompt: Option<bool>,
}

/// The grant that covers `query`: only a `full-access`, non workflow-owned caller; only families and scopes the table
/// allows; Admin only inside the caller's own project; `workflows` only for a workflow recorded in that chat;
/// `cross-project` only for its one target project.
pub fn find_grant<'a>(file: &'a AgentToolsFile, query: &AgentToolGrantQuery) -> Option<&'a AgentToolGrantRecord> {
    todo!()
}

/// `file` without anything of `thread_id`: its chat grants, and its rows of older builds' `toolsets.threads` and
/// `toolsetDeclines`. The same `Rc` (`Rc::ptr_eq`) when nothing of the thread is in it.
pub fn remove_thread_from_agent_tools(file: &Rc<AgentToolsFile>, thread_id: &str) -> Rc<AgentToolsFile> {
    todo!()
}
