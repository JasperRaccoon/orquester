//! Port of apps/daemon/src/agent-host/adapters/opencode/snapshot.ts
//!
//! Agent host: the OpenCode provider snapshot (spec §4.1, §4.6.1–§4.6.4).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/OpenCodeProvider.ts` (`flattenOpenCodeModels`,
//! `openCodeCapabilitiesForModel`, the auth inference and the command/skill mapping).
//!
//! **Models and auth come from the same call** (§4.1 "one call, not two"): `GET /provider` returns `{all, default, connected}`, login
//! state is `connected.length > 0` (there is no `opencode auth list`) and the slug is `"${provider.id}/${model.id}"`.
//!
//! Two reality corrections from the captures:
//! - **`model.variants` is an object whose values name the effort** the variant maps to, so the "Reasoning" select is built from real
//!   data, and `minimal` exists on newer models and is absent from T3's synthesised list (fixtures README observation 22).
//! - **The catalogue is enormous**: 4.3 MB for `/provider`, 242 KB `/command`, 230 KB `/skill`, which is why §3.2's "refresh on a slow
//!   interval, serialised, never per request" is a hard requirement. `GET /config` and `/config/providers` carry live credentials and
//!   are deliberately never read here.
use super::semver::{MINIMUM_OPENCODE_VERSION, too_old_message};
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::http::{OpenCodeClient, OpenCodeRequestOptions};
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::{
    OpenCodeAgentMode, OpenCodeAgentRow, OpenCodeCommandRow, OpenCodeModelRow, OpenCodeSkillRow, ProviderListResponse, open_code_routes,
};
use orq_adapters_1::agent_host::adapters::pending::pending_status_message;
use orq_agent_host_boxes_1::agent_host::adapter::SessionCatalog;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ModelCapabilities, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderModel,
    ProviderModelAutoCompact, ProviderOptionChoice, ProviderOptionDescriptor, ProviderSnapshot, ProviderSnapshotStatus,
    SelectProviderOptionDescriptor, SessionModelSwitch, Skill, SlashCommand, SlashCommandInput, WorkspaceSnapshot,
};
use rt::{Promise, Result, intl, num, sort, str16};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::HashSet;

/// Registry ids this adapter serves.
const OPENCODE_REF_IDS: &[&str] = &["opencode"];

/// §4.1 says OpenCode reports no context window; on 1.18.5 it reports both halves. Every main-agent `step-finish` carries that call's
/// `tokens.total` (fixtures README observation 23) and `GET /provider` carries `limit.context` per model, so the meter has a numerator
/// and a denominator. No plan-mode toggle.
///
/// - `approval_feedback_to_subagents`: a child session's permission is rejected with the user's own words (the reply's `message`), which
///   reach that child's model.
/// - `wakes_on_background_completion`: a background `task` call's answer wakes the parent: the server writes its reply, and the adapter
///   opens the woken turn (`claimReply`).
pub const OPENCODE_CAPABILITIES: AdapterCapabilities = AdapterCapabilities {
    session_model_switch: SessionModelSwitch::InSession,
    promptless_turn_continuation: None,
    supports_conversation_rollback: Some(true),
    supports_session_fork: None,
    show_plan_mode_toggle: false,
    reports_context_window: true,
    compaction: ProviderCompaction::Native,
    supports_background_tasks: None,
    supports_task_stop: None,
    approval_feedback_to_subagents: Some(true),
    wakes_on_background_completion: Some(true),
    background_shells_outlive_session: None,
    goals: None,
    origin: rt::Origin::new(),
};

/// §4.6.3: the host features with no CLI equivalent on this surface.
///
/// `/compact` only. **`/effort` is CLIENT-ONLY** (§4.6.5(a)): the composer owns that row and gates it on the selected model actually
/// exposing a reasoning descriptor. Synthesising it here too would make a second `/effort` in the menu whose literal text is forwarded to
/// a CLI that does not implement it.
fn synthesised_commands() -> Vec<SlashCommand> {
    vec![SlashCommand { name: "compact".into(), description: Some("Compact this conversation's context".into()), input: None, origin: rt::Origin::new() }]
}

/// What one server, or the CLI's catalogue commands, listed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeInventory {
    pub providers: ProviderListResponse,
    pub agents: Vec<OpenCodeAgentRow>,
    pub commands: Vec<OpenCodeCommandRow>,
    pub skills: Vec<OpenCodeSkillRow>,
}

/// Starts one bounded read of a catalogue list.
fn start_list(client: &OpenCodeClient, path: &str) -> Promise<Result<Value>> {
    client.get(path, OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.probe_ms))
}

