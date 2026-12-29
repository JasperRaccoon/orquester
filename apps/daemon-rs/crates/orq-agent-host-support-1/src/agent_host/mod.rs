//! The agent host's daemon wire and its dependency-free support modules (`apps/daemon/src/agent-host`).
pub mod daemon_request;
pub mod host_protocol;
pub mod store;
pub mod support;

#[cfg(test)]
mod two_hosts_test;
