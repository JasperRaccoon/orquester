//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/ReasoningSummary.ts

crate::string_enum! {
    /// A summary of the reasoning performed by the model. This can be useful for
    /// debugging and understanding the model's reasoning process.
    /// See https://platform.openai.com/docs/guides/reasoning?api-mode=responses#reasoning-summaries
    pub enum ReasoningSummary {
        Auto = "auto",
        Concise = "concise",
        Detailed = "detailed",
        None = "none",
    }
}
