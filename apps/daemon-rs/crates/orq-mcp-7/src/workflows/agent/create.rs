//! Port of apps/daemon/src/workflows/agent/create.ts
//!
//! Automated workflows, the catalogue check and the session create of an agent block (spec §5.1).
//!
//! The create is the MCP's `create_session`, spelled for an unattended run: `kind: "agent-chat"`, the registry refId, the project as
//! `projectPath` and `cwd`, a title, `accountId` ALWAYS explicit ("system" included: an omitted one would silently become the family default),
//! `chat: {accountId, modelSelection, runtimeMode: "full-access", unattended: true}` and the `owner` that ties the tab to the run. A block's
//! Agent Profile rides as `profileId` (spec 2026-10-18 §5.5): the launch is unattended, so a missing or failed profile fails it, never Global.
//! The model is validated against the provider catalogue first (the host only shape-checks), and the account's family is re-checked here: the
//! daemon's create silently degrades a wrong-family id to the system login.
//!
//! `POST /api/sessions` has no command id, so a create is made idempotent across a restart by its `owner`: a session this block's owner names,
//! created at or after the create began and not one the block already knows, IS the one the lost response would have named.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{CreateSessionRequest, ExpressionContext, SessionSummary, WorkflowSessionOwner};
use orq_chat_client_1::chat_client::{AgentView, DaemonApi};
use orq_workflows_agent_1::workflows::agent::failover::{AgentCandidate, CandidateCheck};
use rt::Result;
use std::cell::RefCell;
use std::rc::Rc;

/// [`AgentCatalog::labels`]' answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogLabels {
    pub agent_label: String,
    pub model_label: String,
}

/// One catalogue read per selection pass (`load_agents` reads five routes).
pub struct AgentCatalog {
    api: Rc<dyn DaemonApi>,
    agents: RefCell<Option<Rc<[AgentView]>>>,
}

impl AgentCatalog {
    pub fn new(api: Rc<dyn DaemonApi>) -> Self {
        Self { api, agents: RefCell::new(None) }
    }

    /// Every agent, legacy models included; read once until [`invalidate`](Self::invalidate).
    pub async fn list(&self) -> Result<Rc<[AgentView]>> {
        todo!()
    }

    pub fn invalidate(&self) {
        let _previous = self.agents.replace(None);
    }

    /// The names to show for an agent and its model; the ids themselves when the catalogue does not know them or cannot be read.
    pub async fn labels(&self, agent: &str, model: &str) -> CatalogLabels {
        todo!()
    }

    /// The model's context window in tokens, when its catalogue states one (a handoff into it is sized by it).
    pub async fn context_window(&self, agent: &str, model: &str) -> Option<i64> {
        todo!()
    }

    /// The catalogue's verdict on a candidate: the agent is installed and enabled, the model and its options are ones the provider lists
    /// (normalised as the composer would), and the account is one of the agent's family. A refused agent or model passes over the whole chain
    /// entry; a refused account only that account. Fails only when the catalogue cannot be read.
    pub async fn check(&self, candidate: AgentCandidate) -> Result<CandidateCheck> {
        todo!()
    }
}

const MAX_TITLE_CHARS: usize = 300;

/// A new chat's configured title with its `{{…}}` rendered against the run, like the prompt's, but a chat title is shown on the tab and kept
/// with the session, so no secret value ever reaches it. The run context is redacted BEFORE rendering (a value the renderer JSON-encodes or
/// transforms escapes a quote, a backslash or a newline in it, so a pass over the text alone would no longer find it), `{{ secrets.X }}`
/// renders as `«secret:X»` (the redactor's placeholder), and the rendered text is redacted once more for a secret the render put together.
/// Control and format characters become spaces and whitespace runs one space; redacted again after, for a secret the flattening spelled.
/// `None` when nothing is configured, nothing is left, or the render fails: the caller falls back to the default title rather than failing the
/// block over a label.
///
/// `expression_context` and `secrets` are TS's `ctx` (`|| Ok(ctx.expression_context())`, `&ctx.secrets`); the first is called only when the
/// title has a `{{`.
pub fn render_session_title(
    configured: Option<&str>,
    expression_context: impl FnOnce() -> Result<ExpressionContext>,
    secrets: &IndexMap<String, String>,
) -> Option<String> {
    todo!()
}

/// The title a new chat is created with: the configured one, else "<Workflow> · <Block>", at most `MAX_TITLE_CHARS` UTF-16 units.
pub fn session_title(workflow_name: &str, block_name: &str, configured: Option<&str>) -> String {
    todo!()
}

/// What [`build_create_body`] builds from.
#[derive(Clone, Copy, Debug)]
pub struct CreateBodyInput<'a> {
    pub candidate: &'a AgentCandidate,
    pub project_path: &'a str,
    pub title: &'a str,
    pub owner: &'a WorkflowSessionOwner,
    /// The block's Agent Profile; absent = Global.
    pub profile_id: Option<&'a str>,
}

/// The `POST /api/sessions` body (§5.1 step 2).
pub fn build_create_body(input: CreateBodyInput<'_>) -> CreateSessionRequest {
    todo!()
}

/// A create refused over the block's Agent Profile: the run's error message, or `None` for any other refusal. Not a candidate's problem:
/// another account or agent would launch without the profile the block names, or hit the same refusal, so the block fails at once (§5.5: never
/// Global).
pub fn profile_refusal_message(code: &str, message: &str, profile_id: Option<&str>) -> Option<String> {
    todo!()
}

/// A session this owner created at or after `since` that the block does not know yet: the create whose answer a restart lost. The newest wins.
pub async fn find_owned_session(api: &dyn DaemonApi, owner: &WorkflowSessionOwner, since: &str, known: &[String]) -> Result<Option<SessionSummary>> {
    todo!()
}

/// Create the session. Fails with the daemon's `ToolError` (HOST_UNAVAILABLE is the caller's to retry).
pub async fn create_session(api: &dyn DaemonApi, body: &CreateSessionRequest) -> Result<SessionSummary> {
    todo!()
}
