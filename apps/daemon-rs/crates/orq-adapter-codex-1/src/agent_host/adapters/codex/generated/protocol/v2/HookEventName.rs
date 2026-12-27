//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookEventName.ts

crate::string_enum! {
    pub enum HookEventName {
        PreToolUse = "preToolUse",
        PermissionRequest = "permissionRequest",
        PostToolUse = "postToolUse",
        PreCompact = "preCompact",
        PostCompact = "postCompact",
        SessionStart = "sessionStart",
        SessionEnd = "sessionEnd",
        UserPromptSubmit = "userPromptSubmit",
        SubagentStart = "subagentStart",
        SubagentStop = "subagentStop",
        Stop = "stop",
        Interrupt = "interrupt",
    }
}
