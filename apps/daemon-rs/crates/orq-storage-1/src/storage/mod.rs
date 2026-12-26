//! `src/storage/`: host storage scans (gdu), the treemap query, and the guarded delete/rename/download.
pub mod action_routes;
pub mod errors;
pub mod export_parser;
pub mod gdu;
pub mod guard;
pub mod routes;
pub mod scan_service;
pub mod store;
pub mod tree;
pub mod types;
pub mod volumes;
