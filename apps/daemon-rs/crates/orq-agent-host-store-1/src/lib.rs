//! orq-agent-host-store-1: port of 12 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the thread store, and the orchestration leaves that say which threads this host may write and what a dead process left.
/// The store's `files` and `raw_log` are in `orq-agent-host-support-1`.
pub mod agent_host {
    pub mod orchestration {
        pub mod leftover_work;
        pub mod ownership;
        pub mod resume;
        pub mod retire;
        pub mod version_gate;
    }
    pub mod store;
}

/// The one test file here of a module of another crate (`orq-mcp-tools-3`): it reads the tool over this store's windows.
#[cfg(test)]
#[path = "mcp/tools/output_test.rs"]
mod output_test;
