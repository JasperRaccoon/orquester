//! Port of agent host tests over a real server, a real store or a real tool host. One module per TS file.
mod common;
mod denials_unknown;
mod history_integration;
mod http_server;
mod mcp_apps_route;
mod mcp_host;
mod output_integration;
mod recording_orchestrator;
mod replay_cursors;
mod secret_redaction;
#[path = "session_profiles/integration.rs"]
mod session_profiles_integration;
mod v1_residual;
