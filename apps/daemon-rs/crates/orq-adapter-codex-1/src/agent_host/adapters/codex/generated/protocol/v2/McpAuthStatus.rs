//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpAuthStatus.ts

crate::string_enum! {
    pub enum McpAuthStatus {
        Unknown = "unknown",
        Unsupported = "unsupported",
        NotLoggedIn = "notLoggedIn",
        BearerToken = "bearerToken",
        OAuth = "oAuth",
    }
}
