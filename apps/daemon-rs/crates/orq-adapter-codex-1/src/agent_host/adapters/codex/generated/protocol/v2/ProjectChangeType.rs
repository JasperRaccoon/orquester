//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ProjectChangeType.ts

crate::string_enum! {
    pub enum ProjectChangeType {
        Created = "created",
        Updated = "updated",
        Deleted = "deleted",
    }
}