/// The rows of a list route's answer: an answer that is no array has none, and an entry that is no row is dropped.
fn rows<T: DeserializeOwned>(answer: Value) -> Vec<T> {
    match answer {
        // Serde reads a list as a struct's fields in order: only an object is a row.
        Value::Array(rows) => rows.into_iter().filter(Value::is_object).filter_map(|row| serde_json::from_value(row).ok()).collect(),
        _ => vec![],
    }
}

/// Four reads off one server, **concurrently**: over HTTP the server serialises its own database access, and serialising here instead
/// costs a whole extra round of latency on the one probe the user waits for. (The CLI path, `cli_inventory.rs`, really must be
/// sequential.)
///
/// Each call keeps its own deadline, and each degrades independently: a failed `/command` must not cost the model list.
pub async fn load_open_code_inventory(client: &OpenCodeClient) -> OpenCodeInventory {
    // Every call starts here; the awaits below only collect.
    let providers =
        client.get::<ProviderListResponse>(open_code_routes::PROVIDERS, OpenCodeRequestOptions::new(AGENT_HOST_DEADLINES.auth_probe_ms));
    let agents = start_list(client, open_code_routes::AGENTS);
    let commands = start_list(client, open_code_routes::COMMANDS);
    let skills = start_list(client, open_code_routes::SKILLS);
    OpenCodeInventory {
        providers: providers.await.unwrap_or_default(),
        agents: agents.await.map(rows).unwrap_or_default(),
        commands: commands.await.map(rows).unwrap_or_default(),
        skills: skills.await.map(rows).unwrap_or_default(),
    }
}

/// The commands and skills ONE server loaded (`/command`, `/skill`, concurrently, each bounded): a thread's own catalog for the composer
/// (`AgentAdapter.sessionCatalog`), from a profile thread's keyed server, never the global one. `None` when neither read answered.
pub async fn load_open_code_catalog(client: &OpenCodeClient) -> Option<SessionCatalog> {
    let commands = start_list(client, open_code_routes::COMMANDS);
    let skills = start_list(client, open_code_routes::SKILLS);
    let (commands, skills) = (commands.await.ok().map(rows), skills.await.ok().map(rows));
    if commands.is_none() && skills.is_none() {
        return None;
    }
    Some(SessionCatalog { slash_commands: to_slash_commands(&commands.unwrap_or_default()), skills: to_skills(&skills.unwrap_or_default()) })
}

/// `GET /provider` → `"<providerID>/<modelID>" → limit.context`, the context meter's denominator (§7.6).
///
/// Keyed by the same `provider/model` slug a thread's `modelSelection.model` carries. A row with no positive `limit.context` is simply
/// absent: the meter must degrade to a bare count rather than draw a ring against a guess.
pub fn model_context_limits(providers: &ProviderListResponse) -> IndexMap<String, i64> {
    let mut limits = IndexMap::new();
    for provider in &providers.all {
        let Some(models) = provider.models.as_ref().filter(|_| !provider.id.is_empty()) else { continue };
        for (model_id, model) in models {
            let Some(model) = model else { continue };
            if let Some(context) = context_limit(model) {
                limits.insert(format!("{}/{}", provider.id, model.id.as_ref().unwrap_or(model_id)), context);
            }
        }
    }
    limits
}

/// A model's `limit.context` in whole tokens, when it states a positive one.
fn context_limit(model: &OpenCodeModelRow) -> Option<i64> {
    let context = model.limit?.context?;
    (context.is_finite() && context > 0.0).then(|| num::round_i64(context))
}

fn title_case_slug(value: &str) -> String {
    let segments = value.split(['-', '_', '/']).filter(|segment| !segment.is_empty()).map(|segment| {
        let mut rest = segment.chars();
        match rest.next() {
            // `charAt(0)` is half of an astral character, which has no upper case.
            Some(first) if first.len_utf16() == 1 => first.to_uppercase().chain(rest).collect(),
            _ => segment.to_owned(),
        }
    });
    segments.collect::<Vec<String>>().join(" ")
}

/// *T3: `OpenCodeProvider.ts:155-168`.*
fn infer_default_variant<'a>(provider_id: &str, variants: &[&'a str]) -> Option<&'a str> {
    if let [only] = variants {
        return Some(only);
    }
    let declared = |name: &str| variants.iter().copied().find(|variant| *variant == name);
    if provider_id == "anthropic" || provider_id.starts_with("google") {
        return declared("high");
    }
    if provider_id == "openai" || provider_id == "opencode" {
        return declared("medium").or_else(|| declared("high"));
    }
    None
}

