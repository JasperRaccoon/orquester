//! orq-agent-host-server-1: port of 2 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/server/`: the unix-socket HTTP API the daemon proxies. Its event stream and host-local routes are in
/// `orq-agent-host-index-1`, re-exported here as TS's barrel does.
pub mod agent_host {
    pub mod server;
}
