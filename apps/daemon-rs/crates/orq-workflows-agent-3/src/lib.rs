//! orq-workflows-agent-3: port of 7 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/agent/`: the agent block's executor, its loop turns and reporting protocol, and the catalogue validation
    /// reads. The rest is in `orq-workflows-agent-1` and `-2` (and `create.rs` / `preview.rs` in `orq-mcp-7`).
    pub mod agent;
}
