//! orq-agent-host-ingestion-1: port of 5 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the pure half of runtime-event ingestion. The stateful half is `orq-agent-host-ingestion-2`.
pub mod agent_host {
    pub mod ingestion {
        pub mod activities;
        pub mod coalesce;
        pub mod message_ids;
        pub mod session_status;
        pub mod text_boundary;
    }
}
