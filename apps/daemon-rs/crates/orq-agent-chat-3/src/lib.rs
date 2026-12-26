//! orq-agent-chat-3: port of 10 TypeScript modules (see plan/PORTMAP.tsv).
pub mod agent_chat;

#[cfg(test)]
#[path = "boxes/broker/refresh_scheduling_test.rs"]
mod refresh_scheduling_test;
// The Grok normaliser's tests live here because they need the ingestion and the capture reader, both above its own crate.
#[cfg(test)]
#[path = "agent_host/adapters/grok/grok_rows.rs"]
mod grok_rows;
#[cfg(test)]
#[path = "agent_host/adapters/grok/history_test.rs"]
mod history_test;
#[cfg(test)]
#[path = "agent_host/adapters/grok/normalize_test.rs"]
mod normalize_test;
#[cfg(test)]
#[path = "agent_host/adapters/grok/xai_updates_test.rs"]
mod xai_updates_test;
