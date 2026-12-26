//! Port of apps/daemon/src/boxes/lends/index.ts
//!
//! Lending managed accounts to boxes (lending spec 2026-11-03). `service.rs`: records, resolving, install, every way a lend ends; `keeper.rs`: one
//! lend's login kept current; `routes.rs`: the account-lend routes.
pub mod keeper;
pub mod routes;
pub mod service;
pub mod testing;

pub use routes::register_account_lend_routes;
pub use service::{AccountLendError, AccountLends, has_active_lend};
