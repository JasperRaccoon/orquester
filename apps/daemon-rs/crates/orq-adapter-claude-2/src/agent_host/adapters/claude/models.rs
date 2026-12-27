//! Port of apps/daemon/src/agent-host/adapters/claude/models.ts
//!
//! Model catalog and option descriptors from the installed CLI's free `supportedModels()` probe (fixtures/claude README observation 15).
//! The CLI supplies model availability and capabilities; static aliases are used when no live catalog is available. The version gate
//! applies to the CLI.
use claude_sdk::EffortLevel;
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    BooleanProviderOptionDescriptor, ModelCapabilities, ModelSelection, ProviderModel, ProviderModelAutoCompact, ProviderOptionChoice,
    ProviderOptionDescriptor, ProviderOptionSelectionValue, SelectProviderOptionDescriptor,
};
use rt::json::Value;
use rt::{num, str16};
use std::cmp::Ordering;
use std::sync::LazyLock;

/// The CLI version this adapter was validated against, and the floor it refuses below (§3.2, §10 "version gates refuse rather than
/// degrade").
///
/// 2.1.121 is the release in which `AskUserQuestion` answers are looked up by **question text** (§4.5). Below it the reply shape this
/// adapter sends is silently ignored, which is the difference between a question the user can answer and a turn that hangs, so it is
/// refused with the required version rather than started.
pub const MINIMUM_CLAUDE_CLI_VERSION: &str = "2.1.121";

/// The version in what `claude --version` prints: `2.1.210 (Claude Code)`.
pub fn parse_claude_version(output: &str) -> Option<String> {
    rt::re!(r"(\d+)\.(\d+)\.(\d+)(?:[-+][0-9A-Za-z.-]+)?").exec(output).map(|found| found.text().to_owned())
}

/// Compare two dotted versions numerically. Unparsable segments count as 0, which is deliberate: a version that cannot be read must fail a
/// minimum rather than pass it (§10).
fn compare_versions(left: &str, right: &str) -> Ordering {
    let segments = |version: &str| -> Vec<f64> {
        let value = |segment: &str| Some(num::parse_int(segment, 10)).filter(|n| n.is_finite()).unwrap_or(0.0);
        version.split(['.', '+', '-']).map(value).collect()
    };
    let (a, b) = (segments(left), segments(right));
    (0..a.len().max(b.len()))
        .map(|index| (a.get(index).copied().unwrap_or(0.0), b.get(index).copied().unwrap_or(0.0)))
        .find(|(x, y)| x != y)
        .map_or(Ordering::Equal, |(x, y)| if x < y { Ordering::Less } else { Ordering::Greater })
}
/// Whether `version` is [`MINIMUM_CLAUDE_CLI_VERSION`] or newer; false for one that could not be read.
pub fn meets_minimum_claude_version(version: Option<&str>) -> bool {
    version.is_some_and(|version| compare_versions(version, MINIMUM_CLAUDE_CLI_VERSION).is_ge())
}

/// What a CLI that fails [`meets_minimum_claude_version`] is refused with.
pub fn claude_version_gate_message(version: Option<&str>) -> String {
    match version {
        None => format!("Could not read the Claude CLI version. Orquester chat needs claude {MINIMUM_CLAUDE_CLI_VERSION} or newer."),
        Some(version) => format!(
            "Claude CLI {version} is too old for Orquester chat. Install claude {MINIMUM_CLAUDE_CLI_VERSION} or newer (npm install -g @anthropic-ai/claude-code)."
        ),
    }
}

// --- The catalogue ---

/// The effort a chat naming none runs at. Marked `is_default` on the picker's descriptor AND applied by [`resolve_effort_level`], so what
/// the chip shows as the default is exactly what the launch sends.
const DEFAULT_EFFORT_CHOICE: &str = "high";

fn effort_label(level: &str) -> &str {
    match level {
        "low" => "Low",
        "medium" => "Medium",
        "high" => "High",
        "xhigh" => "Extra high",
        "max" => "Max",
        other => other,
    }
}
/// The shape of [`CLAUDE_OPTION_IDS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClaudeOptionIds {
    pub effort: &'static str,
    pub thinking: &'static str,
    pub fast_mode: &'static str,
    pub ultracode: &'static str,
}

/// The ids of the option descriptors a Claude model may carry.
pub const CLAUDE_OPTION_IDS: ClaudeOptionIds =
    ClaudeOptionIds { effort: "effort", thinking: "thinking", fast_mode: "fastMode", ultracode: "ultracode" };

