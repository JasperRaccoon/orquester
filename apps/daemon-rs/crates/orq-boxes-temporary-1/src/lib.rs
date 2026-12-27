//! orq-boxes-temporary-1: port of 5 TypeScript modules (see plan/PORTMAP.tsv).
pub mod boxes {
    pub mod bootstrap {
        pub mod bootstrap;
    }
    /// `src/boxes/temporary/`. Its `index.ts` and `routes.ts` are in `orq-boxes-providers-1`.
    pub mod temporary {
        pub mod contract;
        pub mod project_forwards;
        pub mod testing;
        pub mod tools;
    }
}
