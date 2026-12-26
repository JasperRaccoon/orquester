//! Port of apps/daemon/src/agent-host/adapters/claude/models.ts
//!
//! Model catalog and option descriptors from the installed CLI's free `supportedModels()` probe (fixtures/claude README observation 15).
//! The CLI supplies model availability and capabilities; static aliases are used when no live catalog is available. The version gate
//! applies to the CLI.
use claude_sdk::EffortLevel;
use orq_api_agent_chat_13::api_pkg::agent_chat::{ModelSelection, ProviderModel};
use rt::json::Value;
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
    todo!()
}

/// Whether `version` is [`MINIMUM_CLAUDE_CLI_VERSION`] or newer; false for one that could not be read.
pub fn meets_minimum_claude_version(version: Option<&str>) -> bool {
    todo!()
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

/// The SDK's `ModelInfo[]` as the picker's rows: one per slug, in the CLI's order; empty for anything that is not an array.
pub fn to_provider_models(models: &Value) -> Vec<ProviderModel> {
    todo!()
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
        })
        .collect()
});

// --- Selection ---

/// The selection's option `id` when it is a non-blank string, trimmed.
pub fn selection_string_option(selection: Option<&ModelSelection>, id: &str) -> Option<String> {
    todo!()
}

/// Whether `model` came from the live catalogue, so a missing descriptor means "not supported". A fallback alias carries no capabilities
/// at all: its `null` means "unknown", and the selection is passed through to the CLI.
///
/// TS compares by reference; this compares by value, which is the same: a row of [`to_provider_models`] whose name is not its slug always
/// has a `short_name`, and no fallback has one.
pub fn has_known_capabilities(model: Option<&ProviderModel>) -> bool {
    model.is_some_and(|model| !FALLBACK_CLAUDE_MODELS.contains(model))
}

/// The effort to launch with: the selection's where the model supports it, the catalogue's default where the selection names none. `None`
/// leaves the CLI its own default.
pub fn resolve_effort_level(selection: Option<&ModelSelection>, model: Option<&ProviderModel>) -> Option<EffortLevel> {
    todo!()
}

/// A boolean option only applies where the selected model advertises it.
pub fn resolve_boolean_option(selection: Option<&ModelSelection>, model: Option<&ProviderModel>, id: &str) -> Option<bool> {
    todo!()
}

/// The model of that slug, else the one that resolves to that id.
pub fn find_model<'a>(models: &'a [ProviderModel], slug: Option<&str>) -> Option<&'a ProviderModel> {
    todo!()
}