/// `info` is the SDK's `ModelInfo`, read structurally so an added field cannot break it.
fn option_descriptors_for(info: &Value) -> Vec<ProviderOptionDescriptor> {
    let supports = |key: &str| info.get(key) == Some(&Value::Bool(true));
    let boolean = |id: &str, label: &str, description: &str| {
        ProviderOptionDescriptor::from(BooleanProviderOptionDescriptor {
            id: id.to_owned(),
            label: label.to_owned(),
            description: Some(description.to_owned()),
            ..Default::default()
        })
    };
    let mut descriptors = Vec::new();
    let levels: Vec<&str> =
        info.get("supportedEffortLevels").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if supports("supportsEffort") && !levels.is_empty() {
        let choice = |level: &&str| ProviderOptionChoice {
            id: (*level).to_owned(),
            label: effort_label(level).to_owned(),
            description: None,
            is_default: (*level == DEFAULT_EFFORT_CHOICE).then_some(true),
            origin: rt::Origin::new(),
        };
        descriptors.push(
            SelectProviderOptionDescriptor {
                id: CLAUDE_OPTION_IDS.effort.to_owned(),
                label: "Effort".to_owned(),
                description: Some("How much reasoning the model spends on a turn.".to_owned()),
                options: levels.iter().map(choice).collect(),
                ..Default::default()
            }
            .into(),
        );
    }
    // Absence means "not supported", not "unknown": the haiku row omits every capability flag (fixtures README observation 15).
    if supports("supportsAdaptiveThinking") {
        descriptors.push(boolean(CLAUDE_OPTION_IDS.thinking, "Thinking", "Show the model's summarised reasoning."));
    }
    if supports("supportsFastMode") {
        descriptors.push(boolean(CLAUDE_OPTION_IDS.fast_mode, "Fast mode", "Trade some quality for latency where the plan allows it."));
    }
    // T3 carried `ultracode` as an effort choice in its bundled manifest; the CLI's own level list never names it, so it is its own boolean,
    // gated on the `xhigh` support the SDK requires for it.
    if levels.contains(&"xhigh") {
        descriptors.push(boolean(
            CLAUDE_OPTION_IDS.ultracode,
            "Ultracode",
            "Extra-high effort plus standing dynamic-workflow orchestration.",
        ));
    }
    descriptors
}

/// The largest context window Claude Code runs the model with. The CLI does not say it; it holds a model with less to what it has, so an
/// unknown one is offered the most there is.
fn claude_max_context_tokens(model: &str) -> i64 {
    if model.contains("haiku-4") { 200_000 } else { 1_000_000 }
}

fn to_provider_model(info: &Value) -> Option<ProviderModel> {
    let text = |key: &str| info.get(key).and_then(Value::as_str).map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned);
    let slug = text("value")?;
    let display_name = text("displayName");
    let descriptors = option_descriptors_for(info);
    let resolved = text("resolvedModel");
    Some(ProviderModel {
        name: display_name.clone().unwrap_or_else(|| slug.clone()),
        short_name: display_name,
        is_default: (slug == "default").then_some(true),
        is_legacy: None,
        capabilities: (!descriptors.is_empty()).then_some(ModelCapabilities { option_descriptors: Some(descriptors), origin: rt::Origin::new() }),
        context_window: None,
        // `modelSettings` is keyed by that same id, whatever alias the chat names the model by.
        auto_compact: resolved.as_deref().map(|resolved| ProviderModelAutoCompact {
            key: rt::re!(r"\[1m\]$", "i").replace(resolved, ""),
            max_tokens: Some(claude_max_context_tokens(resolved)),
            default_tokens: None,
            origin: rt::Origin::new(),
        }),
        // `description` has no home on ProviderModel; the resolved id does, as the sub-provider line the picker shows under the name.
        sub_provider: resolved,
        slug,
        origin: rt::Origin::ordered(&["slug", "name", "shortName", "isDefault", "capabilities", "subProvider", "autoCompact"]),
    })
}
/// The SDK's `ModelInfo[]` as the picker's rows: one per slug, in the CLI's order; empty for anything that is not an array.
pub fn to_provider_models(models: &Value) -> Vec<ProviderModel> {
    let mut out: Vec<ProviderModel> = Vec::new();
    let mut seen = IndexSet::new();
    for model in models.as_array().into_iter().flatten().filter_map(to_provider_model) {
        if seen.insert(model.slug.clone()) {
            out.push(model);
        }
    }
    if let Some(at) = out.iter().position(|model| model.slug == "default")
        && let Some(label) = default_label(&out[at], &out)
    {
        out[at].name = label.clone();
        out[at].short_name = Some(label);
    }
    out
}

/// What the CLI's `default` slug is shown as: the model it resolves to, by a sibling's display name, else by the resolved id.
fn default_label(model: &ProviderModel, all: &[ProviderModel]) -> Option<String> {
    let resolved = model.sub_provider.as_deref()?;
    let sibling = all.iter().find(|candidate| {
        candidate.slug != "default" && (candidate.slug == resolved || candidate.sub_provider.as_deref() == Some(resolved))
    });
    let name = sibling.map_or(resolved, |sibling| sibling.short_name.as_deref().unwrap_or(&sibling.name));
    Some(format!("Default · {name}"))
}
/// Fallback aliases used before the probe or when it returns no models. The live catalog replaces these and supplies the capability
/// descriptors.
///
/// Ported from T3 Code (MIT): `apps/server/src/provider/model-manifest.json` (`providers.claudeAgent.models`) and
/// `apps/server/src/provider/Layers/ClaudeProvider.ts:595-640`. Family aliases rather than dated model ids, so the CLI resolves them.
pub static FALLBACK_CLAUDE_MODELS: LazyLock<Vec<ProviderModel>> = LazyLock::new(|| {
    [("default", "Default (recommended)"), ("opus", "Opus"), ("sonnet", "Sonnet"), ("haiku", "Haiku"), ("fable", "Fable")]
        .into_iter()
        .map(|(slug, name)| ProviderModel {
            slug: slug.to_owned(),
            name: name.to_owned(),
            short_name: None,
            sub_provider: None,
            is_default: (slug == "default").then_some(true),
            is_legacy: None,
            capabilities: None,
            context_window: None,
            auto_compact: None,
            origin: rt::Origin::new(),
        })
        .collect()
});

