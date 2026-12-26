//! Port of apps/daemon/src/agent-tools/service.ts
//!
//! Agent tools: the daemon's `agent-tools.json` (unified MCP design 2026-10-15 §9.6, §7.6): the approval grants. Every chat tool is on in every
//! chat; there are no toolset switches to store (an older build's are kept in the file verbatim and never read).
//!
//! The durability model of `saved_prompts.rs`:
//! - in-memory state mirrored to the file with an atomic tmp+rename write (0600); writes are SERIALIZED and each one serializes the state when it
//!   runs, so the last write carries the last state;
//! - a file this build cannot parse is MOVED ASIDE (`agent-tools.json.corrupt-<stamp>`) and the defaults apply, with NO grants (fail closed); a
//!   file that cannot be read, or a corrupt one that cannot be moved, makes the store read-only for this run (defaults, no grants, every mutation
//!   refused 503) so nothing is written over it;
//! - whatever the file holds that this build does not know is written back verbatim.
//!
//! Grants (§7.6, MUST 8): honoured only for `full-access`, non workflow-owned callers (`find_grant`), stamped `last_used_at` on use; a chat's
//! grants are deleted with its thread; a project grant whose project is missing is dropped only after REPEATED misses over time
//! ([`PROJECT_GRANT_PRUNE_MISSES`] checks spanning [`PROJECT_GRANT_PRUNE_AFTER_MS`], counted by `find_grant`), never on one transient miss, never
//! from a read route.
//!
//! Changes are announced on the bus (`agent-tools` / `agentTools.changed`).
use indexmap::IndexMap;
use orq_api_5::api_pkg::{AgentAdapterId, AgentToolGrant, AgentToolsChangedPayload, AgentToolsErrorCode, AgentToolsResponse, GrantScope, ThreadAgentToolsResponse};
use orq_config_3::config_pkg::agent_tools::{AgentToolGrantQuery, AgentToolGrantRecord, AgentToolsFile, create_default_agent_tools_file, find_grant as find_grant_in, parse_agent_tools_file, remove_thread_from_agent_tools, serialize_agent_tools_file};
use orq_mcp_catalog_1::mcp::catalog::contract::WorkflowInGrant;
use orq_root_1::agent_hooks::{WriteFileAtomicOptions, write_file_atomic};
use rt::console::Logger;
use rt::intl::locale_compare;
use rt::{ErrorClass, Promise, Result, crypto, date, fs, json};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::{Rc, Weak};

rt::string_enum! {
    /// The store's refusals: the wire's [`AgentToolsErrorCode`]s (a person-only write is the routes' own).
    pub enum AgentToolsServiceErrorCode {
        GrantNotFound = "GRANT_NOT_FOUND",
        AgentToolsUnavailable = "AGENT_TOOLS_UNAVAILABLE",
    }
}
impl From<AgentToolsServiceErrorCode> for AgentToolsErrorCode {
    fn from(code: AgentToolsServiceErrorCode) -> Self {
        match code {
            AgentToolsServiceErrorCode::GrantNotFound => Self::GrantNotFound,
            AgentToolsServiceErrorCode::AgentToolsUnavailable => Self::AgentToolsUnavailable,
        }
    }
}

/// A refusal the routes answer verbatim: `status` with `{error: {code, message}}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolsError {
    /// 404 or 503.
    pub status: i64,
    pub code: AgentToolsServiceErrorCode,
    pub message: String,
}
impl AgentToolsError {
    pub fn new(status: i64, code: AgentToolsServiceErrorCode, message: impl Into<String>) -> Self {
        Self { status, code, message: message.into() }
    }
}
impl ErrorClass for AgentToolsError {
    fn name(&self) -> Cow<'static, str> {
        "AgentToolsError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn code(&self) -> Option<String> {
        Some(self.code.as_str().into())
    }
    fn props(&self) -> Map<String, Value> {
        Map::from_iter([("status".to_owned(), self.status.into())])
    }
    fn own_keys(&self) -> &'static [&'static str] {
        &["status", "code", "name"]
    }
}

/// What the thread routes know of a chat (its agent and trait), resolved by the daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentToolsThreadInfo {
    pub agent: AgentAdapterId,
    pub project_path: String,
    pub workflow_owned: bool,
}

/// A grant to record when a card is approved with a grant choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewAgentToolGrant {
    pub family: String,
    pub scope: GrantScope,
    /// The caller's project (canonical); "" with none.
    pub project_path: String,
    pub thread_id: String,
    pub target_project_path: Option<String>,
    pub workflow_id: Option<String>,
}

