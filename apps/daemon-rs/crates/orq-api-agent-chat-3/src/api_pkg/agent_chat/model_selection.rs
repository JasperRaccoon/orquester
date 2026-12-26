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
    model.and_then(|model| model.capabilities.as_ref()?.option_descriptors.as_deref()).unwrap_or_default()
}

/// The reasoning select of a model, or `None`: what gates `/effort` (§4.6.7).
pub fn find_reasoning_descriptor(model: Option<&ProviderModel>) -> Option<&SelectProviderOptionDescriptor> {
    option_descriptors(model)
        .iter()
        .filter_map(ProviderOptionDescriptor::as_select)
        .find(|descriptor| REASONING_OPTION_IDS.contains(&descriptor.id.as_str()))
}

/// The model a selection names, else the default: the provider's `isDefault` model that is not legacy, else its first
/// non-legacy model, else its first model (D-23: a legacy model is never chosen by default, but one named explicitly is
/// honoured).
pub fn resolve_selected_model<'a>(models: &'a [ProviderModel], selection: Option<&ModelSelection>) -> Option<&'a ProviderModel> {
    if let Some(selection) = selection
        && let Some(exact) = models.iter().find(|model| model.slug == selection.model)
    {
        return Some(exact);
    }
    models
        .iter()
        .find(|model| model.is_default == Some(true) && model.is_legacy != Some(true))
        .or_else(|| models.iter().find(|model| model.is_legacy != Some(true)))
        .or_else(|| models.first())
}

/// THE model a launch gets: the one function `create_session` / `update_session` and `list_agents`' `defaultModel` (via
/// [`provider_picker_view`]) must both use, so the reported default is exactly what a launch naming no model gets.
/// `requested` when it names a catalogue model (legacy included), `None` for an unknown slug (the caller refuses or passes
/// it through), else (absent, null or empty) the [`resolve_selected_model`] default.
pub fn resolve_launch_model<'a>(models: &'a [ProviderModel], requested: Option<&str>) -> Option<&'a ProviderModel> {
    match requested {
        Some(requested) if !requested.is_empty() => models.iter().find(|model| model.slug == requested),
        _ => resolve_selected_model(models, None),
    }
}

/// What the chip reads. Falls back to the raw slug so it is never blank.
pub fn model_chip_label(model: Option<&ProviderModel>, selection: Option<&ModelSelection>) -> String {
    model
        .map(|model| model.short_name.as_ref().unwrap_or(&model.name))
        .or(selection.map(|selection| &selection.model))
        .map_or_else(|| "Model".to_owned(), String::clone)
}

/// The picker row's hint: the sub-provider, else "legacy" for a legacy model.
pub fn model_picker_hint(model: &ProviderModel) -> Option<&str> {
    model.sub_provider.as_deref().or(if model.is_legacy == Some(true) { Some("legacy") } else { None })
}

/// The descriptor's current value: the selection first, the descriptor's own default behind it.
pub fn current_option_value(
    selection: Option<&ModelSelection>,
    descriptor: &ProviderOptionDescriptor,
) -> Option<ProviderOptionSelectionValue> {
    let selected = selection
        .and_then(|selection| selection.options.as_ref())
        .and_then(|options| options.iter().find(|option| option.id == descriptor.id()));
    if let Some(selected) = selected {
        return Some(selected.value.clone());
    }
    match descriptor {
        ProviderOptionDescriptor::Select(descriptor) => descriptor
            .current_value
            .as_ref()
            .or_else(|| descriptor.options.iter().find(|choice| choice.is_default == Some(true)).map(|choice| &choice.id))
            .map(|value| ProviderOptionSelectionValue::String(value.clone())),
        ProviderOptionDescriptor::Boolean(descriptor) => descriptor.current_value.map(ProviderOptionSelectionValue::Boolean),
    }
}

/// The label of a select's value, the raw value when no choice has it, `None` when it is absent or no string.
pub fn option_choice_label(descriptor: &SelectProviderOptionDescriptor, value: Option<&ProviderOptionSelectionValue>) -> Option<String> {
    let value = value?.as_str()?;
    let choice = descriptor.options.iter().find(|choice| choice.id == value);
    Some(choice.map_or(value, |choice| &choice.label).to_owned())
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
    /// The mode's text; a mode this build does not know has none.
    pub const fn get(&self, mode: RuntimeMode) -> &'static str {
        match mode {
            RuntimeMode::ApprovalRequired => self.approval_required,
            RuntimeMode::AutoAcceptEdits => self.auto_accept_edits,
            RuntimeMode::Auto => self.auto,
            RuntimeMode::FullAccess => self.full_access,
            RuntimeMode::Other(_) => "",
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
            RuntimeMode::Other(_) => &"",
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

/// `...(text ? { key: text } : {})`: an empty text is left out.
fn truthy(text: Option<&str>) -> Option<String> {
    rt::json::non_empty(text).map(str::to_owned)
}

/// `...(flag === true ? { key: true } : {})`.
fn only_true(flag: Option<bool>) -> Option<bool> {
    flag.filter(|flag| *flag)
}

fn option_view(descriptor: &ProviderOptionDescriptor) -> PickerOptionView {
    PickerOptionView {
        id: descriptor.id().to_owned(),
        label: descriptor.label().to_owned(),
        r#type: descriptor.option_type(),
        description: truthy(descriptor.description()),
        values: descriptor.as_select().map(|select| {
            let choice_view = |choice: &ProviderOptionChoice| ProviderOptionChoice {
                id: choice.id.clone(),
                label: choice.label.clone(),
                description: truthy(choice.description.as_deref()),
                is_default: only_true(choice.is_default),
                origin: rt::Origin::new(),
            };
            select.options.iter().map(choice_view).collect()
        }),
        default: current_option_value(None, descriptor),
    }
}

/// One provider's catalogue as the composer picker presents it: every model (legacy ones only with `include_legacy`,
/// always marked), its chip label, hint, default flag and options with the values a launch naming none gets, and the
/// default model, judged over the whole catalogue.
pub fn provider_picker_view(snapshot: PickerSnapshot<'_>, opts: ProviderPickerViewOptions) -> PickerView {
    let fallback = resolve_launch_model(snapshot.models, None);
    PickerView {
        status: snapshot.status,
        catalogue_loading: snapshot.models.is_empty()
            && matches!(snapshot.status, ProviderSnapshotStatus::Ready | ProviderSnapshotStatus::Unknown),
        default_model: fallback.map(|model| model.slug.clone()),
        models: snapshot
            .models
            .iter()
            .filter(|model| opts.include_legacy || model.is_legacy != Some(true))
            .map(|model| PickerModelView {
                slug: model.slug.clone(),
                name: model.name.clone(),
                short_name: model_chip_label(Some(model), None),
                sub_provider: truthy(model.sub_provider.as_deref()),
                hint: model_picker_hint(model).map(str::to_owned),
                is_default: fallback.is_some_and(|fallback| fallback.slug == model.slug),
                is_legacy: only_true(model.is_legacy),
                context_window: model.context_window,
                options: option_descriptors(Some(model)).iter().map(option_view).collect(),
            })
            .collect(),
    }
}

#[cfg(test)]
#[path = "model_selection_test.rs"]
mod model_selection_test;
