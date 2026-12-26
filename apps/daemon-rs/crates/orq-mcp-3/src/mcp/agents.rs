//! Port of apps/daemon/src/mcp/agents.ts
use indexmap::IndexMap;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterGoalSupport, AgentAdapterId, BooleanProviderOptionDescriptor, ModelCapabilities, ModelSelection, PickerModelView, PickerSnapshot, ProviderModel,
    ProviderOptionChoice, ProviderOptionDescriptor, ProviderOptionSelection, ProviderOptionSelectionValue, ProviderOptionType, ProviderPickerViewOptions,
    ProviderSnapshotStatus, RUNTIME_MODES, RuntimeMode, SelectProviderOptionDescriptor, agent_chat_routes, default_runtime_mode_for, parse_goal_support,
    provider_picker_view,
};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod};
use orq_mcp_1::mcp::errors::ToolError;
use orq_mcp_1::mcp::result::{MAX_ECHO_CHARS, clip_text, result_bytes};
use rt::Result;
use rt::json::{self, record};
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
        // Never listed: the registry has no such adapter.
        AgentAdapterId::Unknown(_) => "",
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
    let flag = |key: &str| is_true(caps.and_then(|caps| caps.get(key)));
    AgentSupports {
        plan_mode: flag("showPlanModeToggle"),
        rollback: flag("supportsConversationRollback"),
        compaction: record(caps.and_then(|caps| caps.get("compaction"))).is_some(),
        background_tasks: flag("supportsBackgroundTasks"),
        task_stop: flag("supportsTaskStop"),
        goals: caps.and_then(|caps| caps.get("goals")).and_then(parse_goal_support),
    }
}

/// `value === true`.
fn is_true(value: Option<&Value>) -> bool {
    value == Some(&Value::Bool(true))
}

/// The string at `key`.
fn text(row: &Map<String, Value>, key: &str) -> Option<String> {
    row.get(key)?.as_str().map(str::to_owned)
}
/// The non-empty string at `key`.
fn non_empty(row: &Map<String, Value>, key: &str) -> Option<String> {
    text(row, key).filter(|text| !text.is_empty())
}
/// The array at `key`, else none of it.
fn list<'a>(row: Option<&'a Map<String, Value>>, key: &str) -> &'a [Value] {
    row.and_then(|row| row.get(key)).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// One option descriptor of a provider row, re-built from checked fields; `None` for one nobody could set: no id or label, or a select
/// with no choice (no adapter emits one). An older host's row can mistype anything.
fn clean_descriptor(d: &Value) -> Option<ProviderOptionDescriptor> {
    let d = d.as_object()?;
    let (id, label) = (non_empty(d, "id")?, text(d, "label")?);
    let description = non_empty(d, "description");
    match d.get("type")?.as_str()? {
        "boolean" => {
            let current_value = d.get("currentValue").and_then(Value::as_bool);
            Some(BooleanProviderOptionDescriptor { id, label, description, current_value, ..Default::default() }.into())
        }
        "select" => {
            let choice = |c: &Value| {
                let c = c.as_object()?;
                Some(ProviderOptionChoice {
                    id: non_empty(c, "id")?,
                    label: text(c, "label")?,
                    description: non_empty(c, "description"),
                    is_default: is_true(c.get("isDefault")).then_some(true),
                    origin: rt::Origin::new(),
                })
            };
            let options: Vec<ProviderOptionChoice> = list(Some(d), "options").iter().filter_map(choice).collect();
            if options.is_empty() {
                return None;
            }
            let current_value = non_empty(d, "currentValue").filter(|current| options.iter().any(|c| c.id == *current));
            Some(SelectProviderOptionDescriptor { id, label, description, options, current_value, ..Default::default() }.into())
        }
        _ => None,
    }
}

