//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/McpElicitationStringFormat.ts

crate::literal_enum! {
    pub enum McpElicitationStringFormat {
        Email = "email",
        Uri = "uri",
        Date = "date",
        DateTime = "date-time",
    }
}