fn primary_agents(agents: &[OpenCodeAgentRow]) -> Vec<&OpenCodeAgentRow> {
    let primary =
        |agent: &&OpenCodeAgentRow| agent.hidden != Some(true) && matches!(agent.mode, Some(OpenCodeAgentMode::Primary | OpenCodeAgentMode::All));
    agents.iter().filter(primary).collect()
}

fn infer_default_agent<'a>(agents: &[&'a OpenCodeAgentRow]) -> Option<&'a str> {
    agents.iter().find(|agent| agent.name == "build").or(agents.first()).map(|agent| agent.name.as_str())
}

/// Effort for OpenCode is the **`variant` field**, not a reasoning parameter: a select labelled "Reasoning" passed as `variant` on both
/// submit paths. **No `reasoningEffort`/`thinking` field is ever sent** (§4.5). A second select exposes the primary `agent` list.
fn open_code_capabilities_for_model(provider_id: &str, model: &OpenCodeModelRow, agents: &[OpenCodeAgentRow]) -> ModelCapabilities {
    let declared = model.variants.as_ref().filter(|variants| !variants.is_empty());
    // A model that advertises no variants still gets a Reasoning selector, so the composer behaves the same everywhere. `minimal` is
    // deliberately NOT in the synthesised set: it only exists where the model declares it.
    let variant_values: Vec<&str> = match declared {
        Some(variants) => variants.keys().map(String::as_str).collect(),
        None => vec!["low", "medium", "high", "xhigh"],
    };
    let default_variant = infer_default_variant(provider_id, &variant_values);
    let variant_options: Vec<_> = variant_values
        .iter()
        .map(|value| {
            let effort = declared.and_then(|variants| variants.get(*value)?.as_ref()?.reasoning.as_ref()?.effort.as_deref());
            ProviderOptionChoice {
                id: (*value).to_owned(),
                label: title_case_slug(value),
                description: effort.filter(|effort| effort != value).map(|effort| format!("Reasoning effort: {effort}")),
                is_default: (default_variant == Some(*value)).then_some(true),
                origin: rt::Origin::new(),
            }
        })
        .collect();

    let agents = primary_agents(agents);
    let default_agent = infer_default_agent(&agents);
    let agent_options: Vec<_> = agents
        .iter()
        .map(|agent| ProviderOptionChoice {
            id: agent.name.clone(),
            label: title_case_slug(&agent.name),
            description: agent.description.clone(),
            is_default: (default_agent == Some(agent.name.as_str())).then_some(true),
            origin: rt::Origin::new(),
        })
        .collect();

    let select = |id: &str, label: &str, options, current: Option<&str>| -> ProviderOptionDescriptor {
        SelectProviderOptionDescriptor {
            id: id.to_owned(),
            label: label.to_owned(),
            options,
            current_value: current.map(str::to_owned),
            ..Default::default()
        }
        .into()
    };
    let mut option_descriptors = vec![];
    if !variant_options.is_empty() {
        option_descriptors.push(select("variant", "Reasoning", variant_options, default_variant));
    }
    if !agent_options.is_empty() {
        option_descriptors.push(select("agent", "Agent", agent_options, default_agent));
    }
    ModelCapabilities { option_descriptors: Some(option_descriptors), origin: rt::Origin::new() }
}

/// `value?.trim()`, when anything is left of it.
fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str16::trim).filter(|value| !value.is_empty())
}

/// Providers not in `connected` are skipped: they cannot serve a turn.
fn flatten_open_code_models(inventory: &OpenCodeInventory, context_maximums: Option<&IndexMap<String, i64>>) -> Vec<ProviderModel> {
    let connected: HashSet<&str> = inventory.providers.connected.iter().map(String::as_str).collect();
    let mut models = vec![];
    for provider in &inventory.providers.all {
        if !connected.contains(provider.id.as_str()) {
            continue;
        }
        let default_model = inventory.providers.default.as_ref().and_then(|defaults| defaults.get(&provider.id));
        for model in provider.models.iter().flat_map(IndexMap::values).flatten() {
            let Some(id) = &model.id else { continue };
            let Some(name) = trimmed(model.name.as_deref()) else { continue };
            let slug = format!("{}/{id}", provider.id);
            // The same `limit.context` the meter divides by ([`model_context_limits`]): a handoff into the model is sized by it.
            let context_window = context_limit(model);
            models.push(ProviderModel {
                name: name.to_owned(),
                sub_provider: trimmed(provider.name.as_deref()).map(str::to_owned),
                is_default: (default_model == Some(id)).then_some(true),
                context_window,
                auto_compact: context_window.map(|context| ProviderModelAutoCompact {
                    key: slug.clone(),
                    max_tokens: Some(context_maximums.and_then(|maximums| maximums.get(&slug)).copied().unwrap_or(context)),
                    default_tokens: None,
                    origin: rt::Origin::new(),
                }),
                capabilities: Some(open_code_capabilities_for_model(&provider.id, model, &inventory.agents)),
                slug,
                ..Default::default()
            });
        }
    }
    sort::sort_by(&mut models, |left, right| intl::locale_compare(&left.name, &right.name));
    models
}