/// A provider model re-built from checked fields (its descriptors through [`clean_descriptor`]); `None` without a slug or a name.
fn clean_model(m: &Value) -> Option<ProviderModel> {
    let m = m.as_object()?;
    let window = m.get("contextWindow").and_then(json::num).filter(|window| window.is_finite() && *window > 0.0);
    Some(ProviderModel {
        slug: non_empty(m, "slug")?,
        name: text(m, "name")?,
        short_name: non_empty(m, "shortName"),
        sub_provider: non_empty(m, "subProvider"),
        is_default: is_true(m.get("isDefault")).then_some(true),
        is_legacy: is_true(m.get("isLegacy")).then_some(true),
        context_window: window.map(|window| window.floor() as i64),
        capabilities: Some(ModelCapabilities {
            option_descriptors: Some(list(record(m.get("capabilities")), "optionDescriptors").iter().filter_map(clean_descriptor).collect()),
            origin: rt::Origin::new(),
        }),
        auto_compact: None,
        origin: rt::Origin::new(),
    })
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
    let status = row.and_then(|row| ProviderSnapshotStatus::from_name(&row.status)).unwrap_or(ProviderSnapshotStatus::Unknown);
    let snapshot = PickerSnapshot { status, models: row.map_or(&[], |row| &row.models) };
    let view = provider_picker_view(snapshot, ProviderPickerViewOptions { include_legacy });
    let model = |PickerModelView { slug, name, short_name, sub_provider, hint, is_default, is_legacy, context_window, options }| AgentModelView {
        // The chip label is listed only where it differs from the name (most catalogues: never): a big catalogue's rows stay as small as
        // before the picker view.
        short_name: Some(short_name).filter(|short_name| *short_name != name),
        slug,
        name,
        sub_provider,
        hint,
        is_default,
        is_legacy,
        context_window,
        options: options
            .into_iter()
            .map(|o| AgentModelOptionView { id: o.id, label: o.label, r#type: o.r#type, description: o.description, values: o.values, default: o.default })
            .collect(),
    };
    PickerModels {
        models: view.models.into_iter().map(model).collect(),
        default_model: view.default_model,
        catalogue_loading: view.catalogue_loading,
    }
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
    let mut rows = IndexMap::new();
    for p in list(body.as_object(), "providers").iter().filter_map(Value::as_object) {
        let Some(id) = non_empty(p, "id") else { continue };
        let auth = record(p.get("auth"));
        let auth_text = |key: &str| non_empty(auth?, key);
        rows.insert(
            id,
            ProviderRow {
                installed: is_true(p.get("installed")),
                version: non_empty(p, "version"),
                status: non_empty(p, "status").unwrap_or_else(|| "unknown".into()),
                message: non_empty(p, "message"),
                auth: AgentAuthView {
                    status: auth_text("status").unwrap_or_else(|| "unknown".into()),
                    label: auth_text("label"),
                    email: auth_text("email"),
                },
                models: list(Some(p), "models").iter().filter_map(clean_model).collect(),
                capabilities: record(p.get("capabilities")).cloned(),
            },
        );
    }
    rows
}

/// [`load_agents`]' options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadAgentsOptions {
    pub include_legacy_models: bool,
}

/// Every chat-capable registry entry with its provider's catalogue and its accounts. An unreadable registry is an INTERNAL
/// `ToolError`; unreadable providers or accounts read as none.
pub async fn load_agents(api: &dyn DaemonApi, opts: LoadAgentsOptions) -> Result<Vec<AgentView>> {
    let registry = api.request(DaemonMethod::Get, "/api/registry", Default::default()).await?;
    if registry.status >= 400 {
        return Err(ToolError::new("INTERNAL", "Could not read the agent registry.").into());
    }
    let providers = api.request(DaemonMethod::Get, agent_chat_routes::PROVIDERS, Default::default()).await?;
    let providers = if providers.status < 400 { provider_rows(&providers.body) } else { IndexMap::new() };
    let accounts = api.request(DaemonMethod::Get, "/api/agent-accounts", Default::default()).await?;
    let accounts = if accounts.status < 400 { accounts.body } else { Value::Null };
    let view = |entry: &Value| {
        let entry = entry.as_object()?;
        let adapter = AgentAdapterId::from_name(record(entry.get("chat"))?.get("adapter")?.as_str()?)?;
        let id = text(entry, "id")?;
        let snapshot = providers.get(adapter.as_str());
        // An entry draws its managed accounts from its own id's family (claude, codex, grok); OpenCode has none.
        let family: Vec<AgentAccountView> = list(accounts.as_object(), "accounts")
            .iter()
            .filter_map(Value::as_object)
            .filter(|a| a.get("agent").and_then(Value::as_str) == Some(&id))
            .map(|a| AgentAccountView {
                id: text(a, "id").unwrap_or_default(),
                label: text(a, "label").unwrap_or_default(),
                email: text(a, "email"),
                plan: text(a, "plan"),
                needs_reauth: is_true(a.get("needsReauth")),
                is_default: false,
            })
            .collect();
        let default_account_id = json::get_str(&accounts, &["defaults", &id])
            .filter(|default| family.iter().any(|a| a.id == *default))
            .unwrap_or("system")
            .to_owned();
        let system = AgentAccountView { id: "system".into(), label: "System".into(), ..Default::default() };
        // The picker's own view: its default (`resolve_launch_model`) is judged over the whole catalogue, legacy included.
        let PickerModels { models, default_model, catalogue_loading } = picker_models(snapshot, opts.include_legacy_models);
        let caps = snapshot.and_then(|snapshot| snapshot.capabilities.as_ref());
        Some(AgentView {
            name: text(entry, "name").unwrap_or_default(),
            adapter,
            enabled: is_true(entry.get("enabled")),
            installed: snapshot.is_some_and(|snapshot| snapshot.installed),
            version: text(entry, "version").or_else(|| snapshot?.version.clone()),
            status: snapshot.map_or_else(|| "unknown".into(), |snapshot| snapshot.status.clone()),
            auth: snapshot.map_or_else(|| AgentAuthView { status: "unknown".into(), ..Default::default() }, |snapshot| snapshot.auth.clone()),
            models,
            default_model,
            catalogue_loading,
            effort_option_id: effort_option_id(adapter).into(),
            runtime_modes: Cow::Borrowed(RUNTIME_MODES),
            default_runtime_mode: default_runtime_mode_for(&id),
            supports: AgentViewSupports { supports: supports_from(caps), context_window: is_true(caps.and_then(|caps| caps.get("reportsContextWindow"))) },
            accounts: [system].into_iter().chain(family).map(|a| AgentAccountView { is_default: a.id == default_account_id, ..a }).collect(),
            default_account_id,
            message: snapshot.and_then(|snapshot| snapshot.message.clone()),
            id,
        })
    };
    Ok(list(registry.body.as_object(), "agents").iter().filter_map(view).collect())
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
    let commas = |count: usize| count.saturating_sub(1) as i64;
    let mut plans: Vec<AgentPlan> = agents.iter().map(AgentPlan::new).collect();
    let empty = result_bytes(&Map::from_iter([("agents".to_owned(), Value::Array(Vec::new()))]));
    let mut total = empty + commas(plans.len()) + plans.iter().map(|p| p.header + p.catalogue() + commas(p.models.len())).sum::<i64>();
    if total > budget {
        // (a) Options, largest catalogue first, each from its end.
        for at in largest_first(&plans) {
            for m in plans[at].models.iter_mut().rev().filter(|m| !m.spared && m.has_options) {
                if total <= budget {
                    break;
                }
                total -= m.whole - m.bare;
                (m.form, m.size) = (ModelForm::Bare, m.bare);
            }
        }
    }
    if total > budget {
        // (b) Whole models, the same way. The spared model always stays, so a dropped one always takes a comma with it.
        for at in largest_first(&plans) {
            let p = &mut plans[at];
            let truncated_header = p.truncated_header();
            for m in p.models.iter_mut().rev().filter(|m| !m.spared) {
                if total <= budget {
                    break;
                }
                if !p.truncated {
                    p.truncated = true;
                    total += truncated_header - p.header;
                }
                total -= m.size + 1;
                (m.form, m.size) = (ModelForm::Dropped, 0);
            }
        }
    }
    plans.into_iter().map(AgentPlan::listed).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelForm {
    Whole,
    Bare,
    Dropped,
}

/// One model of an [`AgentPlan`]: its bytes in both forms, the form it takes and its bytes in that form (0 once dropped).
struct ModelPlan {
    model: Value,
    whole: i64,
    bare: i64,
    spared: bool,
    has_options: bool,
    form: ModelForm,
    size: i64,
}

/// An agent being fitted: the object with no `models`, its bytes, and each of its models.
struct AgentPlan {
    agent: Map<String, Value>,
    header: i64,
    models: Vec<ModelPlan>,
    truncated: bool,
}

/// The model without its options, marked `optionsOmitted`.
fn without_options(model: &Value) -> Value {
    let mut model = model.as_object().cloned().unwrap_or_default();
    json::delete(&mut model, "options");
    model.insert("optionsOmitted".into(), true.into());
    model.into()
}

impl AgentPlan {
    fn new<A: Serialize>(agent: &A) -> Self {
        let mut agent = match json::to_value(agent) {
            Value::Object(agent) => agent,
            _ => Map::new(),
        };
        // Replaced in place: `models` keeps its position among the keys.
        let models = match agent.insert("models".into(), Value::Array(Vec::new())) {
            Some(Value::Array(models)) => models,
            _ => Vec::new(),
        };
        let is_default = |m: &Value| m.get("isDefault").is_some_and(json::truthy);
        let flagged = models.iter().any(is_default);
        let plan = |(i, model): (usize, Value)| {
            let whole = result_bytes(&model);
            ModelPlan {
                whole,
                bare: result_bytes(&without_options(&model)),
                spared: if flagged { is_default(&model) } else { i == 0 },
                has_options: json::get_array(&model, &["options"]).is_some_and(|options| !options.is_empty()),
                form: ModelForm::Whole,
                size: whole,
                model,
            }
        };
        Self { header: result_bytes(&agent), agent, models: models.into_iter().enumerate().map(plan).collect(), truncated: false }
    }

    fn catalogue(&self) -> i64 {
        self.models.iter().map(|m| m.size).sum()
    }

    /// The header with the two marks of a truncated catalogue.
    fn marked(&self) -> Map<String, Value> {
        let mut agent = self.agent.clone();
        agent.insert("modelsTruncated".into(), true.into());
        agent.insert("modelCount".into(), self.models.len().into());
        agent
    }

    fn truncated_header(&self) -> i64 {
        result_bytes(&self.marked())
    }

    fn listed(self) -> ListedAgentView {
        let mut agent = if self.truncated { self.marked() } else { self.agent };
        let models = self.models.into_iter().filter_map(|m| match m.form {
            ModelForm::Whole => Some(m.model),
            ModelForm::Bare => Some(without_options(&m.model)),
            ModelForm::Dropped => None,
        });
        agent.insert("models".into(), models.collect());
        agent
    }
}

/// The plans' indexes, the largest catalogue first.
fn largest_first(plans: &[AgentPlan]) -> Vec<usize> {
    let bytes: Vec<i64> = plans.iter().map(AgentPlan::catalogue).collect();
    let mut order: Vec<usize> = (0..plans.len()).collect();
    order.sort_by_key(|at| std::cmp::Reverse(bytes[*at]));
    order
}

/// Valid values as every refusal lists them: up to 40, then "…"; "none" when there are none.
pub fn name_list<S: AsRef<str>>(names: &[S]) -> String {
    if names.is_empty() {
        return "none".into();
    }
    let listed: Vec<&str> = names.iter().take(40).map(AsRef::as_ref).collect();
    format!("{}{}", listed.join(", "), if names.len() > 40 { ", …" } else { "" })
}

/// `INVALID_ARGUMENT` with this message.
fn invalid(message: String) -> rt::Error {
    ToolError::new("INVALID_ARGUMENT", message).into()
}

/// The ids of a list, as a refusal joins them.
fn joined<T>(items: &[T], id: impl Fn(&T) -> &str) -> String {
    items.iter().map(id).collect::<Vec<_>>().join(", ")
}

/// The agent `ref_id`; INVALID_ARGUMENT naming the valid ones when unknown.
pub fn find_agent<'a>(agents: &'a [AgentView], ref_id: &str) -> Result<&'a AgentView> {
    agents.iter().find(|a| a.id == ref_id).ok_or_else(|| {
        let valid: Vec<&str> = agents.iter().map(|a| a.id.as_str()).collect();
        invalid(format!("Unknown agent \"{ref_id}\". Valid agents: {}.", name_list(&valid)))
    })
}

