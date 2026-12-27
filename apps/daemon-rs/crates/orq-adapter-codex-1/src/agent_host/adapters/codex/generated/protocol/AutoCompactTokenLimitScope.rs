//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/AutoCompactTokenLimitScope.ts

crate::string_enum! {
    /// Selects which part of the active context is charged against
    /// `model_auto_compact_token_limit`.
    pub enum AutoCompactTokenLimitScope {
        Total = "total",
        BodyAfterPrefix = "body_after_prefix",
    }
}
