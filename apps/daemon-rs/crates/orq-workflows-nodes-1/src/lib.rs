//! orq-workflows-nodes-1: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/nodes/`: every block executor but the agent's (`orq-workflows-agent-3`) and the HTTP block's, which is in
    /// `orq-root-3` with the sandbox attempt runner.
    pub mod nodes;
}