/// The refusal of a model an agent's catalogue does not list, as every tool words it: the caller's slug, capped, and the valid ones.
fn unknown_model(agent: &AgentView, slug: &str) -> rt::Error {
    let valid: Vec<&str> = agent.models.iter().map(|m| m.slug.as_str()).collect();
    invalid(format!("Unknown model \"{}\" for {}. Valid models: {}.", clip_text(slug, MAX_ECHO_CHARS), agent.id, name_list(&valid)))
}

/// The agent's model `slug` (list_agents {agent, model}); refused when unknown, and while the catalogue is still being probed.
pub fn find_model<'a>(agent: &'a AgentView, slug: &str) -> Result<&'a AgentModelView> {
    match agent.models.iter().find(|m| m.slug == slug) {
        Some(model) => Ok(model),
        None if agent.models.is_empty() => Err(invalid(format!("Still loading {}'s models — retry in a moment.", agent.id))),
        None => Err(unknown_model(agent, slug)),
    }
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
    // An empty model is "none" (the daemon's spelling of "the provider's own default"), so it never wins. The launch default is the
    // picker's (`resolve_launch_model`): what list_agents reports as `defaultModel`.
    let launch_default = agent.default_model.as_deref().filter(|slug| agent.models.iter().any(|m| m.slug == *slug));
    let flagged = agent.models.iter().find(|m| m.is_default).map(|m| m.slug.as_str());
    let first = agent.models.first().map(|m| m.slug.as_str());
    let candidates = [input.model, input.current.map(|current| current.model.as_str()), launch_default, flagged, first];
    let Some(model) = candidates.into_iter().flatten().find(|slug| !slug.is_empty()) else {
        return Err(invalid(format!("Still loading {}'s models — retry in a moment (list_agents).", agent.id)));
    };
    let model_view = agent.models.iter().find(|m| m.slug == model);
    if !agent.models.is_empty() && model_view.is_none() {
        return Err(unknown_model(agent, model));
    }
    let descriptors: &[AgentModelOptionView] = model_view.map_or(&[], |m| &m.options);
    // A listed model without option descriptors takes none: the GUI offers it no chips (Claude's haiku). Only a catalogue still being
    // probed passes options through unchecked, for the host to judge.
    if model_view.is_some() && descriptors.is_empty() && input.options.is_some_and(|options| !options.is_empty()) {
        return Err(invalid(format!("{model} takes no options.")));
    }
    let descriptor = |id: &str| descriptors.iter().find(|d| d.id == id);
    let values = |d: &AgentModelOptionView| d.values.clone().unwrap_or_default();
    let mut merged: IndexMap<String, ProviderOptionSelectionValue> = IndexMap::new();
    for o in input.current.and_then(|current| current.options.as_ref()).into_iter().flatten() {
        // Same model: everything survives. New model: only an option it advertises, with a value it accepts.
        let accepted = descriptor(&o.id).is_some_and(|d| match d.r#type {
            ProviderOptionType::Boolean => o.value.as_bool().is_some(),
            ProviderOptionType::Select => values(d).iter().any(|v| Some(v.id.as_str()) == o.value.as_str()),
        });
        if accepted || input.current.is_some_and(|current| current.model == model) {
            merged.insert(o.id.clone(), o.value.clone());
        }
    }
    for (raw_id, raw_value) in input.options.into_iter().flatten() {
        let id = if raw_id == "effort" && descriptor("effort").is_none() { &agent.effort_option_id } else { raw_id };
        let Some(d) = descriptor(id) else {
            if !descriptors.is_empty() {
                let valid = joined(descriptors, |d| &d.id);
                return Err(invalid(format!("Unknown option \"{raw_id}\" for model {model}. Valid options: {valid}.")));
            }
            merged.insert(id.clone(), raw_value.clone()); // nothing to check against: only a catalogue still being probed
            continue;
        };
        if d.r#type == ProviderOptionType::Boolean {
            if raw_value.as_bool().is_none() {
                return Err(invalid(format!("Option \"{raw_id}\" takes a boolean.")));
            }
            merged.insert(id.clone(), raw_value.clone());
            continue;
        }
        let wanted = match raw_value {
            ProviderOptionSelectionValue::String(value) => value.clone(),
            ProviderOptionSelectionValue::Boolean(value) => value.to_string(),
        };
        let choices = values(d);
        let by_label = || choices.iter().find(|v| v.label.to_lowercase() == wanted.to_lowercase());
        let Some(choice) = choices.iter().find(|v| v.id == wanted).or_else(by_label) else {
            return Err(invalid(format!("Option \"{raw_id}\" must be one of: {}.", joined(&choices, |v| &v.id))));
        };
        merged.insert(id.clone(), choice.id.clone().into());
    }
    let options = merged.into_iter().map(|(id, value)| ProviderOptionSelection { id, value, origin: rt::Origin::new() }).collect();
    Ok(ResolvedSelection { model: model.into(), options })
}

/// The account id when the agent can use it (`system` always); `None` for none asked, INVALID_ARGUMENT otherwise.
pub fn validate_account_id(agent: &AgentView, account_id: Option<&str>) -> Result<Option<String>> {
    let Some(account_id) = account_id else { return Ok(None) };
    if account_id == "system" || agent.accounts.iter().any(|a| a.id == account_id) {
        return Ok(Some(account_id.into()));
    }
    let valid = joined(&agent.accounts, |a| &a.id);
    Err(invalid(format!("Account \"{account_id}\" is not usable with {}. Valid: {valid}.", agent.id)))
}

#[cfg(test)]
#[path = "agents_test.rs"]
mod agents_test;
