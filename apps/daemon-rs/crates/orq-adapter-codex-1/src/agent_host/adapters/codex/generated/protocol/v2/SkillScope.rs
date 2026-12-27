//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/SkillScope.ts

crate::string_enum! {
    pub enum SkillScope {
        User = "user",
        Repo = "repo",
        System = "system",
        Admin = "admin",
    }
}
