//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/CollabAgentTool.ts

crate::string_enum! {
    pub enum CollabAgentTool {
        SpawnAgent = "spawnAgent",
        SendInput = "sendInput",
        ResumeAgent = "resumeAgent",
        Wait = "wait",
        CloseAgent = "closeAgent",
        SendMessage = "sendMessage",
        FollowupTask = "followupTask",
        InterruptAgent = "interruptAgent",
        ListAgents = "listAgents",
    }
}
