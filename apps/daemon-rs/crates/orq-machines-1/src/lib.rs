//! orq-machines-1: port of 11 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/machines/`: the machines registry, its routes, pairing over SSH and restart. `ports` and `wake` are in `orq-boxes-service-2`.
pub mod machines {
    pub mod pairing;
    pub mod registry;
    pub mod restart;
    pub mod routes;
    pub mod store;
    pub mod tailscale_peers;
    pub mod wiring;
}

/// The one test file here of a module of another crate (`orq-boxes-temporary-1`): it reads the script's probes with `machines::pairing::probe`.
#[cfg(test)]
#[path = "boxes/bootstrap/bootstrap_test.rs"]
mod bootstrap_test;