/// Commands whose `source` is `skill` are dropped: they reappear as skills and §4.6.7 removes the duplicate.
fn to_slash_commands(rows: &[OpenCodeCommandRow]) -> Vec<SlashCommand> {
    let mut commands = synthesised_commands();
    let mut names: HashSet<String> = commands.iter().map(|command| command.name.clone()).collect();
    for row in rows {
        let Some(name) = trimmed(Some(&row.name)) else { continue };
        if names.contains(name) || row.source.as_deref() == Some("skill") {
            continue;
        }
        names.insert(name.to_owned());
        let hint = row.hints.as_deref().unwrap_or_default().join(" ");
        commands.push(SlashCommand {
            name: name.to_owned(),
            description: trimmed(row.description.as_deref()).map(str::to_owned),
            input: trimmed(Some(&hint)).map(|hint| SlashCommandInput { hint: hint.to_owned(), origin: rt::Origin::new() }),
            origin: rt::Origin::new(),
        });
    }
    commands
}

fn to_skills(rows: &[OpenCodeSkillRow]) -> Vec<Skill> {
    let mut skills = vec![];
    for row in rows {
        let (Some(name), Some(path)) = (trimmed(row.name.as_deref()), trimmed(row.location.as_deref())) else { continue };
        let description = trimmed(row.description.as_deref()).map(str::to_owned);
        skills.push(Skill {
            name: name.to_owned(),
            path: path.to_owned(),
            enabled: true,
            short_description: description.clone(),
            description,
            ..Default::default()
        });
    }
    sort::sort_by(&mut skills, |left, right| intl::locale_compare(&left.name, &right.name));
    skills
}

fn infer_auth(inventory: &OpenCodeInventory) -> ProviderAuth {
    let count = inventory.providers.connected.len();
    let (status, label) =
        if count > 0 { (ProviderAuthStatus::Authenticated, Some(format!("{count} connected"))) } else { (ProviderAuthStatus::Unknown, None) };
    ProviderAuth { status, r#type: Some("opencode".into()), label, email: None, origin: rt::Origin::new() }
}

fn describe_inventory(inventory: &OpenCodeInventory) -> String {
    match inventory.providers.connected.len() {
        0 => "OpenCode is available, but it did not report any connected upstream providers.".to_owned(),
        count => format!("{count} upstream provider{} connected through OpenCode.", if count == 1 { "" } else { "s" }),
    }
}

/// [`unusable_snapshot`]'s input.
#[derive(Clone, Debug, Default)]
pub struct UnusableSnapshotInput<'a> {
    pub installed: bool,
    pub version: Option<&'a str>,
    pub checked_at: &'a str,
    /// By default, what is wrong with the version, or that the CLI is not installed.
    pub message: Option<String>,
    /// `Error` by default when it is installed, else `Unknown`.
    pub status: Option<ProviderSnapshotStatus>,
}

/// The snapshot for a CLI that is present but below the §4.1 minimum, or one that could not be probed at all. **Version gates refuse
/// rather than degrade** (§10): the required version is in the message.
pub fn unusable_snapshot(input: UnusableSnapshotInput<'_>) -> ProviderSnapshot {
    let UnusableSnapshotInput { installed, version, checked_at, message, status } = input;
    ProviderSnapshot {
        id: AgentAdapterId::Opencode,
        ref_ids: OPENCODE_REF_IDS.iter().map(|id| (*id).to_owned()).collect(),
        installed,
        version: version.map(str::to_owned),
        status: status.unwrap_or(if installed { ProviderSnapshotStatus::Error } else { ProviderSnapshotStatus::Unknown }),
        message: Some(message.unwrap_or_else(|| {
            if installed {
                too_old_message(version)
            } else {
                format!("OpenCode is not installed. Orquester requires v{MINIMUM_OPENCODE_VERSION} or newer.")
            }
        })),
        auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
        checked_at: checked_at.to_owned(),
        models: vec![],
        slash_commands: synthesised_commands(),
        command_catalog_note: None,
        skills: vec![],
        workspace_snapshots: None,
        usage_limits: None,
        version_advisory: None,
        capabilities: OPENCODE_CAPABILITIES,
        origin: rt::Origin::new(),
    }
}

