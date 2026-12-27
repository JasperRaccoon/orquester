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
use orq_api_5::api_pkg::{
    AccountSkip, AccountSkipReason, CreateSessionRequest, ExpressionContext, ExpressionLoopContext, ExpressionNodeState, RegistryKind, RenderOptions,
    SessionOwner, SessionSummary, WorkflowSessionOwner, render_template,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    CreateAgentChatSessionFields, ModelSelection, ProviderOptionSelection, ProviderOptionSelectionValue, RuntimeMode,
};
use orq_chat_client_1::chat_client::{
    AgentView, DaemonApi, LoadAgentsOptions, ModelSelectionInput, ToolError, expect_ok, find_agent, list_sessions, load_agents,
    resolve_model_selection, validate_account_id,
};
use orq_config_3::config_pkg::workflows::{AgentModelOption, AgentModelOptionValue};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonMethod, DaemonRequestOptions};
use orq_mcp_4::mcp::reads::read_session;
use orq_root_3::workflows::sandbox::redact::{SecretRedactor, create_redactor, redact_context_value, secret_placeholder};
use orq_workflows_agent_1::workflows::agent::failover::{AgentCandidate, CandidateCheck, CandidateScope};
use rt::{Result, date, json, re, sort, str16};
use serde_json::{Map, Value};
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
        let read = self.agents.borrow().clone();
        if let Some(agents) = read {
            return Ok(agents);
        }
        let agents: Rc<[AgentView]> = load_agents(&*self.api, LoadAgentsOptions { include_legacy_models: true }).await?.into();
        *self.agents.borrow_mut() = Some(agents.clone());
        Ok(agents)
    }

    pub fn invalidate(&self) {
        let _previous = self.agents.replace(None);
    }

    /// The names to show for an agent and its model; the ids themselves when the catalogue does not know them or cannot be read.
    pub async fn labels(&self, agent: &str, model: &str) -> CatalogLabels {
        let ids = || CatalogLabels { agent_label: agent.to_owned(), model_label: model.to_owned() };
        let Ok(agents) = self.list().await else { return ids() };
        let Some(view) = agents.iter().find(|a| a.id == agent) else { return ids() };
        let model_view = view.models.iter().find(|m| m.slug == model);
        CatalogLabels { agent_label: view.name.clone(), model_label: model_view.map_or(model, |m| &m.name).to_owned() }
    }

    /// The model's context window in tokens, when its catalogue states one (a handoff into it is sized by it).
    pub async fn context_window(&self, agent: &str, model: &str) -> Option<i64> {
        self.list().await.ok()?.iter().find(|a| a.id == agent)?.models.iter().find(|m| m.slug == model)?.context_window
    }

    /// The catalogue's verdict on a candidate: the agent is installed and enabled, the model and its options are ones the provider lists
    /// (normalised as the composer would), and the account is one of the agent's family. A refused agent or model passes over the whole chain
    /// entry; a refused account only that account. Fails only when the catalogue cannot be read.
    pub async fn check(&self, candidate: AgentCandidate) -> Result<CandidateCheck> {
        let agents = self.list().await?;
        let refused = |scope: CandidateScope, why: AccountSkipReason, detail: String| {
            let label = json::non_empty(candidate.account_label.as_deref()).map(str::to_owned);
            let skip = AccountSkip { agent: candidate.agent.clone(), account_id: candidate.account_id.clone(), label, why, detail, origin: rt::Origin::new() };
            Ok(CandidateCheck::Refused { scope, skip })
        };
        let Ok(view) = find_agent(&agents, &candidate.agent) else {
            let detail = format!("{} is not a chat agent on this host", candidate.agent);
            return refused(CandidateScope::Chain, AccountSkipReason::Catalog, detail);
        };
        if !view.enabled {
            return refused(CandidateScope::Chain, AccountSkipReason::Catalog, format!("{} is not available on this host", candidate.agent));
        }
        let options: IndexMap<String, ProviderOptionSelectionValue> =
            candidate.options.iter().map(|option| (option.id.clone(), selection_value(&option.value))).collect();
        let input = ModelSelectionInput { model: Some(&candidate.model), options: Some(&options), ..Default::default() };
        let selection = match resolve_model_selection(view, input) {
            Ok(selection) => selection,
            Err(error) => return refused(CandidateScope::Chain, AccountSkipReason::Catalog, error.message().to_owned()),
        };
        if let Err(error) = validate_account_id(view, Some(&candidate.account_id)) {
            return refused(CandidateScope::Account, AccountSkipReason::Unavailable, error.message().to_owned());
        }
        let options = selection.options.into_iter().map(model_option).collect();
        Ok(CandidateCheck::Ok(AgentCandidate { model: selection.model, options, ..candidate }))
    }
}

