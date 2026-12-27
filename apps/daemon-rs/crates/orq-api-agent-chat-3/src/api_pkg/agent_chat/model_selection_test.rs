//! Port of packages/api/src/agent-chat/model-selection.test.ts
//!
//! The picker's model/default contracts (unified MCP design 2026-10-15 §4.1, D-20, D-23).
use super::*;
use rt::json::{from_value, to_value};
use serde_json::json;

fn opus() -> ProviderModel {
    from_value(json!({
        "slug": "claude-opus-5",
        "name": "Claude Opus 5",
        "shortName": "Opus 5",
        "isDefault": true,
        "capabilities": {
            "optionDescriptors": [
                {
                    "id": "effort",
                    "label": "Effort",
                    "type": "select",
                    "options": [{ "id": "low", "label": "Low" }, { "id": "high", "label": "High", "isDefault": true }]
                },
                { "id": "fastMode", "label": "Fast mode", "description": "Faster output", "type": "boolean", "currentValue": false }
            ]
        }
    }))
    .unwrap()
}

fn haiku() -> ProviderModel {
    from_value(json!({ "slug": "claude-haiku-5", "name": "Claude Haiku 5", "subProvider": "Anthropic", "capabilities": null })).unwrap()
}

fn old() -> ProviderModel {
    from_value(json!({ "slug": "claude-3", "name": "Claude 3", "isLegacy": true, "capabilities": { "optionDescriptors": [] } })).unwrap()
}

/// The fixture catalogue, from a ready provider.
fn catalogue() -> Vec<ProviderModel> {
    vec![old(), haiku(), opus()]
}

fn slug(model: Option<&ProviderModel>) -> Option<&str> {
    model.map(|model| model.slug.as_str())
}

/// the fixture's picker view, exactly
#[test]
fn the_fixtures_picker_view_exactly() {
    let models = catalogue();
    let snapshot = PickerSnapshot { status: ProviderSnapshotStatus::Ready, models: &models };
    assert_eq!(
        to_value(&provider_picker_view(snapshot, ProviderPickerViewOptions { include_legacy: true })),
        json!({
            "status": "ready",
            "catalogueLoading": false,
            "defaultModel": "claude-opus-5",
            "models": [
                { "slug": "claude-3", "name": "Claude 3", "shortName": "Claude 3", "hint": "legacy", "isDefault": false, "isLegacy": true, "options": [] },
                { "slug": "claude-haiku-5", "name": "Claude Haiku 5", "shortName": "Claude Haiku 5", "subProvider": "Anthropic", "hint": "Anthropic", "isDefault": false, "options": [] },
                {
                    "slug": "claude-opus-5",
                    "name": "Claude Opus 5",
                    "shortName": "Opus 5",
                    "isDefault": true,
                    "options": [
                        {
                            "id": "effort",
                            "label": "Effort",
                            "type": "select",
                            "values": [{ "id": "low", "label": "Low" }, { "id": "high", "label": "High", "isDefault": true }],
                            "default": "high"
                        },
                        { "id": "fastMode", "label": "Fast mode", "type": "boolean", "description": "Faster output", "default": false }
                    ]
                }
            ]
        })
    );
}

/// a legacy model is never the default, but one named explicitly is honoured (D-23)
#[test]
fn a_legacy_model_is_never_the_default_but_one_named_explicitly_is_honoured() {
    let named = ModelSelection { model: "claude-3".into(), ..Default::default() };
    assert_eq!(slug(resolve_selected_model(&[old(), haiku()], None)), Some("claude-haiku-5"));
    assert_eq!(slug(resolve_selected_model(&[ProviderModel { is_default: Some(true), ..old() }, haiku()], None)), Some("claude-haiku-5"));
    assert_eq!(slug(resolve_selected_model(&[old(), haiku()], Some(&named))), Some("claude-3"));
    assert_eq!(slug(resolve_selected_model(&[old()], None)), Some("claude-3"), "only legacy models: the first");
    assert_eq!(resolve_selected_model(&[], None), None);
    assert_eq!(model_picker_hint(&old()), Some("legacy"));
}

/// an empty catalogue from a ready provider reads as still loading
#[test]
fn an_empty_catalogue_from_a_ready_provider_reads_as_still_loading() {
    let view = |status| provider_picker_view(PickerSnapshot { status, models: &[] }, ProviderPickerViewOptions::default());
    assert!(view(ProviderSnapshotStatus::Ready).catalogue_loading);
    assert!(!view(ProviderSnapshotStatus::Error).catalogue_loading);
    assert_eq!(view(ProviderSnapshotStatus::Ready).default_model, None);
}

/// resolveLaunchModel: the one choice both the launch and the reported default use
#[test]
fn resolve_launch_model_is_the_one_choice_both_the_launch_and_the_reported_default_use() {
    let models = catalogue();
    assert_eq!(slug(resolve_launch_model(&models, None)), Some("claude-opus-5"));
    assert_eq!(slug(resolve_launch_model(&models, Some(""))), Some("claude-opus-5"));
    assert_eq!(resolve_launch_model(&models, Some("claude-3")).unwrap().is_legacy, Some(true), "a legacy model named explicitly");
    assert_eq!(resolve_launch_model(&models, Some("nope")), None);
    assert_eq!(resolve_launch_model(&[], None), None);
}

/// Not in the TS suite: `??` keeps an empty text where a truthiness spread leaves it out, and the current value's order.
#[test]
fn empty_texts_and_current_values() {
    let model = ProviderModel { short_name: Some(String::new()), sub_provider: Some(String::new()), is_legacy: Some(true), ..old() };
    assert_eq!(model_chip_label(Some(&model), None), "");
    assert_eq!(model_picker_hint(&model), Some(""));
    let view = provider_picker_view(PickerSnapshot { status: ProviderSnapshotStatus::Unknown, models: &[model] }, ProviderPickerViewOptions::default());
    assert_eq!((view.models.len(), view.default_model.as_deref(), view.catalogue_loading), (0, Some("claude-3"), false), "judged over the whole catalogue");
    let selection: ModelSelection = from_value(json!({ "model": "x", "options": [{ "id": "effort", "value": "low" }] })).unwrap();
    assert_eq!(model_chip_label(None, Some(&selection)), "x");
    assert_eq!(model_chip_label(None, None), "Model");
    let opus = opus();
    let effort = find_reasoning_descriptor(Some(&opus)).unwrap();
    assert_eq!(current_option_value(Some(&selection), &effort.clone().into()), Some("low".into()));
    assert_eq!(current_option_value(None, &effort.clone().into()), Some("high".into()));
    assert_eq!(option_choice_label(effort, Some(&"low".into())).as_deref(), Some("Low"));
    assert_eq!(option_choice_label(effort, Some(&"max".into())).as_deref(), Some("max"));
    assert_eq!(option_choice_label(effort, Some(&true.into())), None);
}