/// What [`AgentToolsService::new`] takes.
#[derive(Clone, Default)]
pub struct AgentToolsServiceOptions {
    /// `agent_tools_file(base_dir)`.
    pub file: String,
    /// Publish `agentTools.changed` on the `agent-tools` channel.
    pub publish: Option<Rc<dyn Fn(AgentToolsChangedPayload)>>,
    /// Whether a project still exists (project grants of a long-missing project are pruned). Default: yes.
    pub project_exists: Option<Rc<dyn Fn(&str) -> bool>>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Default: `g_<uuid>`.
    pub new_id: Option<Rc<dyn Fn() -> String>>,
    /// Only `warn` and `error` are used; `None`: nothing is logged.
    pub logger: Option<Rc<dyn Logger>>,
}

/// A project grant whose project is missing is pruned after this many `find_grant` misses…
pub const PROJECT_GRANT_PRUNE_MISSES: i64 = 3;
/// …spanning at least this long (a transient miss, such as an unmounted disk or a rename in flight, never prunes).
pub const PROJECT_GRANT_PRUNE_AFTER_MS: i64 = 60 * 60 * 1000;

/// A project grant seen with its project missing.
struct ProjectMiss {
    first_at: i64,
    count: i64,
}

/// The grants of `agent-tools.json`.
pub struct AgentToolsService {
    me: Weak<Self>,
    opts: AgentToolsServiceOptions,
    /// Replaced whole by each change, never mutated in place.
    state: RefCell<Rc<AgentToolsFile>>,
    /// Why the store is read-only this run, or `None`.
    blocked_reason: RefCell<Option<String>>,
    writes: RefCell<Promise<()>>,
    /// By grant id (memory only).
    project_misses: RefCell<IndexMap<String, ProjectMiss>>,
}

