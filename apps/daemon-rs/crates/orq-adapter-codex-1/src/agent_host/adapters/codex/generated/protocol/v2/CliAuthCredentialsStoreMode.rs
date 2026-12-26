//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CliAuthCredentialsStoreMode.ts

crate::string_enum! {
    pub enum CliAuthCredentialsStoreMode {
        File = "file",
        Keyring = "keyring",
        Auto = "auto",
        Ephemeral = "ephemeral",
    }
}
