//! Port of apps/daemon/src/mcp/agents.ts
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterGoalSupport, AgentAdapterId, ModelSelection, ProviderModel, ProviderOptionChoice, ProviderOptionSelection, ProviderOptionSelectionValue,
    ProviderOptionType, RuntimeMode,
};
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use rt::Result;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// The option id that carries an adapter's effort.
const fn effort_option_id(adapter: AgentAdapterId) -> &'static str {
    match adapter {
        AgentAdapterId::Claude | AgentAdapterId::Codex => "effort",
        AgentAdapterId::Opencode => "variant",
        AgentAdapterId::Grok => "reasoningEffort",
        AgentAdapterId::Antigravity => "thought_level",
    }
}

/// One model option as the composer picker shows it; `default` is the value a launch naming no options gets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelOptionView {
    pub id: String,
    pub label: String,
    pub r#type: ProviderOptionType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<ProviderOptionChoice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ProviderOptionSelectionValue>,
}

/// One model as the composer picker shows it (`provider_picker_view`). The fields are in the order the listing writes them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentModelView {
    pub slug: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    /// The picker row's hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The model a launch naming none gets: exactly one per catalogue, never a legacy one while another exists.
    pub is_default: bool,
    /// `Some(true)` or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_legacy: Option<bool>,
    /// Its window in tokens, where the catalogue states one.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    pub options: Vec<AgentModelOptionView>,
    /// The chip label, listed only when it differs from `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
}

/// One account an agent can launch with; the first is always `system`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountView {
    pub id: String,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub needs_reauth: bool,
    pub is_default: bool,
}

/// What an agent supports, as list_agents and get_session both report it ([`supports_from`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSupports {
    pub plan_mode: bool,
    pub rollback: bool,
    pub compaction: bool,
    pub background_tasks: bool,
    pub task_stop: bool,
    pub goals: Option<AdapterGoalSupport>,
}

/// `AgentSupports & { contextWindow }`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentViewSupports {
    #[serde(flatten)]
    pub supports: AgentSupports,
    pub context_window: bool,
}

impl std::ops::Deref for AgentViewSupports {
    type Target = AgentSupports;
    fn deref(&self) -> &AgentSupports {
        &self.supports
    }
}

/// A provider's login as its row says it, unchecked: `status` is any non-empty text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuthView {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

/// One chat-capable agent. The fields are in the order [`load_agents`] writes them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentView {
    pub id: String,
    pub name: String,
    pub adapter: AgentAdapterId,
    /// The registry's: false when the agent's CLI was not found on this host.
    pub enabled: bool,
    pub installed: bool,
    pub version: Option<String>,
    pub status: String,
    pub auth: AgentAuthView,
    pub models: Vec<AgentModelView>,
    /// What a launch naming no model gets (`resolve_launch_model`, the picker's default); `None` with no models.
    #[serde(default)]
    pub default_model: Option<String>,
    /// A ready-or-unknown provider lists no model yet.
    #[serde(default)]
    pub catalogue_loading: bool,
    pub effort_option_id: String,
    pub runtime_modes: Cow<'static, [RuntimeMode]>,
    pub default_runtime_mode: RuntimeMode,
    pub supports: AgentViewSupports,
    pub accounts: Vec<AgentAccountView>,
    pub default_account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The capability flags list_agents and get_session both report. No snapshot, or an absent flag, reads false, and so does a
/// mistyped one (an older host's row): a flag counts only when it is really `true`. Hence the raw object ([`ProviderRow::capabilities`]),
/// not `AdapterCapabilities`. `goals` is read the same way (`parse_goal_support`): a block that does not read is `None`.
pub fn supports_from(caps: Option<&Map<String, Value>>) -> AgentSupports {
    todo!()
}

/// [`picker_models`]' answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PickerModels {
    pub models: Vec<AgentModelView>,
    pub default_model: Option<String>,
    pub catalogue_loading: bool,
}

/// The composer picker's view of one provider's catalogue (`provider_picker_view`, the one source the GUI's model chip reads):
/// models in catalogue order (legacy ones only with `include_legacy`, marked), chip labels, hints, the launch default and each
/// option's default value. An unknown `row.status` reads as `unknown`.
pub fn picker_models(row: Option<&ProviderRow>, include_legacy: bool) -> PickerModels {
    todo!()
}

