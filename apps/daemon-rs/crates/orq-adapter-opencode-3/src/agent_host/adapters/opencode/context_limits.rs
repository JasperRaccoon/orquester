//! Port of apps/daemon/src/agent-host/adapters/opencode/context-limits.ts
//!
//! OpenCode adapter: the user's autocompact limits, as the server takes them.
//!
//! OpenCode compacts when a model's `limit` is nearly full and has no setting of its own for when, so a limit chosen here is a smaller
//! `limit` for that model, in the server's `OPENCODE_CONFIG_CONTENT`. The config replaces `limit` whole and wants `context` and `output`
//! together, so the model's real figures are read first; they are also the most a limit can be.
use indexmap::IndexMap;
use orq_adapter_opencode_1::agent_host::adapters::opencode::routes::ProviderListResponse;
use serde_json::{Map, Value};

/// What [`open_code_context_limits`] answers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OpenCodeContextLimits {
    /// What to merge into `OPENCODE_CONFIG_CONTENT`: `{ provider: { <id>: { models: { <model>: { limit } } } } }`.
    pub config: Map<String, Value>,
    /// The real `limit.context` of the models it changes, by `provider/model`.
    pub originals: IndexMap<String, i64>,
}

/// The override for `limits` (tokens by `provider/model`) over `catalogue`, or `None` when it changes nothing: a model that is not connected,
/// or already has no more than its limit, is left alone.
pub fn open_code_context_limits(limits: &IndexMap<String, i64>, catalogue: &ProviderListResponse) -> Option<OpenCodeContextLimits> {
    todo!()
}
