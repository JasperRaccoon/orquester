//! orq-desktops-automation-1: port of 11 TypeScript modules (see plan/PORTMAP.tsv).
pub mod desktops {
    pub mod action_log;
    pub mod action_request;
    pub mod automation {
        pub mod engine;
        pub mod keys;
        pub mod screenshot;
        pub mod types;
    }
    pub mod automation_service;
    pub mod automation_testing;
    pub mod control;
    pub mod errors;
    pub mod screenshots;
}