/// What [`load_agents`] reads of a provider snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProviderRow {
    pub installed: bool,
    pub version: Option<String>,
    pub status: String,
    pub message: Option<String>,
    pub auth: AgentAuthView,
    pub models: Vec<ProviderModel>,
    /// As the row carries it, unchecked: read it through [`supports_from`], or a flag as `=== true`.
    pub capabilities: Option<Map<String, Value>>,
}

/// The provider rows of a `GET /api/agent/providers` body, keyed by adapter id. An older host (or a cache it hydrated) can miss or
/// mistype a field: each is checked, one that fails reads as absent or unknown, and a row without an id is skipped, so a catalogue
/// read never fails on a degraded row. Both readers of that body go through it: [`load_agents`] and `build_view_context` (views).
pub fn provider_rows(body: &Value) -> IndexMap<String, ProviderRow> {
    todo!()
}

/// [`load_agents`]' options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadAgentsOptions {
    pub include_legacy_models: bool,
}

/// Every chat-capable registry entry with its provider's catalogue and its accounts. An unreadable registry is an INTERNAL
/// `ToolError`; unreadable providers or accounts read as none.
pub async fn load_agents(api: &dyn DaemonApi, opts: LoadAgentsOptions) -> Result<Vec<AgentView>> {
    todo!()
}

/// An agent as list_agents lists it: the object it was shaped as, its `models` whole or, shed to fit, without `options` and marked
/// `optionsOmitted: true`; when models were left out, `modelsTruncated: true` and the catalogue's `modelCount` come last.
pub type ListedAgentView = Map<String, Value>;

/// The agents within `budget` bytes of `{agents}` JSON: list_agents' result, as `ok()` measures it. `A` is an [`AgentView`], or the
/// object a caller's view shaped one into; only its `models` (`isDefault`, `options`) are read.
///
/// Every agent is listed, its header (everything but `models`) whole. Its default model stays whole too: the flagged one (OpenCode
/// can flag two: both), else the first. Over budget, the rest is shed in two passes, each walking the catalogues largest first (by
/// bytes) and each catalogue from its END, so the oldest-listed models go last: (a) the options of every other model, which is then
/// marked `optionsOmitted` (a model with no options has nothing to shed and is never marked); (b) only once no catalogue has any
/// options left to shed, whole models, the agent then carrying `modelsTruncated` and `modelCount`. Each stops the moment the result
/// fits. Pure, and linear: every model is measured once in each of its two forms. Never applied by [`load_agents`]: create_session
/// and update_session always read the whole catalogue.
pub fn fit_agent_views<A: Serialize>(agents: &[A], budget: i64) -> Vec<ListedAgentView> {
    todo!()
}

/// Valid values as every refusal lists them: up to 40, then "…"; "none" when there are none.
pub fn name_list<S: AsRef<str>>(names: &[S]) -> String {
    todo!()
}

/// The agent `ref_id`; INVALID_ARGUMENT naming the valid ones when unknown.
pub fn find_agent<'a>(agents: &'a [AgentView], ref_id: &str) -> Result<&'a AgentView> {
    todo!()
}

/// The agent's model `slug` (list_agents {agent, model}); refused when unknown, and while the catalogue is still being probed.
pub fn find_model<'a>(agent: &'a AgentView, slug: &str) -> Result<&'a AgentModelView> {
    todo!()
}

/// What a launch or an update runs with.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSelection {
    pub model: String,
    pub options: Vec<ProviderOptionSelection>,
}

/// [`resolve_model_selection`]'s input.
#[derive(Clone, Copy, Debug, Default)]
pub struct ModelSelectionInput<'a> {
    /// An empty one is "none".
    pub model: Option<&'a str>,
    /// By option id; `effort` also names the agent's own effort option.
    pub options: Option<&'a IndexMap<String, ProviderOptionSelectionValue>>,
    /// The selection it changes, if any.
    pub current: Option<&'a ModelSelection>,
}

/// The model and options asked for, checked against the agent's catalogue and merged over the current ones; INVALID_ARGUMENT for
/// anything the catalogue does not take. Options pass unchecked only while the catalogue is still being probed.
pub fn resolve_model_selection(agent: &AgentView, input: ModelSelectionInput<'_>) -> Result<ResolvedSelection> {
    todo!()
}

/// The account id when the agent can use it (`system` always); `None` for none asked, INVALID_ARGUMENT otherwise.
pub fn validate_account_id(agent: &AgentView, account_id: Option<&str>) -> Result<Option<String>> {
    todo!()
}
