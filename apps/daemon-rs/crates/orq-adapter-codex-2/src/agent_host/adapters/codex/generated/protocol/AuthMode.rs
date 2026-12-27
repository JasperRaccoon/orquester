//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/AuthMode.ts

orq_adapter_codex_1::string_enum! {
    /// Authentication mode for OpenAI-backed providers.
    pub enum AuthMode {
        Apikey = "apikey",
        Chatgpt = "chatgpt",
        ChatgptAuthTokens = "chatgptAuthTokens",
        Headers = "headers",
        AgentIdentity = "agentIdentity",
        PersonalAccessToken = "personalAccessToken",
        BedrockApiKey = "bedrockApiKey",
        BedrockAccessKeys = "bedrockAccessKeys",
    }
}
