//! orq-secrets-1: port of 4 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/secrets/`: Secrets management (the named secrets store, the runs that receive them, the owner's routes and the daemon wiring).
pub mod secrets {
    pub mod routes;
    pub mod runs;
    pub mod service;
    pub mod wiring;
}
