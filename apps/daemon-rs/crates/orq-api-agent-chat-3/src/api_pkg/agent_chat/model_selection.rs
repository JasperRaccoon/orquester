//! Port of packages/api/src/agent-chat/model-selection.ts
//!
//! The composer picker's model logic (unified MCP design 2026-10-15 §4.1, D-20). One source for what the composer's model
//! chip shows and what `list_agents` reports to agents: which model a launch naming none gets, a model's chip label and
//! picker hint, and each option's current value. [`provider_picker_view`] is the catalogue as the picker presents it.

use super::adapter_types::{
    ModelSelection, ProviderModel, ProviderOptionChoice, ProviderOptionDescriptor, ProviderOptionSelectionValue, ProviderOptionType,
    ProviderSnapshot, ProviderSnapshotStatus, RuntimeMode, SelectProviderOptionDescriptor,
};
use serde::{Deserialize, Serialize};

/// Each provider's reasoning effort descriptor. The composer, workflows, and the /effort command use the same ids.
pub const REASONING_OPTION_IDS: [&str; 4] = ["effort", "reasoningEffort", "variant", "thought_level"];

/// The model's option descriptors, empty without a model or capabilities.
pub fn option_descriptors(model: Option<&ProviderModel>) -> &[ProviderOptionDescriptor] {
    let _ = model;
    todo!()
}

/// The reasoning select of a model, or `None`: what gates `/effort` (§4.6.7).
pub fn find_reasoning_descriptor(model: Option<&ProviderModel>) -> Option<&SelectProviderOptionDescriptor> {
    let _ = model;
    todo!()
}

/// The model a selection names, else the default: the provider's `isDefault` model that is not legacy, else its first
/// non-legacy model, else its first model (D-23: a legacy model is never chosen by default, but one named explicitly is
/// honoured).
pub fn resolve_selected_model<'a>(models: &'a [ProviderModel], selection: Option<&ModelSelection>) -> Option<&'a ProviderModel> {
    let _ = (models, selection);
    todo!()
}

/// THE model a launch gets: the one function `create_session` / `update_session` and `list_agents`' `defaultModel` (via
/// [`provider_picker_view`]) must both use, so the reported default is exactly what a launch naming no model gets.
/// `requested` when it names a catalogue model (legacy included), `None` for an unknown slug (the caller refuses or passes
/// it through), else (absent, null or empty) the [`resolve_selected_model`] default.
pub fn resolve_launch_model<'a>(models: &'a [ProviderModel], requested: Option<&str>) -> Option<&'a ProviderModel> {
    let _ = (models, requested);
    todo!()
}

/// What the chip reads. Falls back to the raw slug so it is never blank.
pub fn model_chip_label(model: Option<&ProviderModel>, selection: Option<&ModelSelection>) -> String {
    let _ = (model, selection);
    todo!()
}

/// The picker row's hint: the sub-provider, else "legacy" for a legacy model.
pub fn model_picker_hint(model: &ProviderModel) -> Option<&str> {
    let _ = model;
    todo!()
}

/// The descriptor's current value: the selection first, the descriptor's own default behind it.
pub fn current_option_value(
    selection: Option<&ModelSelection>,
    descriptor: &ProviderOptionDescriptor,
) -> Option<ProviderOptionSelectionValue> {
    let _ = (selection, descriptor);
    todo!()
}

/// The label of a select's value, the raw value when no choice has it, `None` when it is absent or no string.
pub fn option_choice_label(descriptor: &SelectProviderOptionDescriptor, value: Option<&ProviderOptionSelectionValue>) -> Option<String> {
    let _ = (descriptor, value);
    todo!()
}

// --- Permission modes ---

/// `Readonly<Record<RuntimeMode, string>>`: one text per mode, `RUNTIME_MODE_LABELS[mode]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeModeTexts {
    pub approval_required: &'static str,
    pub auto_accept_edits: &'static str,
    pub auto: &'static str,
    pub full_access: &'static str,
}

impl RuntimeModeTexts {
    /// The mode's text.
    pub const fn get(&self, mode: RuntimeMode) -> &'static str {
        match mode {
            RuntimeMode::ApprovalRequired => self.approval_required,
            RuntimeMode::AutoAcceptEdits => self.auto_accept_edits,
            RuntimeMode::Auto => self.auto,
            RuntimeMode::FullAccess => self.full_access,
        }
    }
}

