//! orq-agent-host-ingestion-2: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the stateful half of runtime-event ingestion. The pure half is `orq-agent-host-ingestion-1`.
pub mod agent_host {
    pub mod ingestion;
}
