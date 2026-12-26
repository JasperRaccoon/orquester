//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadSortKey.ts

crate::string_enum! {
    pub enum ThreadSortKey {
        CreatedAt = "created_at",
        UpdatedAt = "updated_at",
        RecencyAt = "recency_at",
        SectionPosition = "section_position",
    }
}
