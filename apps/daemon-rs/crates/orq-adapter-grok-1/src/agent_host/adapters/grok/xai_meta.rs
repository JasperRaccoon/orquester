//! Port of apps/daemon/src/agent-host/adapters/grok/xai-meta.ts
//!
//! Grok adapter: reading the `_meta` blocks (spec §4.5 Grok, fixtures observations 14, 15, 31).
//!
//! Every ACP frame Grok sends carries a vendor `_meta`, and it is where most of the information the UI needs actually lives. None of
//! it is typed by the ACP schema, so every read is a hand-rolled shape check with a `None` fallback: an unexpected shape must
//! degrade a field, never fail.
use super::acp::generated::xai::{XaiToolMeta, XaiToolMetaKind};
use rt::json::record;
use rt::str16;
use serde_json::Value;

/// A number, as the integer every one read here is.
fn finite_number(value: Option<&Value>) -> Option<i64> {
    value?.as_f64().map(|n| n as i64)
}

fn trimmed(value: &str) -> Option<&str> {
    rt::json::non_empty(Some(str16::trim(value)))
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    trimmed(value?.as_str()?)
}

/// `_meta["x.ai/tool"]` on every `tool_call` / `tool_call_update`.
///
/// `{"version":1,"name":"enter_plan_mode","kind":"enter_plan","namespace":"grok_build","label":"Enter Plan Mode","read_only":true}`
///
/// `kind` is the **authoritative** tool discriminant (observation 15). `read_only` is a free safety signal. `None` without a name
/// and a kind.
pub fn xai_tool_meta(meta: Option<&Value>) -> Option<XaiToolMeta> {
    let block = record(record(meta)?.get("x.ai/tool"))?;
    let name = non_empty_string(block.get("name"))?;
    let kind = non_empty_string(block.get("kind"))?;
    Some(XaiToolMeta {
        version: finite_number(block.get("version")).unwrap_or(1),
        name: name.to_owned(),
        kind: XaiToolMetaKind::from_name(kind),
        namespace: non_empty_string(block.get("namespace")).unwrap_or("").to_owned(),
        label: non_empty_string(block.get("label")).unwrap_or(name).to_owned(),
        read_only: block.get("read_only") == Some(&Value::Bool(true)),
        input: record(block.get("input")).cloned(),
    })
}

/// `true` on every frame replayed by `session/load` (observation 10).
pub fn is_replay_frame(meta: Option<&Value>) -> bool {
    record(meta).and_then(|block| block.get("isReplay")) == Some(&Value::Bool(true))
}

/// The turn a streamed frame belongs to, so two outstanding prompts don't mix.
pub fn prompt_id_of(meta: Option<&Value>) -> Option<String> {
    let block = record(meta)?;
    non_empty_string(block.get("promptId")).or_else(|| non_empty_string(block.get("requestId"))).map(str::to_owned)
}

/// The **running context size** in tokens, present on every streamed chunk and on the `session/prompt` result.
///
/// The two `totalTokens` fields mean different things: this one is the context size; `usage.totalTokens` is the turn's
/// input+output. A locally handled slash command reports `"totalTokens": 0`: 0 is "no measurement", not "empty context"
/// (observation 14).
pub fn context_tokens_of(meta: Option<&Value>) -> Option<i64> {
    finite_number(record(meta)?.get("totalTokens")).filter(|total| *total > 0)
}

/// `_meta.agentVersion` from `initialize`. Read on **every** handshake, never cached per host: the CLI ships `auto_update = true` and
/// replaced itself mid-capture (observation 26).
pub fn agent_version_of(initialize_meta: Option<&Value>) -> Option<String> {
    non_empty_string(record(initialize_meta)?.get("agentVersion")).map(str::to_owned)
}

/// `initialize._meta.modelState.availableModels[]._meta.totalContextTokens` for `model_id`, else for the state's current model, else
/// the first model that names one. This is what makes `reportsContextWindow` true for Grok (observation 14).
pub fn context_window_from_model_state(model_state: Option<&Value>, model_id: Option<&str>) -> Option<i64> {
    let state = record(model_state)?;
    let models = state.get("availableModels")?.as_array()?;
    let current = model_id.and_then(trimmed).or_else(|| non_empty_string(state.get("currentModelId")));
    let mut fallback = None;
    for entry in models {
        let Some(model) = record(Some(entry)) else { continue };
        let Some(total) = finite_number(record(model.get("_meta")).and_then(|meta| meta.get("totalContextTokens"))) else { continue };
        // Both absent is a match too.
        if non_empty_string(model.get("modelId")) == current {
            return Some(total);
        }
        fallback = fallback.or(Some(total));
    }
    fallback
}

/// `_meta.modelState` wherever it appears (initialize, session/new, …), as it came: a `null` is `Some(Value::Null)`, which TS's `??`
/// skips.
pub fn model_state_of(meta: Option<&Value>) -> Option<&Value> {
    record(meta)?.get("modelState")
}
