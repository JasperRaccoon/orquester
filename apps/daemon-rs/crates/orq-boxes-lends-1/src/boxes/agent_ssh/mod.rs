//! Port of apps/daemon/src/boxes/agent-ssh/index.ts
//!
//! Direct SSH for agents (spec 2026-11-22 §4.3): see `service.rs`.
pub mod authorized_keys;
pub mod proxy_server;
pub mod service;
pub mod ssh_files;
pub mod ssh_proxy_helper;

pub use service::{AgentSsh, AgentSshAliasInfo, AgentSshChats, AgentSshDeps, create_machine_ssh_access};
/// TS `SSH_PROXY_HELPER_PATH` (the helper is a subcommand here).
pub use ssh_proxy_helper::SSH_PROXY_HELPER_COMMAND;
