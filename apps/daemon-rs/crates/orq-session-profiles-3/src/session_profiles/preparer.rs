//! Port of apps/daemon/src/session-profiles/preparer.ts
//!
//! Agent Profiles, the per-agent preparer contract (spec §6, §6.5). A preparer turns one [`ResolvedAgentProfile`] into the agent-native files
//! a profile chat launches from, inside a staging directory, and answers its `agentSection` for `manifest.json` (`manifest.rs`).
//!
//! The flow (run by `lifecycle.rs`; see its header for triggers, staleness and status):
//!  1. `store.read_source(profile_id)`, then `resolve_for_agent(source, agent)`.
//!  2. An empty 0700 staging dir under `session_profile_staging_dir(appdir)`.
//!  3. `prepare(ctx)`, then `validate(ctx)`. Either failing: state `failed` with the error's message (secret values are redacted from it, but
//!     never quote one on purpose).
//!  4. `write_prepared_manifest(staging_dir, …)` LAST, then the staging dir is renamed to a NEW version dir and the key's `current.json`
//!     pointer flips to it. Older versions stay untouched until no live session uses them (leased GC).
//!  5. `sessionProfile.prepareStatus` is published; a launch's `ensure_ready` waits for a preparation in flight and fails with a failed one's
//!     reason (no fallback to Global).
//!
//! PATH CONTRACT. Files are written into `ctx.staging_dir`, but the directory is launched from `ctx.prepared_dir`, the final VERSIONED path it
//! is renamed to: anything that names the directory's own location (Codex hook trust keyed by `CODEX_HOME`, absolute paths inside configs)
//! must use `ctx.prepared_dir`, never `staging_dir`. Relative symlinks inside the dir survive the rename; absolute links must point outside it.
//! A published version is immutable: nothing (preparer or lifecycle) writes into it again; only the CLI running in it does.
//! `ctx.previous_prepared_dir` is the key's current version while `prepare` runs: a running chat may be using it, so read from it if useful
//! but never modify it. A step that only works AT the final path cannot run in `prepare`; run it in staging only when the result is
//! location-independent, else at launch. When a launch finds the dir unusable (Codex: its state DB is missing, spec §6.2),
//! `unusable_reason` says so and the lifecycle prepares a new version.
//!
//! STALENESS. A prepared dir is current while its fingerprint matches: profile revision + [`SessionProfilePreparer::version`] + the agent CLI's
//! version + the content of every file [`SessionProfilePreparer::inputs`] names (the Global runtime config it carries over, §6.0).
//!
//! `account_key`: `session_profile_account_key(account_id)` when `per_account` (Codex: one `CODEX_HOME` per account, spec §6.2), else
//! `SESSION_PROFILE_SHARED_ACCOUNT_KEY`.
//!
//! Rules for every preparer: never write into the global agent homes or an account's credential files (it may LINK to an account's login file
//! and the shared history folder, spec §2); never copy credentials; files holding MCP secrets are 0600 in 0700 dirs; never log `resolved` (it
//! carries secret values) and never put a secret in argv.
use super::manifest::PreparedSections;
use super::preparers::claude::ClaudePreparer;
use super::preparers::codex::CodexPreparer;
use super::preparers::grok::GrokPreparer;
use super::preparers::opencode::OpencodePreparer;
use async_trait::async_trait;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{AgentProfileRecord, SessionProfileAgentId};
use orq_root_3::session_profiles::resolve::ResolvedAgentProfile;
use rt::abort::AbortSignal;
use std::rc::Rc;

/// `{ info(message), warn(message) }`: the Agent config's logger, one trait for both.
pub use orq_agent_profile_infra_1::agent_profile::adapters::types::ProfileLogger as SessionProfilePrepareLogger;

/// What [`SessionProfilePreparer::prepare`] and [`validate`](SessionProfilePreparer::validate) get. TS's `<A>` is `agent`.
#[derive(Clone)]
pub struct SessionProfilePrepareContext {
    /// What this agent gets from the profile, WITH secret values (`resolve.rs`).
    pub resolved: ResolvedAgentProfile,
    pub agent: SessionProfileAgentId,
    /// The prepared dir's account key (see the module header).
    pub account_key: String,
    /// The home of the account the dir is for: a managed account's home, or the agent's system home for the System account. `None` for a
    /// preparer that is not `per_account`.
    pub account_home: Option<String>,
    /// The daemon user's own agent homes: read-only inputs (runtime settings, §6.0).
    pub system_homes: AgentHomes,
    /// An empty 0700 directory to build in; it is renamed to `prepared_dir` after validation.
    pub staging_dir: String,
    /// The new version dir the staging dir will be renamed to (never existed before), for config that must name its own home.
    pub prepared_dir: String,
    /// The key's current version (may be in use by a running chat): read-only, never modify it. `None`: there is none.
    pub previous_prepared_dir: Option<String>,
    pub appdir: String,
    /// The agent's CLI binary as the registry resolved it (absolute), for a preparer that runs it (Codex: state-DB seeding); `None` when not
    /// installed or not known.
    pub cli_bin: Option<String>,
    pub logger: Rc<dyn SessionProfilePrepareLogger>,
    pub signal: Option<AbortSignal>,
}

/// What [`SessionProfilePreparer::inputs`] may look at: no profile content, no secrets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionProfilePrepareInputsContext {
    pub agent: SessionProfileAgentId,
    pub account_key: String,
    pub account_home: Option<String>,
    pub system_homes: AgentHomes,
    pub appdir: String,
}

/// One agent's preparer. TS's optional members are default methods.
#[async_trait(?Send)]
pub trait SessionProfilePreparer {
    fn agent(&self) -> SessionProfileAgentId;
    /// One prepared dir per account (Codex) rather than one shared by every account of the agent.
    fn per_account(&self) -> bool;
    /// Bump it whenever the preparer's output changes for the same inputs (a new recipe key, a fixed bug): every prepared dir built by another
    /// version is stale. Keep it as a constant next to the preparer.
    fn version(&self) -> String {
        "0".to_owned()
    }
    /// The absolute paths of the Global files the preparer reads: their content (or absence) is part of the staleness fingerprint, so a Global
    /// change re-prepares. Must be cheap and pure (no I/O).
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        Vec::new()
    }
    /// Writes the agent-native files into `ctx.staging_dir`; answers the manifest's `agentSection`, always this agent's variant.
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections>;
    /// Proves the staged files isolate as intended; fails with a user-facing reason when not.
    async fn validate(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<()> {
        Ok(())
    }
    /// Whether a published version whose fingerprint is current can still be launched from: `None` when it can, else why not; the lifecycle
    /// then prepares a new version instead of answering it (Codex: its seeded state DB is missing, spec §6.2). Asked by every job that would
    /// answer the current version, so before every launch. Read-only and cheap; an error counts as unusable.
    async fn unusable_reason(&self, prepared_dir: &str) -> rt::Result<Option<String>> {
        Ok(None)
    }
}

/// Every agent's preparer; `None` marks an unsupported agent.
pub type SessionProfilePreparers = AgentProfileRecord<Option<Rc<dyn SessionProfilePreparer>>>;

/// TS `sessionProfilePreparers`: the four real ones.
pub fn session_profile_preparers() -> SessionProfilePreparers {
    AgentProfileRecord {
        claude: Some(Rc::new(ClaudePreparer)),
        codex: Some(Rc::new(CodexPreparer)),
        grok: Some(Rc::new(GrokPreparer)),
        opencode: Some(Rc::new(OpencodePreparer)),
    }
}
