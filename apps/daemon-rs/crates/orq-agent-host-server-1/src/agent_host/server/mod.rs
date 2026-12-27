//! Port of apps/daemon/src/agent-host/server/index.ts
//!
//! Agent host: the server package (spec §6). [`http_server`] is the unix-socket HTTP API the daemon proxies; [`stream`] is the §6.3 long-lived
//! NDJSON response; [`extra_routes`] holds the two host↔daemon internals the shared route table does not carry.
pub mod http_server;

pub use http_server::{AgentHostServer, AgentHostServerOptions, create_agent_host_server};
pub use orq_agent_host_index_1::agent_host::server::extra_routes::{
    AgentHostPendingRequest, AgentHostThreadSummary, AgentHostThreadUsageLimits, AttachmentPathResponse, agent_host_extra_routes,
};
pub use orq_agent_host_index_1::agent_host::server::stream::{ThreadStream, ThreadStreamOptions, create_thread_stream};
pub use orq_agent_host_index_1::agent_host::server::{extra_routes, stream};
