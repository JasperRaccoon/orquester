//! orq-workflows-agent-2: port of 2 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/agent/`: what a watched session says and what an unattended block does about it. The rest is in
    /// `orq-workflows-agent-1` and `-3`.
    pub mod agent;
}
