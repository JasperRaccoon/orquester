//! orq-agent-profile-adapters-3: port of 4 TypeScript modules (see plan/PORTMAP.tsv): the agent profile's Codex adapter.
/// `src/agent-profile/`. The other adapters are in `orq-agent-profile-adapters-{1,2,4}`, `infra/` in `orq-agent-profile-infra-{1,2}`.
pub mod agent_profile {
    pub mod adapters {
        pub mod codex;
    }
}
