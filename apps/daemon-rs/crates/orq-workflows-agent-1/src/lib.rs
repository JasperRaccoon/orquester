//! orq-workflows-agent-1: port of 7 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/agent/`: which account an agent block runs on and what it is sent. The rest is in `orq-workflows-agent-2` and `-3`.
    pub mod agent;
}
