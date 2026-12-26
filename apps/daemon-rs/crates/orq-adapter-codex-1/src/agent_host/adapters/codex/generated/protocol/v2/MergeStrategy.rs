//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/MergeStrategy.ts

crate::string_enum! {
    pub enum MergeStrategy {
        Replace = "replace",
        Upsert = "upsert",
    }
}