// --- Selection ---

fn selection_option_value<'a>(selection: Option<&'a ModelSelection>, id: &str) -> Option<&'a ProviderOptionSelectionValue> {
    selection?.options.as_ref()?.iter().find(|option| option.id == id).map(|option| &option.value)
}
/// The selection's option `id` when it is a non-blank string, trimmed.
pub fn selection_string_option(selection: Option<&ModelSelection>, id: &str) -> Option<String> {
    let value = str16::trim(selection_option_value(selection, id)?.as_str()?);
    (!value.is_empty()).then(|| value.to_owned())
}

/// Whether `model` came from the live catalogue, so a missing descriptor means "not supported". A fallback alias carries no capabilities
/// at all: its `null` means "unknown", and the selection is passed through to the CLI.
///
/// TS compares by reference; this compares by value, which is the same: a row of [`to_provider_models`] whose name is not its slug always
/// has a `short_name`, and no fallback has one.
pub fn has_known_capabilities(model: Option<&ProviderModel>) -> bool {
    model.is_some_and(|model| !FALLBACK_CLAUDE_MODELS.contains(model))
}

fn descriptor_of<'a>(model: &'a ProviderModel, id: &str) -> Option<&'a ProviderOptionDescriptor> {
    model.capabilities.as_ref()?.option_descriptors.as_ref()?.iter().find(|entry| entry.id() == id)
}
/// The effort to launch with: the selection's where the model supports it, the catalogue's default where the selection names none. `None`
/// leaves the CLI its own default.
pub fn resolve_effort_level(selection: Option<&ModelSelection>, model: Option<&ProviderModel>) -> Option<EffortLevel> {
    let Some(requested) = selection_string_option(selection, CLAUDE_OPTION_IDS.effort) else {
        // No choice made: apply the catalogue default the picker marks, but only where a live catalogue entry says the model supports it. An
        // invalid or unsupported *request* below stays `None` so the session's warning ("the model's default is used") keeps firing.
        return default_effort_level(model);
    };
    // Anything outside the SDK's union is dropped, never passed on.
    let level = EffortLevel::parse(&requested)?;
    let Some(model) = model.filter(|model| has_known_capabilities(Some(model))) else {
        // No catalogue entry to check against (a probe that failed, or a session started on the fallback aliases): pass the level through and
        // let the CLI reject it rather than silently dropping the user's choice.
        return Some(level);
    };
    // Absence means "not supported", not "unknown": the haiku row omits every capability flag (fixtures/claude README observation 15).
    let descriptor = descriptor_of(model, CLAUDE_OPTION_IDS.effort)?.as_select()?;
    descriptor.options.iter().any(|option| option.id == requested).then_some(level)
}

/// The effort a chat naming none gets: the descriptor choice marked `is_default` ([`DEFAULT_EFFORT_CHOICE`]). A fallback alias (capabilities
/// unknown) or a model without effort support gets none: the CLI keeps its own default rather than being sent a level nothing validated.
fn default_effort_level(model: Option<&ProviderModel>) -> Option<EffortLevel> {
    let model = model.filter(|model| has_known_capabilities(Some(model)))?;
    let descriptor = descriptor_of(model, CLAUDE_OPTION_IDS.effort)?.as_select()?;
    EffortLevel::parse(&descriptor.options.iter().find(|option| option.is_default == Some(true))?.id)
}
/// A boolean option only applies where the selected model advertises it.
pub fn resolve_boolean_option(selection: Option<&ModelSelection>, model: Option<&ProviderModel>, id: &str) -> Option<bool> {
    let requested = selection_option_value(selection, id)?.as_bool()?;
    let Some(model) = model.filter(|model| has_known_capabilities(Some(model))) else {
        return Some(requested);
    };
    descriptor_of(model, id)?.as_boolean().map(|_| requested)
}

/// The model of that slug, else the one that resolves to that id.
pub fn find_model<'a>(models: &'a [ProviderModel], slug: Option<&str>) -> Option<&'a ProviderModel> {
    let needle = str16::trim(slug?);
    if needle.is_empty() {
        return None;
    }
    let by_slug = models.iter().find(|model| model.slug == needle);
    by_slug.or_else(|| models.iter().find(|model| model.sub_provider.as_deref() == Some(needle)))
}

#[cfg(test)]
#[path = "models_test.rs"]
mod models_test;
