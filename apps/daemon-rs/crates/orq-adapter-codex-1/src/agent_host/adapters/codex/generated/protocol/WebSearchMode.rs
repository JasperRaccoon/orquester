//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/WebSearchMode.ts

crate::string_enum! {
    pub enum WebSearchMode {
        Disabled = "disabled",
        Cached = "cached",
        Indexed = "indexed",
        Live = "live",
    }
}
