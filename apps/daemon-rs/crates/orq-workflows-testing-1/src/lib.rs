//! orq-workflows-testing-1: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod workflows {
    /// `src/workflows/testing/`: the engine's neighbours in memory, an engine wired to them, and the triggers' manual clock.
    pub mod testing {
        pub mod fakes;
        pub mod harness;
        pub mod manual_trigger_clock;
    }

    #[cfg(test)]
    mod test_kit;
    #[cfg(test)]
    mod engine_fixes_test;
    #[cfg(test)]
    mod engine_gates_test;
    #[cfg(test)]
    mod engine_inputs_test;
    #[cfg(test)]
    mod engine_loops_test;
    #[cfg(test)]
    mod engine_outcomes_test;
    #[cfg(test)]
    mod engine_parked_test;
    #[cfg(test)]
    mod engine_resume_test;
    #[cfg(test)]
    mod engine_test;
    #[cfg(test)]
    mod expression_preview_test;
    #[cfg(test)]
    mod notifier_test;
    #[cfg(test)]
    mod nodes {
        mod nodes_test;
    }
    #[cfg(test)]
    mod services_test;
    #[cfg(test)]
    mod summary_test;
    #[cfg(test)]
    mod loops {
        mod state_test;
    }
}