/// A block's option value as a model selection takes it: one union, declared by config and by the agent chat.
fn selection_value(value: &AgentModelOptionValue) -> ProviderOptionSelectionValue {
    match value {
        AgentModelOptionValue::Boolean(value) => ProviderOptionSelectionValue::Boolean(*value),
        AgentModelOptionValue::String(value) => ProviderOptionSelectionValue::String(value.clone()),
        AgentModelOptionValue::Other(value) => ProviderOptionSelectionValue::String(json::string(value)),
    }
}

fn model_option(selection: ProviderOptionSelection) -> AgentModelOption {
    let value = match selection.value {
        ProviderOptionSelectionValue::Boolean(value) => AgentModelOptionValue::Boolean(value),
        ProviderOptionSelectionValue::String(value) => AgentModelOptionValue::String(value),
    };
    AgentModelOption { id: selection.id, value, extra: Default::default() }
}

const MAX_TITLE_CHARS: usize = 300;

/// `redact_context_value` over the whole context, its keys included; `secrets` is left empty for the caller. A root whose very name is a
/// secret's value is missing afterwards, as it is in TS.
fn redact_expression_context(context: ExpressionContext, redactor: &dyn SecretRedactor) -> ExpressionContext {
    let ExpressionContext { nodes, input, trigger, run, project, secrets: _, workflow, r#loop } = context;
    let pass = r#loop.as_ref().map(|r#loop| r#loop.pass);
    let roots = [
        ("nodes", Some(json::to_value(&nodes))),
        ("input", input),
        ("trigger", trigger),
        ("run", run),
        ("project", project),
        ("workflow", workflow),
        ("loop", r#loop.as_ref().map(json::to_value)),
    ];
    let roots: Map<String, Value> = roots.into_iter().filter_map(|(name, value)| Some((name.to_owned(), value?))).collect();
    let mut redacted = redact_context_value(Value::Object(roots), redactor);
    let mut take = |name: &str| redacted.as_object_mut().and_then(|roots| roots.remove(name));
    let node = |state: Value| ExpressionNodeState {
        output: state.get("output").cloned(),
        status: json::get_str(&state, &["status"]).unwrap_or_default().to_owned(),
        error: state.get("error").cloned(),
    };
    let nodes = match take("nodes") {
        Some(Value::Object(nodes)) => nodes.into_iter().map(|(name, state)| (name, node(state))).collect(),
        _ => IndexMap::new(),
    };
    let feedback = |r#loop: Value| json::get_str(&r#loop, &["feedback"]).map(str::to_owned);
    ExpressionContext {
        nodes,
        input: take("input"),
        trigger: take("trigger"),
        run: take("run"),
        project: take("project"),
        secrets: IndexMap::new(),
        workflow: take("workflow"),
        r#loop: take("loop").zip(pass).map(|(r#loop, pass)| ExpressionLoopContext { pass, feedback: feedback(r#loop) }),
    }
}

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
    let configured = configured.filter(|configured| !str16::trim(configured).is_empty())?;
    let redactor = create_redactor(secrets);
    let rendered = if configured.contains("{{") {
        let placeholders = secrets.keys().map(|name| (name.clone(), secret_placeholder(name))).collect();
        let context = redact_expression_context(expression_context().ok()?, &*redactor);
        render_template(configured, &ExpressionContext { secrets: placeholders, ..context }, RenderOptions::default()).text
    } else {
        configured.to_owned()
    };
    // Control and format characters (ESC, BEL, C1 CSI, bidi overrides, zero-width…): never in a tab label.
    let flat = re!(r"[\p{Cc}\p{Cf}]", "gu").replace(&redactor.text(&rendered), " ");
    let flat = re!(r"\s+", "g").replace(&flat, " ");
    // Flattening can itself spell a secret ("a\nb" becomes "a b"): redact what is shown, too.
    Some(redactor.text(str16::trim(&flat))).filter(|title| !title.is_empty())
}

/// The title a new chat is created with: the configured one, else "<Workflow> · <Block>", at most `MAX_TITLE_CHARS` UTF-16 units.
pub fn session_title(workflow_name: &str, block_name: &str, configured: Option<&str>) -> String {
    let title = match json::non_empty(configured.map(str16::trim)) {
        Some(configured) => configured.to_owned(),
        None => format!("{workflow_name} · {block_name}"),
    };
    if str16::len(&title) <= MAX_TITLE_CHARS {
        return title;
    }
    let mut cut = MAX_TITLE_CHARS - 1;
    // Never split a surrogate pair.
    if str16::char_code_at(&title, cut - 1).is_some_and(|last| (0xd800..=0xdbff).contains(&last)) {
        cut -= 1;
    }
    format!("{}…", str16::slice(&title, 0, cut as i64))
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
    let CreateBodyInput { candidate, project_path, title, owner, profile_id } = input;
    let option = |option: &AgentModelOption| ProviderOptionSelection { id: option.id.clone(), value: selection_value(&option.value), origin: rt::Origin::new() };
    let chat = CreateAgentChatSessionFields {
        account_id: Some(candidate.account_id.clone()),
        model_selection: Some(ModelSelection {
            instance_id: None,
            model: candidate.model.clone(),
            options: Some(candidate.options.iter().map(option).collect()),
            origin: rt::Origin::new(),
        }),
        runtime_mode: Some(RuntimeMode::FullAccess),
        unattended: Some(true),
        ..Default::default()
    };
    CreateSessionRequest {
        kind: RegistryKind::AgentChat,
        ref_id: candidate.agent.clone(),
        project_path: Some(project_path.to_owned()),
        cwd: Some(project_path.to_owned()),
        title: Some(title.to_owned()),
        account_id: Some(candidate.account_id.clone()),
        profile_id: profile_id.map(str::to_owned),
        chat: Some(chat),
        owner: Some(SessionOwner::Workflow(owner.clone())),
        ..Default::default()
    }
}

/// The daemon's refusals of a launch's Agent Profile (`SessionProfileError` codes through the create route).
const PROFILE_REFUSALS: &[&str] = &["PROFILE_NOT_FOUND", "PROFILE_NOT_READY", "PROFILE_UNSUPPORTED_AGENT"];

/// A create refused over the block's Agent Profile: the run's error message, or `None` for any other refusal. Not a candidate's problem:
/// another account or agent would launch without the profile the block names, or hit the same refusal, so the block fails at once (§5.5: never
/// Global).
pub fn profile_refusal_message(code: &str, message: &str, profile_id: Option<&str>) -> Option<String> {
    let profile_id = profile_id.filter(|_| PROFILE_REFUSALS.contains(&code))?;
    Some(if code == "PROFILE_NOT_FOUND" {
        format!("The Agent Profile this block launches with ({profile_id}) no longer exists. Pick another profile, or Global, in the block's settings.")
    } else {
        format!("The Agent Profile this block launches with could not be used: {message}")
    })
}

fn same_owner(a: Option<&SessionOwner>, b: &WorkflowSessionOwner) -> bool {
    matches!(a, Some(SessionOwner::Workflow(a)) if a == b)
}

/// A session this owner created at or after `since` that the block does not know yet: the create whose answer a restart lost. The newest wins.
pub async fn find_owned_session(api: &dyn DaemonApi, owner: &WorkflowSessionOwner, since: &str, known: &[String]) -> Result<Option<SessionSummary>> {
    let since_ms = date::parse(since);
    let created_at = |session: &SessionSummary| date::parse(&session.created_at);
    let mut found = list_sessions(api, None).await?;
    found.retain(|session| {
        session.kind == RegistryKind::AgentChat
            && same_owner(session.owner.as_ref(), owner)
            && !known.contains(&session.id)
            && (!since_ms.is_finite() || created_at(session) >= since_ms)
    });
    sort::sort_by_num(&mut found, |a, b| created_at(b) - created_at(a));
    Ok(found.into_iter().next())
}

/// Create the session. Fails with the daemon's `ToolError` (HOST_UNAVAILABLE is the caller's to retry).
pub async fn create_session(api: &dyn DaemonApi, body: &CreateSessionRequest) -> Result<SessionSummary> {
    let opts = DaemonRequestOptions { body: Some(json::to_value(body)), ..Default::default() };
    let Ok(res) = api.request(DaemonMethod::Post, "/api/sessions", opts).await else {
        return Err(ToolError::new("HOST_UNAVAILABLE", "The daemon call failed.").into());
    };
    read_session(expect_ok(res)?)
}