impl AgentToolsService {
    pub fn new(opts: AgentToolsServiceOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            me: me.clone(),
            opts,
            state: RefCell::new(Rc::new(create_default_agent_tools_file())),
            blocked_reason: RefCell::default(),
            writes: RefCell::new(Promise::resolved(())),
            project_misses: RefCell::default(),
        })
    }

    // --- Load / persist ---

    /// Read the file. Missing: defaults (nothing written until the first change). Never fails.
    pub async fn load(&self) {
        self.set_state(create_default_agent_tools_file());
        self.blocked_reason.replace(None);
        let text = match fs::read_file_to_string(&self.opts.file).await {
            Ok(text) => text,
            Err(error) if error.code() == Some("ENOENT") => return,
            Err(error) => return self.block(format!("agent-tools.json could not be read ({})", error.code().unwrap_or("unknown error"))),
        };
        match json::parse(&text).and_then(|value| parse_agent_tools_file(&value)) {
            Ok(state) => self.set_state(state),
            Err(error) => return self.quarantine(error.message()).await,
        }
        let unreadable = self.snapshot().unreadable_grants.len();
        if unreadable > 0 {
            self.log_warn(&format!("agent-tools.json: {unreadable} grant(s) this build cannot read are never honoured; they stay in the file."));
        }
    }

    /// Wait for every queued write.
    pub fn flush(&self) -> Promise<()> {
        self.writes.borrow().clone()
    }

    /// The current state: a later change replaces it and leaves this one as it was.
    pub fn snapshot(&self) -> Rc<AgentToolsFile> {
        self.state.borrow().clone()
    }

    /// Whether mutations are refused this run.
    pub fn is_read_only(&self) -> bool {
        self.blocked_reason.borrow().is_some()
    }

    fn set_state(&self, state: AgentToolsFile) {
        self.state.replace(Rc::new(state));
    }

    fn log_warn(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.warn(line);
        }
    }

    fn log_error(&self, line: &str) {
        if let Some(logger) = &self.opts.logger {
            logger.error(line);
        }
    }

    fn block(&self, reason: String) {
        let line = format!("{reason}. Agent tool settings are read-only and no grant is honoured until it is fixed and the daemon restarts.");
        self.blocked_reason.replace(Some(reason));
        self.set_state(create_default_agent_tools_file());
        self.log_error(&line);
    }

    async fn quarantine(&self, detail: &str) {
        let aside = format!("{}.corrupt-{}", self.opts.file, date::iso(self.now()).replace([':', '.'], "-"));
        if let Err(error) = fs::rename(&self.opts.file, &aside).await {
            let code = error.code().unwrap_or("unknown error");
            return self.block(format!("agent-tools.json is corrupt ({detail}) and could not be moved aside ({code})"));
        }
        self.set_state(create_default_agent_tools_file());
        self.log_warn(&format!("agent-tools.json is corrupt ({detail}); moved it to {aside}. Defaults apply and no grant is honoured."));
    }

    /// Apply `change` to a copy of the state, swap it in, and queue the write. Refused while read-only.
    fn mutate(&self, change: impl FnOnce(&Rc<AgentToolsFile>) -> Rc<AgentToolsFile>) -> Result<()> {
        if self.is_read_only() {
            return Err(AgentToolsError::new(
                503,
                AgentToolsServiceErrorCode::AgentToolsUnavailable,
                "Agent tool settings are read-only until agent-tools.json is fixed and Orquester restarts.",
            )
            .into());
        }
        let next = change(&self.snapshot());
        self.state.replace(next);
        self.persist();
        Ok(())
    }

    /// [`Self::mutate`] of the grants alone.
    fn mutate_grants(&self, change: impl FnOnce(&mut Vec<AgentToolGrantRecord>)) -> Result<()> {
        self.mutate(|file| {
            let mut next = AgentToolsFile::clone(file);
            change(&mut next.grants);
            Rc::new(next)
        })
    }

    fn persist(&self) {
        let Some(this) = self.me.upgrade() else { return };
        let before = self.flush();
        let write = rt::spawn(async move {
            before.await;
            if this.is_read_only() {
                return;
            }
            let text = format!("{}\n", serialize_agent_tools_file(&this.snapshot()));
            if let Err(error) = write_file_atomic(&this.opts.file, &text, 0o600, true, WriteFileAtomicOptions::default()).await {
                this.log_error(&format!("Failed to persist agent-tools.json {}", error.name()));
            }
        });
        self.writes.replace(write);
    }

    fn now(&self) -> i64 {
        self.opts.now.as_ref().map_or_else(rt::time::now_ms, |now| now())
    }

    fn publish(&self, thread_id: Option<&str>) {
        if let Some(publish) = &self.opts.publish {
            publish(AgentToolsChangedPayload { thread_id: thread_id.map(str::to_owned) });
        }
    }

    // --- Reads (Settings › Agent tools, the chat's Tools chip) ---

    /// `GET /api/agent-tools`: every grant, newest first. A read: never writes.
    pub fn settings_view(&self) -> AgentToolsResponse {
        let mut grants = self.snapshot().grants.clone();
        newest_first(&mut grants);
        AgentToolsResponse { grants: grants.into_iter().map(wire_grant).collect() }
    }

    /// `GET agent_chat_routes::agent_tools(id)`.
    pub fn thread_view(&self, thread_id: &str, info: &AgentToolsThreadInfo) -> ThreadAgentToolsResponse {
        ThreadAgentToolsResponse {
            thread_id: thread_id.to_owned(),
            agent: info.agent,
            workflow_owned: info.workflow_owned,
            grants: self.grants_for(thread_id, &info.project_path).into_iter().map(wire_grant).collect(),
        }
    }

    // --- Grants (§7.6) ---

    /// The grant covering a gated call, or `None` (config `find_grant`); a hit is stamped `last_used_at`.
    pub fn find_grant(&self, query: &AgentToolGrantQuery) -> Option<AgentToolGrantRecord> {
        self.prune_grants_of_removed_projects();
        let mut grant = find_grant_in(&self.snapshot(), query)?.clone();
        grant.last_used_at = Some(date::iso(self.now()));
        if !self.is_read_only() {
            // Not read-only: never refused.
            let _ = self.mutate_grants(|grants| {
                for stored in grants.iter_mut().filter(|stored| stored.id == grant.id) {
                    stored.last_used_at.clone_from(&grant.last_used_at);
                }
            });
        }
        Some(grant)
    }

    /// Record a grant an approved card chose. A matching grant of the same chat (or project) is reused (a `workflows` chat grant gains the
    /// workflow id) rather than duplicated. Returns its id; a new grant takes `id` when given (from [`Self::planned_grant_id`]). Fails with an
    /// [`AgentToolsError`] 503 while the store is read-only.
    pub fn add_grant(&self, input: &NewAgentToolGrant, id: Option<&str>) -> Result<String> {
        let created_at = date::iso(self.now());
        let chat = input.scope == GrantScope::Chat;
        let announced = chat.then_some(input.thread_id.as_str());
        if let Some(existing) = self.same_grant(input) {
            if let Some(workflow_id) = &input.workflow_id {
                self.append_workflow(&existing.id, workflow_id)?;
            }
            self.publish(announced);
            return Ok(existing.id);
        }
        let grant = AgentToolGrantRecord {
            id: id.map_or_else(|| self.new_grant_id(), str::to_owned),
            family: input.family.clone(),
            scope: input.scope.as_str().to_owned(),
            project_path: input.project_path.clone(),
            thread_id: chat.then(|| input.thread_id.clone()),
            target_project_path: input.target_project_path.clone(),
            workflow_ids: (input.family == "workflows").then(|| input.workflow_id.iter().cloned().collect()),
            created_at,
            ..AgentToolGrantRecord::default()
        };
        let id = grant.id.clone();
        self.mutate_grants(|grants| grants.push(grant))?;
        self.publish(announced);
        Ok(id)
    }

    /// The id [`Self::add_grant`] would answer for `input` now (the equal grant's, or a fresh one to pass back to it) without recording anything:
    /// a card's grant is recorded only once its call passed the post-card gate re-run; the answer names it before that.
    pub fn planned_grant_id(&self, input: &NewAgentToolGrant) -> String {
        self.same_grant(input).map_or_else(|| self.new_grant_id(), |grant| grant.id)
    }

    fn new_grant_id(&self) -> String {
        self.opts.new_id.as_ref().map_or_else(|| format!("g_{}", crypto::random_uuid()), |new_id| new_id())
    }

    /// The first grant `wanted` accepts.
    fn grant_where(&self, wanted: impl Fn(&AgentToolGrantRecord) -> bool) -> Option<AgentToolGrantRecord> {
        self.state.borrow().grants.iter().find(|grant| wanted(grant)).cloned()
    }

    /// The grant of the same chat (or project) `input` would reuse rather than duplicate.
    fn same_grant(&self, input: &NewAgentToolGrant) -> Option<AgentToolGrantRecord> {
        self.grant_where(|grant| {
            grant.family == input.family
                && grant.scope == input.scope.as_str()
                && grant.project_path == input.project_path
                && (input.scope == GrantScope::Project || grant.thread_id.as_ref() == Some(&input.thread_id))
                && grant.target_project_path == input.target_project_path
        })
    }

    /// Add `workflow_id` to the chat's `workflows` grant `grant_id` (§7.6), only when `grant_id` IS that chat's `workflows` chat grant in that
    /// project. Returns the grant id, or `None` (a no-op): there is no fallback to "the chat's grant" (ruling: approving once never widens a
    /// standing grant). Fails with an [`AgentToolsError`] 503 while the store is read-only.
    pub fn record_workflow_in_grant(&self, input: &WorkflowInGrant) -> Result<Option<String>> {
        let Some(grant) = self.grant_where(|grant| {
            grant.id == input.grant_id
                && grant.family == "workflows"
                && grant.scope == "chat"
                && grant.thread_id.as_ref() == Some(&input.thread_id)
                && grant.project_path == input.caller_project_path
        }) else {
            return Ok(None);
        };
        if !covers_workflow(&grant, &input.workflow_id) {
            self.append_workflow(&grant.id, &input.workflow_id)?;
            self.publish(Some(&input.thread_id));
        }
        Ok(Some(grant.id))
    }

    /// The chat's `workflows` chat grant in that project, or `None`.
    pub fn chat_workflow_grant(&self, thread_id: &str, project_path: &str) -> Option<AgentToolGrantRecord> {
        self.grant_where(|grant| {
            grant.family == "workflows" && grant.scope == "chat" && grant.thread_id.as_deref() == Some(thread_id) && grant.project_path == project_path
        })
    }

    fn append_workflow(&self, grant_id: &str, workflow_id: &str) -> Result<()> {
        self.mutate_grants(|grants| {
            for grant in grants.iter_mut().filter(|grant| grant.id == grant_id && !covers_workflow(grant, workflow_id)) {
                grant.workflow_ids.get_or_insert_default().push(workflow_id.to_owned());
            }
        })
    }

    /// `DELETE /api/agent-tools/grants/:id`: effective for the next call. Fails with an [`AgentToolsError`]: 404 for no such grant, 503 read-only.
    pub fn revoke_grant(&self, grant_id: &str) -> Result<()> {
        let Some(grant) = self.grant_where(|grant| grant.id == grant_id) else {
            let message = "No such grant (it may have been revoked already).";
            return Err(AgentToolsError::new(404, AgentToolsServiceErrorCode::GrantNotFound, message).into());
        };
        self.mutate_grants(|grants| grants.retain(|grant| grant.id != grant_id))?;
        self.publish(grant.thread_id.as_deref().filter(|_| grant.scope == "chat"));
        Ok(())
    }

    /// `DELETE /api/agent-tools/grants[?threadId=]`: every grant, or one chat's. Returns how many. Fails with an [`AgentToolsError`] 503 while the
    /// store is read-only.
    pub fn revoke_grants(&self, thread_id: Option<&str>) -> Result<i64> {
        let doomed = |grant: &AgentToolGrantRecord| thread_id.is_none_or(|id| grant.scope == "chat" && grant.thread_id.as_deref() == Some(id));
        let count = self.state.borrow().grants.iter().filter(|grant| doomed(grant)).count();
        if count == 0 {
            return Ok(0);
        }
        self.mutate_grants(|grants| grants.retain(|grant| !doomed(grant)))?;
        self.publish(thread_id);
        Ok(count as i64)
    }

    /// A chat's grants and its project's project grants, newest first.
    pub fn grants_for(&self, thread_id: &str, project_path: &str) -> Vec<AgentToolGrantRecord> {
        let mut grants: Vec<_> = self
            .state
            .borrow()
            .grants
            .iter()
            .filter(|grant| {
                (grant.scope == "chat" && grant.thread_id.as_deref() == Some(thread_id))
                    || (grant.scope == "project" && !project_path.is_empty() && grant.project_path == project_path)
            })
            .cloned()
            .collect();
        newest_first(&mut grants);
        grants
    }

    /// The chat is gone (its tab closed): its chat grants (and its rows of an older build's legacy keys) go with it. A no-op while read-only.
    pub fn remove_thread(&self, thread_id: &str) {
        let state = self.snapshot();
        if self.is_read_only() || Rc::ptr_eq(&remove_thread_from_agent_tools(&state, thread_id), &state) {
            return;
        }
        // Not read-only: never refused.
        let _ = self.mutate(|current| remove_thread_from_agent_tools(current, thread_id));
        self.publish(None);
    }

    /// Count misses of project grants whose project is gone; drop one only once it has missed [`PROJECT_GRANT_PRUNE_MISSES`] times over at least
    /// [`PROJECT_GRANT_PRUNE_AFTER_MS`]. A project seen again resets its count.
    fn prune_grants_of_removed_projects(&self) {
        let Some(exists) = self.opts.project_exists.as_ref().filter(|_| !self.is_read_only()) else { return };
        let now = self.now();
        let mut gone = HashSet::new();
        for grant in &self.snapshot().grants {
            if grant.scope != "project" || grant.project_path.is_empty() {
                continue;
            }
            let found = exists(&grant.project_path);
            let mut misses = self.project_misses.borrow_mut();
            if found {
                misses.shift_remove(&grant.id);
                continue;
            }
            let miss = misses.entry(grant.id.clone()).or_insert(ProjectMiss { first_at: now, count: 0 });
            miss.count += 1;
            if miss.count >= PROJECT_GRANT_PRUNE_MISSES && now - miss.first_at >= PROJECT_GRANT_PRUNE_AFTER_MS {
                gone.insert(grant.id.clone());
            }
        }
        if gone.is_empty() {
            return;
        }
        self.project_misses.borrow_mut().retain(|id, _| !gone.contains(id));
        // Not read-only: never refused.
        let _ = self.mutate_grants(|grants| grants.retain(|grant| !gone.contains(&grant.id)));
        self.publish(None);
    }
}

fn covers_workflow(grant: &AgentToolGrantRecord, workflow_id: &str) -> bool {
    grant.workflow_ids.iter().flatten().any(|id| id == workflow_id)
}

fn newest_first(grants: &mut Vec<AgentToolGrantRecord>) {
    rt::sort::sort_by(grants, |a, b| locale_compare(&b.created_at, &a.created_at));
}

/// A grant as the wire shows it: the known fields only (a newer build's extra keys stay on disk).
fn wire_grant(grant: AgentToolGrantRecord) -> AgentToolGrant {
    let AgentToolGrantRecord { id, family, scope, project_path, thread_id, target_project_path, workflow_ids, created_at, last_used_at, extra: _ } =
        grant;
    AgentToolGrant { id, family, scope, project_path, thread_id, target_project_path, workflow_ids, created_at, last_used_at }
}

#[cfg(test)]
#[path = "service_test.rs"]
mod service_test;
