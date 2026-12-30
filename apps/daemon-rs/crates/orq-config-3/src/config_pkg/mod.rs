//! Port of packages/config/src/index.ts: the `@orquester/config` barrel.
//!
//! `index.ts` is split by concern: `paths` (the appdir layout), `app_config` (daemon.json, app.json, connections), `usage_files`,
//! `accounts`, `plugins_config`, `sessions`, `agent_threads` (the agent host's records), `outboxes` and `stores` (browsers, desktops, todos,
//! composer drafts, recent projects, saved prompts, push). Everything is re-exported here, with the modules of `orq-config-1` and
//! `orq-config-2`: use `orq_config_3::config_pkg::name`. `fs` and `glob` are their own entry points in TS and stay modules.
mod accounts;
mod agent_threads;
mod app_config;
pub mod auth_second_factor;
pub mod auth_sessions;
pub mod box_mcp;
pub mod fs;
pub mod knowledge_cluster_labels;
pub mod knowledge_concept_families;
pub mod knowledge_concept_merges;
pub mod knowledge_concept_summaries;
pub mod knowledge_graph_baseline;
pub mod knowledge_graph_export;
pub mod knowledge_graphs;
pub mod knowledge_store;
pub mod machines;
mod outboxes;
mod paths;
mod plugins_config;
pub mod repo_identities;
pub mod secrets;
mod sessions;
mod stores;
pub mod tailnet;
pub mod tooling;
mod usage_files;

pub use orq_config_1::config_pkg::{agent_tools, boxes, glob, secret_files, session_profiles, workflows};
pub use orq_config_2::config_pkg::{devices, knowledge_linking};

pub use accounts::*;
pub use agent_threads::*;
pub use app_config::*;
pub use outboxes::*;
pub use paths::*;
pub use plugins_config::*;
pub use sessions::*;
pub use stores::*;
pub use usage_files::*;

pub use agent_tools::*;
pub use auth_second_factor::*;
pub use auth_sessions::*;
pub use box_mcp::*;
pub use boxes::*;
pub use devices::*;
pub use knowledge_cluster_labels::*;
pub use knowledge_concept_families::*;
pub use knowledge_concept_merges::*;
pub use knowledge_concept_summaries::*;
pub use knowledge_graph_baseline::*;
pub use knowledge_graph_export::*;
pub use knowledge_graphs::*;
pub use knowledge_linking::*;
pub use knowledge_store::*;
pub use machines::*;
pub use repo_identities::*;
pub use secret_files::*;
pub use secrets::*;
pub use session_profiles::*;
pub use tailnet::*;
pub use tooling::*;
pub use workflows::*;

// The tests of the barrel's own records, and those of `orq-config-1`'s modules that need the path helpers here.
#[cfg(test)]
mod test_support;
#[cfg(test)]
#[path = "accounts_schema_test.rs"]
mod accounts_schema_test;
#[cfg(test)]
#[path = "agent_accounts_test.rs"]
mod agent_accounts_test;
#[cfg(test)]
#[path = "agent_tools_test.rs"]
mod agent_tools_test;
#[cfg(test)]
#[path = "auto_compact_test.rs"]
mod auto_compact_test;
#[cfg(test)]
#[path = "chat_usage_limit_test.rs"]
mod chat_usage_limit_test;
#[cfg(test)]
#[path = "continue_after_restart_test.rs"]
mod continue_after_restart_test;
#[cfg(test)]
#[path = "desktops_config_test.rs"]
mod desktops_config_test;
#[cfg(test)]
#[path = "devices_test.rs"]
mod devices_test;
#[cfg(test)]
#[path = "idle_compaction_test.rs"]
mod idle_compaction_test;
#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
#[cfg(test)]
#[path = "lineage_test.rs"]
mod lineage_test;
#[cfg(test)]
#[path = "plugins_config_test.rs"]
mod plugins_config_test;
#[cfg(test)]
#[path = "saved_prompts_config_test.rs"]
mod saved_prompts_config_test;
#[cfg(test)]
#[path = "secret_files_test.rs"]
mod secret_files_test;
#[cfg(test)]
#[path = "session_profiles_test.rs"]
mod session_profiles_test;
#[cfg(test)]
#[path = "subagent_cache_ttl_test.rs"]
mod subagent_cache_ttl_test;
#[cfg(test)]
#[path = "usage_history_test.rs"]
mod usage_history_test;
#[cfg(test)]
#[path = "usage_prefs_migrate_test.rs"]
mod usage_prefs_migrate_test;
#[cfg(test)]
#[path = "usage_pricing_test.rs"]
mod usage_pricing_test;
#[cfg(test)]
#[path = "written_order_test.rs"]
mod written_order_test;
