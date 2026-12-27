//! orq-agent-profile-adapters-4: port of 5 TypeScript modules (see plan/PORTMAP.tsv): the agent profile's Grok adapter and the factory of
//! all four.
/// `src/agent-profile/`. The other adapters are in `orq-agent-profile-adapters-{1,2,3}`, `infra/` in `orq-agent-profile-infra-{1,2}`.
pub mod agent_profile {
    pub mod adapters;
}

/// `src/agent-isolation/`'s tests that read their TOML with this crate's `parse_toml`; what they test is in `orq-adapter-codex-3`.
#[cfg(test)]
mod agent_isolation {
    mod grok_test;
    mod runtime_settings_test;
}
