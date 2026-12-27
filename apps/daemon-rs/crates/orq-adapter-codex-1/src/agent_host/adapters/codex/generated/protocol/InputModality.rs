//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/InputModality.ts

crate::string_enum! {
    /// Canonical user-input modality tags advertised by a model.
    pub enum InputModality {
        Text = "text",
        Image = "image",
        Audio = "audio",
    }
}
