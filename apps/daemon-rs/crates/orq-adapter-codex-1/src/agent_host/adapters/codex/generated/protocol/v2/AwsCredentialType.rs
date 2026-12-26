//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/AwsCredentialType.ts

crate::string_enum! {
    pub enum AwsCredentialType {
        AccessKeys = "accessKeys",
        BedrockApiKey = "bedrockApiKey",
    }
}
