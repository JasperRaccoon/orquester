//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookTrustStatus.ts

crate::string_enum! {
    pub enum HookTrustStatus {
        Managed = "managed",
        Untrusted = "untrusted",
        Trusted = "trusted",
        Modified = "modified",
    }
}
