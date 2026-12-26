//! Port of packages/config/src/index.ts: the `@orquester/config` barrel.
//!
//! `index.ts` is split by concern: `paths` (the appdir layout), `app_config` (daemon.json, app.json, connections), `usage_files`,
//! `accounts`, `plugins_config`, `sessions`, `agent_threads` (the agent host's records), `outboxes` and `stores` (browsers, desktops, todos,
//! recent projects, saved prompts, push). Everything is re-exported here, with the modules of `orq-config-1` and `orq-config-2`: use
//! `orq_config_3::config_pkg::name`. `fs` and `glob` are their own entry points in TS and stay modules.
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
