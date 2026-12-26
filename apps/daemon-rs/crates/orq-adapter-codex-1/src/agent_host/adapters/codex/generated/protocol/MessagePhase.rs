//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/MessagePhase.ts

crate::string_enum! {
    /// Classifies an assistant message as interim commentary or final answer text.
    ///
    /// Providers do not emit this consistently, so callers must treat `None` as
    /// "phase unknown" and keep compatibility behavior for legacy models.
    pub enum MessagePhase {
        Commentary = "commentary",
        FinalAnswer = "final_answer",
    }
}
