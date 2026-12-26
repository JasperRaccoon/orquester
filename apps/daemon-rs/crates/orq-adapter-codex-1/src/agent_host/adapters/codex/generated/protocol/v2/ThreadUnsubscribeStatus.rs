//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/ThreadUnsubscribeStatus.ts

crate::string_enum! {
    pub enum ThreadUnsubscribeStatus {
        NotLoaded = "notLoaded",
        NotSubscribed = "notSubscribed",
        Unsubscribed = "unsubscribed",
    }
}
