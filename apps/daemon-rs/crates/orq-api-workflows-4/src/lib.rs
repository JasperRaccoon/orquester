//! orq-api-workflows-4: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod workflows {
        pub mod agent_catalog;
        pub mod outcomes;
        #[cfg(test)]
        mod test_support;
        pub mod validate;
    }
}
