//! `apps/daemon/src/agent-chat`: the modules of this crate (TS has no barrel here).
pub mod busy_switch;
pub mod chat_sessions;
pub mod idle_compaction;
mod lanes;
pub mod limit_recovery;
pub mod limit_recovery_routes;
pub mod ndjson_forward;
pub mod provider_auth_overlay;
pub mod proxy_routes;
pub mod session_router;
pub mod visual_urls;

#[cfg(test)]
mod session_index_test;
