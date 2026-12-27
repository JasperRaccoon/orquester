//! orq-workflows-triggers-1: port of 5 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/triggers/`: the schedule trigger, the git trigger poller, and their clock.
    pub mod triggers {
        pub mod clock;
        pub mod git_poller;
        pub mod repo_resolve;
        pub mod scheduler;
        pub mod test_support;
    }
}
