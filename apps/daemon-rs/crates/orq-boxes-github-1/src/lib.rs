//! orq-boxes-github-1: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    /// `src/boxes/broker/`: the agent token broker (spec 2026-10-19 boxes §7).
    pub mod broker {
        #[allow(clippy::module_inception)]
        pub mod broker;
        pub mod credentials;
        pub mod register;
        pub mod testing;
    }
    /// `src/boxes/github/`: the Blacksmith control repo. `blacksmith-setup.ts` and `oidc.ts` are in other crates.
    pub mod github {
        pub mod control_repo;
        pub mod device_cache;
        pub mod fake_github;
        pub mod workflow_template;
    }
}
