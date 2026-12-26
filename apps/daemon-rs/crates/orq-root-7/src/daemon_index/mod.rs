//! Port of apps/daemon/src/index.ts
//!
//! The daemon's composition root. [`start_daemon`] builds every service in order and starts the transports; [`create_server`] is one
//! transport's app (the unix socket's or the remote HTTP one) over the shared [`Services`].
//!
//! The 6550 lines are split by concern: `start` (boot and shutdown), `services` (the shared services and the ports route tests stub),
//! `server` + `auth_gate` (the app, its bearer hook and the streams a revoked session closes), `routes/*` (one file per API area),
//! and the file-level helpers `launch_env`, `usage_head`, `config_files`, `workspaces_meta`, `uploads` and `web_assets`.
mod auth_gate;
mod config_files;
mod launch_env;
mod routes;
mod server;
mod services;
mod start;
mod uploads;
mod usage_head;
mod web_assets;
mod workspaces_meta;

pub use launch_env::{ClaudeLaunchOptions, build_agent_launch_env};
pub use server::{CreateServerOptions, ResolvedPaths, ServerMode, create_server};
pub use services::{
    AgentAccountHomes, AgentChatRoutes, AgentProfiles, BrowserTabs, ChatThreadUsage, DesktopTabs, EventBus, GitAccounts, RegistryRoutes,
    ReloadHttp, Services, StorageServices, TodoLists, UsageReadings, UsageTokens,
};
pub use start::{RunningDaemon, StartDaemonOptions, StopDaemon, parse_appdir, start_daemon};
pub use usage_head::aggregate_worst_account_usage;

/// Hard ceiling on a single /api/fs/raw read: the in-memory + in-app download limit for binary preview.
const RAW_MAX_BYTES: i64 = 100 * 1024 * 1024;

/// This process's daemon id: one per run, the same on both transports.
fn daemon_id() -> String {
    thread_local!(static ID: String = rt::crypto::random_uuid());
    ID.with(Clone::clone)
}

#[cfg(test)]
#[path = "health_route_test.rs"]
mod health_route_test;
#[cfg(test)]
#[path = "http_routing_test.rs"]
mod http_routing_test;
#[cfg(test)]
mod testing;
