//! Port of apps/daemon/src/agent-host/adapters/codex/probe.ts
//!
//! Codex adapter: the provider snapshot probe (spec §4.1, §4.5 Codex "Probe", §4.6.2, §4.6.3).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexProvider.ts:325-487, 674-687`.
//!
//! One short-lived `codex app-server` serves models, auth, skills and usage. **Probes never authenticate and never open a real
//! session** (§4.1): the whole sequence is `initialize` and read-only reads; `10-…` in the fixtures proves it costs no tokens and
//! starts no turn.
//!
//! `account/rateLimits/read` is an *enrichment*: a timeout or a failure degrades to "no usage this probe" rather than costing the
//! account and the model list.
use super::capabilities::{CODEX_ADAPTER_CAPABILITIES, CODEX_REF_IDS};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::{ClientRequestOf, CodexProtocol, client_request};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexPeer;
use orq_adapter_codex_3::agent_host::adapters::codex::usage::usage_windows_from_rate_limits;
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentAdapterId, ModelCapabilities, ProviderAuth, ProviderAuthStatus, ProviderModel, ProviderOptionChoice, ProviderOptionDescriptor,
    ProviderSnapshot, ProviderSnapshotStatus, ProviderUsageLimits, ProviderUsageUnavailable, ProviderUsageUnavailableReason,
    SelectProviderOptionDescriptor, Skill, SkillScope, SlashCommand, WorkspaceSnapshot,
};
use rt::{Result, num, re};
use std::collections::HashSet;
use serde_json::Value;
use std::rc::Rc;
use std::sync::LazyLock;

/// Codex advertises exactly **two** slash commands and has no custom-prompt catalogue: `~/.codex/prompts/*.md` is never enumerated by
/// any RPC, and `command.list` has no Codex equivalent (§4.6.2).
///
/// `/compact` is the host-synthesised entry of §4.6.3 (compaction is a host route), `/feedback` is Codex's own. `/effort` is NOT here:
/// it is client-only.
///
/// *T3: `apps/server/src/provider/Layers/CodexProvider.ts:680-687`: the whole Codex command catalog is these two hard-coded rows.*
pub static CODEX_SLASH_COMMANDS: LazyLock<Vec<SlashCommand>> = LazyLock::new(|| {
    [("compact", "Summarise the conversation to free context"), ("feedback", "Send feedback about Codex to OpenAI")]
        .map(|(name, description)| SlashCommand { name: name.into(), description: Some(description.into()), input: None, origin: rt::Origin::new() })
        .into()
});

/// The menu's empty state: Orquester treats Codex's missing command catalog as a **known gap** and says so, rather than letting an
/// empty list read as a failed probe (§4.6.2 "differs"). Carried on the snapshot as `command_catalog_note`, which the composer renders.
const CODEX_COMMAND_CATALOG_NOTE: &str = "Codex reports no commands";

/// The oldest `codex` this adapter speaks to. Below it the session is refused with the required version in the message rather than
/// started and allowed to fail on the first unrecognised frame (§3.2, §10).
///
/// The bindings are generated from 0.154.0, and `thread/turns/list` / `thread/revert` (the only rollback path that works on a paginated
/// thread) were added after T3's pin, so anything that predates them cannot roll back.
pub const MINIMUM_CODEX_VERSION: &str = "0.154.0";

/// What [`probe_codex`] reads from.
#[derive(Clone)]
pub struct CodexProbeInput {
    pub peer: Rc<CodexPeer>,
    /// The `initialize` response, already obtained by the handshake.
    pub initialize: CodexProtocol::InitializeResponse,
    /// Scopes the per-cwd skills overlay (§4.6.4).
    pub cwd: Option<String>,
    pub now_iso: String,
    /// `(message, detail)`; the detail is the failed read's error message.
    pub on_warning: OnWarning,
}

type OnWarning = Option<Rc<dyn Fn(&str, Option<&Value>)>>;

/// Parse the version out of `initialize`'s `userAgent`, the ONLY source (§4.5).
pub fn codex_version_from_user_agent(user_agent: &str) -> Option<String> {
    re!(r"\/([^\s]+)").exec(user_agent)?.get(1).map(str::to_owned)
}

/// Compare two dotted versions: whether `version` is at least `minimum`. An unreadable version is **unsupported** wherever a window
/// exists (§10 "a CLI whose version cannot be read is treated as unsupported").
pub fn meets_minimum_version(version: Option<&str>, minimum: &str) -> bool {
    let Some(version) = version else { return false };
    let parse = |value: &str| -> Vec<f64> {
        let parts = re!(r"[.+-]").split(value).into_iter().map(|part| num::parse_int(part, 10));
        parts.map(|part| if part.is_finite() { part } else { 0.0 }).collect()
    };
    let (left, right) = (parse(version), parse(minimum));
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0.0);
        let b = right.get(index).copied().unwrap_or(0.0);
        if a != b {
            return a > b;
        }
    }
    true
}

