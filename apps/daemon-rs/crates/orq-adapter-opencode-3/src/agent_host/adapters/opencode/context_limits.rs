//! Port of apps/daemon/src/agent-host/adapters/opencode/context-limits.ts
//!
//! OpenCode adapter: the user's autocompact limits, as the server takes them.
//!
//! OpenCode compacts when a model's `limit` is nearly full and has no setting of its own for when, so a limit chosen here is a smaller
//! `limit` for that model, in the server's `OPENCODE_CONFIG_CONTENT`. The config replaces `limit` whole and wants `context` and `output`
//! together, so the model's real figures are read first; they are also the most a limit can be.
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::ProviderListResponse;
use orq_adapter_opencode_2::agent_host::adapters::opencode::snapshot::model_context_limits;
use rt::{json, num};
use serde_json::{Map, Value, json};

/// What [`open_code_context_limits`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeContextLimits {
    /// What to merge into `OPENCODE_CONFIG_CONTENT`: `{ provider: { <id>: { models: { <model>: { limit } } } } }`.
    pub config: Map<String, Value>,
    /// The real `limit.context` of the models it changes, by `provider/model`.
    pub originals: IndexMap<String, i64>,
}

fn is_tokens(value: &f64) -> bool {
    value.is_finite() && *value > 0.0
}

/// The override for `limits` (tokens by `provider/model`) over `catalogue`, or `None` when it changes nothing: a model that is not connected,
/// or already has no more than its limit, is left alone.
pub fn open_code_context_limits(limits: &IndexMap<String, i64>, catalogue: &ProviderListResponse) -> Option<OpenCodeContextLimits> {
    let real = model_context_limits(catalogue);
    let mut originals = IndexMap::new();
    // Per provider, its models' `{ limit }`.
    let mut providers: IndexMap<&str, Map<String, Value>> = IndexMap::new();
    for row in &catalogue.all {
        for (model_id, model) in row.models.iter().flatten() {
            let slug = format!("{}/{}", row.id, model.as_ref().and_then(|model| model.id.as_ref()).unwrap_or(model_id));
            let limit = model.as_ref().and_then(|model| model.limit);
            let (Some(&tokens), Some(&context)) = (limits.get(&slug), real.get(&slug)) else { continue };
            let Some(output) = limit.and_then(|limit| limit.output).filter(is_tokens) else { continue };
            if tokens >= context {
                continue;
            }
            let mut shown = Map::from_iter([("context".to_owned(), tokens.into())]);
            if let Some(input) = limit.and_then(|limit| limit.input).filter(is_tokens) {
                shown.insert("input".to_owned(), json::number(num::min(input, tokens as f64)));
            }
            shown.insert("output".to_owned(), json::number(output));
            providers.entry(&row.id).or_default().insert(model_id.clone(), json!({ "limit": shown }));
            originals.insert(slug, context);
        }
    }
    if originals.is_empty() {
        return None;
    }
    let provider: Map<String, Value> = providers.into_iter().map(|(id, models)| (id.to_owned(), json!({ "models": models }))).collect();
    Some(OpenCodeContextLimits { config: Map::from_iter([("provider".to_owned(), provider.into())]), originals })
}

#[cfg(test)]
#[path = "context_limits_test.rs"]
mod context_limits_test;
