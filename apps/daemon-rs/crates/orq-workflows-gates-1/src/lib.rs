//! orq-workflows-gates-1: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/gates/`: the engine's gate records and parked runs. The pure rules, the prompts and the reviewer agent are in
    /// `orq-workflows-2`.
    pub mod gates;
}
