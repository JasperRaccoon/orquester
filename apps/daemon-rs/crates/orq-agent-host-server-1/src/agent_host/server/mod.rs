//! Port of apps/daemon/src/agent-host/server/index.ts
//!
//! Agent host: the server package. [`http_server`] is the unix-socket HTTP API the daemon proxies; its long-lived
//! NDJSON response is `stream` of `orq-agent-host-index-1`; [`extra_routes`] holds the two host↔daemon internals the shared route table does not carry.
pub mod http_server;

pub use http_server::{AgentHostServer, AgentHostServerOptions, create_agent_host_server};
pub use orq_agent_host_index_1::agent_host::server::extra_routes;
pub use orq_agent_host_index_1::agent_host::server::extra_routes::{AgentHostPendingRequest, AgentHostThreadUsageLimits, agent_host_extra_routes};
