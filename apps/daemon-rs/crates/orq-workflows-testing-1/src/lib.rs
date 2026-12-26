//! orq-workflows-testing-1: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/testing/`: the engine's neighbours in memory, an engine wired to them, and the triggers' manual clock.
    pub mod testing {
        pub mod fakes;
        pub mod harness;
        pub mod manual_trigger_clock;
    }
}
