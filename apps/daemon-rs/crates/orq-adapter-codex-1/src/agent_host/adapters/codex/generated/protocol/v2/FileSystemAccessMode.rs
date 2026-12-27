//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/FileSystemAccessMode.ts

crate::string_enum! {
    pub enum FileSystemAccessMode {
        Read = "read",
        Write = "write",
        Deny = "deny",
    }
}
