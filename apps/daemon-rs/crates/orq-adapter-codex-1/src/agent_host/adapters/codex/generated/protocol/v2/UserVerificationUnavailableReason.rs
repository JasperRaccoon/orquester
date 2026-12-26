//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/protocol/v2/UserVerificationUnavailableReason.ts

crate::string_enum! {
    pub enum UserVerificationUnavailableReason {
        CredentialMissing = "credentialMissing",
        BiometricsUnavailable = "biometricsUnavailable",
        ProviderUnavailable = "providerUnavailable",
    }
}