impl std::ops::Index<RuntimeMode> for RuntimeModeTexts {
    type Output = &'static str;
    fn index(&self, mode: RuntimeMode) -> &&'static str {
        match mode {
            RuntimeMode::ApprovalRequired => &self.approval_required,
            RuntimeMode::AutoAcceptEdits => &self.auto_accept_edits,
            RuntimeMode::Auto => &self.auto,
            RuntimeMode::FullAccess => &self.full_access,
        }
    }
}

/// Short chip labels for the four permission modes (§4.4's own column headings).
pub const RUNTIME_MODE_LABELS: RuntimeModeTexts = RuntimeModeTexts {
    approval_required: "Supervised",
    auto_accept_edits: "Accept edits",
    auto: "Auto",
    full_access: "Full access",
};

/// One-line explanation of each mode (the launcher chip's title; `list_agents`' mode hints).
pub const RUNTIME_MODE_HINTS: RuntimeModeTexts = RuntimeModeTexts {
    approval_required: "Every tool call asks you first.",
    auto_accept_edits: "File edits apply without asking; commands still ask.",
    auto: "The agent reviews its own work where the provider supports it; otherwise supervised.",
    full_access: "Nothing asks. The agent may run any command in this project.",
};

/// The composer's permission menu hints: shorter, no full stop.
pub const RUNTIME_MODE_SHORT_HINTS: RuntimeModeTexts = RuntimeModeTexts {
    approval_required: "Every tool call asks first",
    auto_accept_edits: "File edits apply without asking",
    auto: "The provider reviews its own work where it can",
    full_access: "Nothing asks. Commands run unsupervised",
};

// --- The picker view (what `list_agents` reports, spec §4.1) ---

/// One option of a model as the picker presents it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerOptionView {
    pub id: String,
    pub label: String,
    pub r#type: ProviderOptionType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A select's choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub values: Option<Vec<ProviderOptionChoice>>,
    /// The value a launch naming no options gets ([`current_option_value`] with no selection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ProviderOptionSelectionValue>,
}

/// One model as the picker presents it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerModelView {
    pub slug: String,
    pub name: String,
    /// The chip label ([`model_chip_label`]).
    pub short_name: String,
    /// The provider's sub-provider, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_provider: Option<String>,
    /// The picker row's hint ([`model_picker_hint`]): the sub-provider, else "legacy".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The model a launch naming none gets (exactly one per catalogue; never a legacy one when another exists).
    pub is_default: bool,
    /// `Some(true)` or absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_legacy: Option<bool>,
    /// The model's context window in tokens, when the catalogue states one.
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    pub options: Vec<PickerOptionView>,
}

/// One provider's catalogue as the picker presents it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PickerView {
    pub status: ProviderSnapshotStatus,
    /// True when a ready-or-unknown provider lists no model yet.
    pub catalogue_loading: bool,
    /// The model a launch naming none gets ([`resolve_launch_model`] with no request); null with no models.
    pub default_model: Option<String>,
    pub models: Vec<PickerModelView>,
}

/// `Pick<ProviderSnapshot, "status" | "models">`: what [`provider_picker_view`] reads.
#[derive(Clone, Copy, Debug)]
pub struct PickerSnapshot<'a> {
    pub status: ProviderSnapshotStatus,
    pub models: &'a [ProviderModel],
}

impl<'a> From<&'a ProviderSnapshot> for PickerSnapshot<'a> {
    fn from(snapshot: &'a ProviderSnapshot) -> Self {
        PickerSnapshot { status: snapshot.status, models: &snapshot.models }
    }
}

/// [`provider_picker_view`]'s options.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProviderPickerViewOptions {
    /// List legacy models too (always marked).
    pub include_legacy: bool,
}

/// One provider's catalogue as the composer picker presents it: every model (legacy ones only with `include_legacy`,
/// always marked), its chip label, hint, default flag and options with the values a launch naming none gets, and the
/// default model, judged over the whole catalogue.
pub fn provider_picker_view(snapshot: PickerSnapshot<'_>, opts: ProviderPickerViewOptions) -> PickerView {
    let _ = (snapshot, opts);
    todo!()
}
