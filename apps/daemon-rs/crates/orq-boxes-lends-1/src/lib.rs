//! orq-boxes-lends-1: port of 13 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/boxes/`: agent SSH, account lends, the tooling provisioner and the wiring of every box module.
pub mod boxes {
    pub mod agent_ssh;
    pub mod lends;
    /// `src/boxes/tooling/`. `types` and `install` are in `orq-boxes-sync-1`.
    pub mod tooling {
        pub mod cache;
        pub mod provisioner;
    }
    pub mod wiring;
}
