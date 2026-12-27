//! orq-adapter-opencode-2: port of 3 TypeScript modules (see plan/PORTMAP.tsv): OpenCode's version gate, provider snapshot and
//! scripted mock peer.
pub mod agent_host {
    pub mod adapters {
        pub mod opencode {
            #[cfg(test)]
            mod ruleset_test;
            pub mod semver;
            pub mod snapshot;
            pub mod testing {
                pub mod peer;
            }
        }
    }
}
