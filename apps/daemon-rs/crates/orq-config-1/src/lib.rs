//! orq-config-1: port of 7 TypeScript modules (see plan/PORTMAP.tsv).

pub mod config_pkg {
    pub mod agent_tools;
    pub mod boxes;
    pub mod glob;
    pub mod records;
    pub mod secret_files;
    pub mod session_profiles;
    pub mod workflows;

    #[cfg(test)]
    mod rewrite_test;
}
