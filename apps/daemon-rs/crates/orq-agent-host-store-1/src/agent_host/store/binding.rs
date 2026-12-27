//! Port of apps/daemon/src/agent-host/store/binding.ts
//!
//! The provider-session binding, `threads/<id>/binding.json` (spec §3.3, §4.1).
//!
//! The binding keeps resume identity outside the head's event-sourced session projection. [`merge_session_binding`] merges fields
//! individually, so a status change that omits the cursor cannot erase the provider conversation.
//!
//! Rollback boundary (§8): a missing or undecodable `binding.json` means "use the head's cursor". An older host that never writes one still
//! reads a head written by a newer one, and a newer host reads a thread that has no binding.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, ProviderSessionBinding, ProviderSessionBindingPatch, ProviderSessionStatus};
use serde_json::Value;

/// The file name inside `threads/<threadId>/`.
pub const BINDING_FILE_NAME: &str = "binding.json";

/// [`merge_session_binding`]'s input.
#[derive(Clone, Copy, Debug)]
pub struct MergeSessionBindingInput<'a> {
    pub thread_id: &'a str,
    pub existing: Option<&'a ProviderSessionBinding>,
    pub patch: &'a ProviderSessionBindingPatch,
    pub fallback_adapter: AgentAdapterId,
    pub now: &'a str,
}

/// Merge a patch onto the binding a thread already has (or onto nothing).
///
/// The contract: a field the patch leaves out keeps whatever the stored binding had; a field the patch sets to null is cleared. `adapter`
/// alone has no null form (a binding always names the adapter that owns it), so an omitted `adapter` keeps the existing one and falls back
/// to `fallback_adapter` when there is no existing binding at all.
pub fn merge_session_binding(input: MergeSessionBindingInput<'_>) -> ProviderSessionBinding {
    let MergeSessionBindingInput { thread_id, existing, patch, fallback_adapter, now } = input;
    ProviderSessionBinding {
        thread_id: thread_id.to_owned(),
        adapter: patch.adapter.or(existing.map(|binding| binding.adapter)).unwrap_or(fallback_adapter),
        adapter_key: patch.adapter_key.clone().unwrap_or_else(|| existing.and_then(|binding| binding.adapter_key.clone())),
        runtime_mode: patch.runtime_mode.unwrap_or_else(|| existing.and_then(|binding| binding.runtime_mode)),
        provider_instance_id: patch
            .provider_instance_id
            .clone()
            .unwrap_or_else(|| existing.and_then(|binding| binding.provider_instance_id.clone())),
        status: patch.status.or(existing.map(|binding| binding.status)).unwrap_or(ProviderSessionStatus::Stopped),
        // The field the whole file exists for. An absent cursor is stored as null, so "no resumable session" and "this write said nothing
        // about the cursor" stay distinguishable.
        resume_cursor: patch
            .resume_cursor
            .clone()
            .unwrap_or_else(|| existing.map_or(Value::Null, |binding| binding.resume_cursor.clone())),
        provider_thread_id: patch
            .provider_thread_id
            .clone()
            .unwrap_or_else(|| existing.and_then(|binding| binding.provider_thread_id.clone())),
        last_seen_at: now.to_owned(),
    }
}

/// The binding's cursor as `start_session` wants it: `None` when there is nothing to resume from, which is what the adapter seam reads as
/// "start fresh". A stored null is exactly that.
pub fn binding_resume_cursor(binding: Option<&ProviderSessionBinding>) -> Option<&Value> {
    binding.map(|binding| &binding.resume_cursor).filter(|cursor| !cursor.is_null())
}

#[cfg(test)]
#[path = "binding_test.rs"]
mod binding_test;
