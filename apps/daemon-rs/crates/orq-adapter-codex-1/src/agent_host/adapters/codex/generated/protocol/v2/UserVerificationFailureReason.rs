//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationFailureReason.ts

crate::string_enum! {
    pub enum UserVerificationFailureReason {
        AuthenticationFailed = "authenticationFailed",
        Timeout = "timeout",
        ProviderError = "providerError",
        ServiceError = "serviceError",
    }
}
