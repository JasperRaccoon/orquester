//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/HookSource.ts

crate::string_enum! {
    pub enum HookSource {
        System = "system",
        User = "user",
        Project = "project",
        Mdm = "mdm",
        SessionFlags = "sessionFlags",
        Plugin = "plugin",
        CloudRequirements = "cloudRequirements",
        CloudManagedConfig = "cloudManagedConfig",
        LegacyManagedConfigFile = "legacyManagedConfigFile",
        LegacyManagedConfigMdm = "legacyManagedConfigMdm",
        Unknown = "unknown",
    }
}
