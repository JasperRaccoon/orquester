//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CyberAccessProgram.ts

crate::string_enum! {
    /// Requested cyber treatment for a ChatGPT-authenticated Codex turn.
    /// Authorization and model-tier restrictions remain server-owned.
    pub enum CyberAccessProgram {
        Standard = "standard",
        DaybreakBlue = "daybreakBlue",
        DaybreakRed = "daybreakRed",
    }
}
