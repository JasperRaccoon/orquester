//! orq-adapters-2: port of 1 TypeScript module (see plan/PORTMAP.tsv): the table of the five provider adapters. What the adapters share is in
//! `orq-adapters-1`; each provider is in its own crates.
pub mod agent_host {
    pub mod adapters;
    /// Tests of `src/agent-host/ingestion/`, here because they need the adapters.
    #[cfg(test)]
    mod ingestion {
        mod fold_integration_test;
    }
}