/// The §3.2 PENDING snapshot: what `GET /providers` answers for OpenCode before any probe has run in this host process. Synchronous, no
/// I/O.
///
/// *T3: `apps/server/src/provider/makeManagedServerProvider.ts:69-73`: `initialSnapshot(settings)`, seeded at construction before any
/// probe.*
///
/// **`models` is empty by construction.** OpenCode's catalog is `GET /provider` on a running `opencode serve`, entirely dependent on
/// which providers the user has connected: there is nothing honest to bundle. The window is closed by the correlated disk cache and the
/// forced boot probe; this seed exists so the provider is **present** in `GET /providers`, a row that says "not checked yet" rather than
/// a provider the client believes does not exist.
pub fn pending_snapshot(checked_at: &str) -> ProviderSnapshot {
    unusable_snapshot(UnusableSnapshotInput {
        installed: false,
        version: None,
        checked_at,
        message: Some(pending_status_message("OpenCode")),
        // Never `Error`: an unlooked-at provider must not raise the client's "sign in again" toast (`adapters/pending.rs`).
        status: Some(ProviderSnapshotStatus::Unknown),
    })
}

/// [`build_snapshot`]'s input.
#[derive(Clone, Debug)]
pub struct BuildSnapshotInput<'a> {
    pub version: &'a str,
    pub checked_at: &'a str,
    pub inventory: &'a OpenCodeInventory,
    /// `OpenCodeServerHandle.contextMaximums` of the server the inventory was read from: a model's real window, by slug.
    pub context_maximums: Option<&'a IndexMap<String, i64>>,
    /// Left out of the snapshot when absent or empty.
    pub workspace_snapshots: Option<Vec<WorkspaceSnapshot>>,
}

impl<'a> BuildSnapshotInput<'a> {
    /// `{ version, checkedAt, inventory }`.
    pub const fn new(version: &'a str, checked_at: &'a str, inventory: &'a OpenCodeInventory) -> Self {
        Self { version, checked_at, inventory, context_maximums: None, workspace_snapshots: None }
    }
}

/// The snapshot of a probed, usable CLI: `Ready` with at least one connected provider, else `Degraded`.
pub fn build_snapshot(input: BuildSnapshotInput<'_>) -> ProviderSnapshot {
    let BuildSnapshotInput { version, checked_at, inventory, context_maximums, workspace_snapshots } = input;
    ProviderSnapshot {
        id: AgentAdapterId::Opencode,
        ref_ids: OPENCODE_REF_IDS.iter().map(|id| (*id).to_owned()).collect(),
        installed: true,
        version: Some(version.to_owned()),
        status: if inventory.providers.connected.is_empty() { ProviderSnapshotStatus::Degraded } else { ProviderSnapshotStatus::Ready },
        message: Some(describe_inventory(inventory)),
        auth: infer_auth(inventory),
        checked_at: checked_at.to_owned(),
        models: flatten_open_code_models(inventory, context_maximums),
        slash_commands: to_slash_commands(&inventory.commands),
        command_catalog_note: None,
        skills: to_skills(&inventory.skills),
        workspace_snapshots: workspace_snapshots.filter(|snapshots| !snapshots.is_empty()),
        usage_limits: None,
        version_advisory: None,
        capabilities: OPENCODE_CAPABILITIES,
        origin: rt::Origin::new(),
    }
}

/// §4.6.4: a probe that comes back **empty never blanks** a non-empty cached list. Applied to both arrays, for the machine snapshot and
/// every workspace overlay.
pub fn keep_non_empty<T: Clone>(next: &[T], previous: Option<&[T]>) -> Vec<T> {
    match previous {
        Some(previous) if next.is_empty() => previous.to_vec(),
        _ => next.to_vec(),
    }
}

/// At most 16 cwds are retained per provider, oldest evicted (§4.6.4).
pub const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The newest [`MAX_WORKSPACE_SNAPSHOTS`] overlays, oldest first; the others leave `snapshots`. The map's order is the age, so a caller
/// that refreshes a cwd removes its entry with `shift_remove` before it inserts the new one.
pub fn retain_workspace_snapshots(snapshots: &mut IndexMap<String, WorkspaceSnapshot>) -> Vec<WorkspaceSnapshot> {
    snapshots.drain(..snapshots.len().saturating_sub(MAX_WORKSPACE_SNAPSHOTS));
    snapshots.values().cloned().collect()
}

#[cfg(test)]
#[path = "snapshot_test.rs"]
mod snapshot_test;