/// Run the whole probe against an already-handshaken peer.
///
/// Every read is individually bounded and individually recoverable: a failed one shrinks the snapshot, it never fails it (§3.1
/// "Provider snapshots refresh on a slow interval"). It fails only on rate limits it cannot turn into windows.
pub async fn probe_codex(input: CodexProbeInput) -> Result<ProviderSnapshot> {
    let CodexProbeInput { peer, initialize, cwd, now_iso, on_warning } = input;
    let version = codex_version_from_user_agent(&initialize.user_agent);

    let account = read_optional::<client_request::AccountRead>(
        &peer,
        CodexProtocol::v2::GetAccountParams::default(),
        AGENT_HOST_DEADLINES.auth_probe_ms,
        "account/read",
        &on_warning,
    )
    .await;

    let auth = to_provider_auth(account.as_ref());

    let answered = ProviderSnapshot {
        installed: true,
        version: version.clone(),
        slash_commands: CODEX_SLASH_COMMANDS.clone(),
        command_catalog_note: Some(CODEX_COMMAND_CATALOG_NOTE.into()),
        ..uninstalled_codex_snapshot(&now_iso, None)
    };

    // A logged-out CLI has no models, no skills and no usage to report, and asking for them wastes a round trip (§4.5). Login is never
    // performed from the GUI: the flow is `CODEX_HOME=… codex login` on the host.
    if auth.status == ProviderAuthStatus::Unauthenticated {
        return Ok(ProviderSnapshot {
            status: ProviderSnapshotStatus::Degraded,
            message: Some("Not signed in. Run `codex login` in a terminal for this account.".into()),
            auth,
            ..answered
        });
    }

    let models = rt::spawn(read_models(peer.clone(), on_warning.clone()));
    let skills = rt::spawn(read_skills(peer.clone(), cwd.clone(), on_warning.clone()));
    let usage_limits = rt::spawn(read_usage(peer, now_iso.clone(), on_warning));
    // The only one that can fail goes first, so that a failure answers at once, as `Promise.all` does.
    let usage_limits = usage_limits.await?;
    let (models, skills) = (models.await, skills.await);

    let below_minimum = !meets_minimum_version(version.as_deref(), MINIMUM_CODEX_VERSION);
    let message = below_minimum.then(|| {
        format!(
            "codex {} is below the required {MINIMUM_CODEX_VERSION}; chat sessions are refused until it is updated.",
            version.as_deref().unwrap_or("(unknown version)")
        )
    });

    Ok(ProviderSnapshot {
        status: if below_minimum { ProviderSnapshotStatus::Degraded } else { ProviderSnapshotStatus::Ready },
        message,
        auth,
        models,
        // Only SKILLS are re-scoped per cwd for Codex; the command list is machine-level (§4.6.4).
        workspace_snapshots: cwd.map(|cwd| {
            vec![WorkspaceSnapshot { cwd, checked_at: now_iso, slash_commands: CODEX_SLASH_COMMANDS.clone(), skills: skills.clone(), origin: rt::Origin::new() }]
        }),
        skills,
        usage_limits: Some(usage_limits),
        ..answered
    })
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for Codex before any probe has run in this host process. No I/O.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)`, seeded at construction before any
/// probe.*
///
/// **`models` is empty, and that is not a gap in this layer.** Codex's catalog exists only behind `model/list` on a running
/// `codex app-server`; there is no manifest to bundle, and a made-up slug would name a model the installed CLI may not serve. What
/// closes Codex's window is the correlated disk cache and the forced boot probe. The command catalog is static, so it is seeded.
pub fn pending_codex_snapshot(now_iso: &str) -> ProviderSnapshot {
    ProviderSnapshot {
        // Never `Error`: an unlooked-at provider must not raise the client's "sign in again" toast (`adapters/pending.rs`).
        status: ProviderSnapshotStatus::Unknown,
        message: Some(pending_status_message("Codex")),
        slash_commands: CODEX_SLASH_COMMANDS.clone(),
        command_catalog_note: Some(CODEX_COMMAND_CATALOG_NOTE.into()),
        ..uninstalled_codex_snapshot(now_iso, None)
    }
}

/// The snapshot for a host where `codex` is not on PATH at all.
pub fn uninstalled_codex_snapshot(now_iso: &str, message: Option<&str>) -> ProviderSnapshot {
    ProviderSnapshot {
        id: AgentAdapterId::Codex,
        ref_ids: CODEX_REF_IDS.iter().map(|id| (*id).to_owned()).collect(),
        installed: false,
        version: None,
        status: ProviderSnapshotStatus::Error,
        message: message.map(str::to_owned),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: now_iso.to_owned(),
        models: vec![],
        slash_commands: vec![],
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: CODEX_ADAPTER_CAPABILITIES,
        origin: rt::Origin::new(),
    }
}

// --- Pieces ---

/// §7.7: `Unauthenticated` only on PROOF: here, `account/read` answering with no account AND `requiresOpenaiAuth`. An unreadable answer,
/// or one that simply has no account while the CLI does not require an OpenAI login, is `Unknown`. *T3: `CodexProvider.ts:540-558`.*
fn to_provider_auth(account: Option<&CodexProtocol::v2::GetAccountResponse>) -> ProviderAuth {
    use CodexProtocol::v2::Account;
    let Some(account) = account else { return ProviderAuth::new(ProviderAuthStatus::Unknown) };
    let authenticated = |kind: &str, label: &str, email: Option<String>| ProviderAuth {
        r#type: Some(kind.to_owned()),
        label: Some(label.to_owned()),
        email,
        ..ProviderAuth::new(ProviderAuthStatus::Authenticated)
    };
    match &account.account {
        None if account.requires_openai_auth => ProviderAuth::new(ProviderAuthStatus::Unauthenticated),
        Some(Account::Chatgpt { email, plan_type }) => authenticated("chatgpt", plan_type.as_str(), email.clone()),
        Some(Account::ApiKey) => authenticated("apiKey", "API key", None),
        Some(Account::AmazonBedrock { .. }) => authenticated("amazonBedrock", "Amazon Bedrock", None),
        None | Some(Account::Unrecognized(_)) => ProviderAuth::new(ProviderAuthStatus::Unknown),
    }
}

/// `model/list` is **paginated by `cursor`** (§4.5); follow it to the end.
async fn read_models(peer: Rc<CodexPeer>, on_warning: OnWarning) -> Vec<ProviderModel> {
    let mut models = vec![];
    let mut cursor: Option<String> = None;
    // A guard against a server that never clears `nextCursor`.
    for _page in 0..20 {
        let params = CodexProtocol::v2::ModelListParams { cursor: cursor.map(Some), ..Default::default() };
        let response = read_optional::<client_request::ModelList>(&peer, params, AGENT_HOST_DEADLINES.probe_ms, "model/list", &on_warning).await;
        let Some(response) = response else { break };
        models.extend(response.data.into_iter().filter(|model| !model.hidden).map(to_provider_model));
        cursor = response.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    models
}

fn to_provider_model(model: CodexProtocol::v2::Model) -> ProviderModel {
    let mut descriptors = vec![];
    let is_default = |is: bool| is.then_some(true);

    if !model.supported_reasoning_efforts.is_empty() {
        // Codex `effort` is a plain non-empty STRING on the wire, not an enum (§4.1): the option ids are whatever the server reports,
        // including `xhigh`, `max` and `ultra`.
        let options = model.supported_reasoning_efforts.into_iter().map(|option| ProviderOptionChoice {
            label: title_case(&option.reasoning_effort),
            description: Some(option.description),
            is_default: is_default(option.reasoning_effort == model.default_reasoning_effort),
            id: option.reasoning_effort,
            origin: rt::Origin::new(),
        });
        descriptors.push(ProviderOptionDescriptor::Select(SelectProviderOptionDescriptor {
            id: "effort".into(),
            label: "Reasoning".into(),
            options: options.collect(),
            current_value: Some(model.default_reasoning_effort),
            ..Default::default()
        }));
    }

    if !model.service_tiers.is_empty() {
        let options = model.service_tiers.into_iter().map(|tier| ProviderOptionChoice {
            is_default: is_default(Some(&tier.id) == model.default_service_tier.as_ref()),
            id: tier.id,
            label: tier.name,
            description: Some(tier.description),
            origin: rt::Origin::new(),
        });
        descriptors.push(ProviderOptionDescriptor::Select(SelectProviderOptionDescriptor {
            id: "serviceTier".into(),
            label: "Speed".into(),
            options: options.collect(),
            current_value: model.default_service_tier,
            ..Default::default()
        }));
    }

    ProviderModel {
        slug: model.model,
        name: model.display_name,
        is_default: is_default(model.is_default),
        is_legacy: model.upgrade.map(|_| true),
        capabilities: (!descriptors.is_empty()).then_some(ModelCapabilities { option_descriptors: Some(descriptors), origin: rt::Origin::new() }),
        // The autocompact limits are added to it later.
        origin: rt::Origin::ordered(&["slug", "name", "isDefault", "isLegacy", "capabilities", "autoCompact"]),
        ..Default::default()
    }
}

/// Skills come from `skills/list {cwds:[cwd]}` (§4.6.2).
async fn read_skills(peer: Rc<CodexPeer>, cwd: Option<String>, on_warning: OnWarning) -> Vec<Skill> {
    let params = CodexProtocol::v2::SkillsListParams { cwds: cwd.clone().map(|cwd| vec![cwd]), ..Default::default() };
    let response = read_optional::<client_request::SkillsList>(&peer, params, AGENT_HOST_DEADLINES.probe_ms, "skills/list", &on_warning).await;
    response.map(|response| skills_from_list(&response, cwd.as_deref())).unwrap_or_default()
}

/// A `skills/list` answer as [`Skill`]s, deduplicated by name: the entry for `cwd` when there is one (else every entry). Shared by the
/// probe and a profile session's own catalog.
pub fn skills_from_list(response: &CodexProtocol::v2::SkillsListResponse, cwd: Option<&str>) -> Vec<Skill> {
    // Prefer the entry for the cwd we ASKED about; only fall back to flattening every entry. With `cwds:[cwd]` there is normally exactly
    // one, but a server that answers for more than it was asked would otherwise let another directory's skills win the dedupe.
    let mut source: Vec<_> = response.data.iter().filter(|entry| cwd == Some(entry.cwd.as_str())).collect();
    if source.is_empty() {
        source = response.data.iter().collect();
    }

    let mut seen = HashSet::new();
    let skills = source.into_iter().flat_map(|entry| &entry.skills).filter(|skill| seen.insert(skill.name.as_str()));
    skills
        .map(|skill| {
            let interface = skill.interface.as_ref();
            Skill {
                name: skill.name.clone(),
                path: skill.path.clone(),
                enabled: skill.enabled,
                description: Some(skill.description.clone()),
                // `shortDescription` is the legacy SKILL.md field; SKILL.json puts it under `interface`. T3 reads both, in that order.
                short_description: skill.short_description.clone().or_else(|| interface?.short_description.clone()),
                display_name: interface.and_then(|interface| interface.display_name.clone()),
                scope: Some(map_skill_scope(&skill.scope)),
                user_invocation_only: None,
                user_invocable: None,
                origin: rt::Origin::new(),
            }
        })
        .collect()
}

/// Codex's scopes are `user|repo|system|admin`; §4.6.1's are `user|project|plugin|bundled`.
fn map_skill_scope(scope: &CodexProtocol::v2::SkillScope) -> SkillScope {
    use CodexProtocol::v2::SkillScope as Codex;
    match scope {
        Codex::User => SkillScope::User,
        Codex::Repo => SkillScope::Project,
        Codex::System | Codex::Admin => SkillScope::Bundled,
        Codex::Unrecognized(scope) => SkillScope::from(scope.as_str()),
    }
}

/// Usage is an **enrichment** (§4.5): a failure here degrades to "no usage this probe" (`ProbeFailed` keeps the last good bars) rather
/// than costing the account and model list.
async fn read_usage(peer: Rc<CodexPeer>, now_iso: String, on_warning: OnWarning) -> Result<ProviderUsageLimits> {
    let params = CodexProtocol::v2::GetAccountRateLimitsParams { exclude_reset_credit_details: Some(true), ..Default::default() };
    let label = "account/rateLimits/read";
    let response = read_optional::<client_request::AccountRateLimitsRead>(&peer, params, AGENT_HOST_DEADLINES.probe_ms, label, &on_warning).await;
    let without = |reason| Some(ProviderUsageUnavailable { reason, message: None, origin: rt::Origin::new() });
    let Some(response) = response else {
        let unavailable = without(ProviderUsageUnavailableReason::ProbeFailed);
        return Ok(ProviderUsageLimits { checked_at: now_iso, windows: vec![], unavailable, origin: rt::Origin::new() });
    };
    let windows = usage_windows_from_rate_limits(&response.rate_limits)?;
    // An API-key account has no subscription window: `Unsupported` CLEARS the bars rather than keeping stale ones (§4.1).
    let unavailable = if windows.is_empty() { without(ProviderUsageUnavailableReason::Unsupported) } else { None };
    Ok(ProviderUsageLimits { checked_at: now_iso, windows, unavailable, origin: rt::Origin::new() })
}

async fn read_optional<M: ClientRequestOf>(
    peer: &CodexPeer,
    params: M::Params,
    timeout_ms: i64,
    label: &str,
    on_warning: &OnWarning,
) -> Option<M::Result> {
    match with_deadline(peer.request::<M>(params), DeadlineOptions::new(format!("codex {label}"), timeout_ms)).await {
        Ok(answer) => Some(answer),
        Err(error) => {
            if let Some(on_warning) = on_warning {
                on_warning(&format!("codex probe: {label} failed"), Some(&error.message().into()));
            }
            None
        }
    }
}

fn title_case(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        // `value[0]` is half of a character beyond the BMP, and has no upper case.
        Some(first) if first.len_utf16() == 1 => first.to_uppercase().chain(chars).collect(),
        _ => value.to_owned(),
    }
}
