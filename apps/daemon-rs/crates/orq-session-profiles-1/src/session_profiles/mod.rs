//! `src/session-profiles/`: the on-disk profile store, a profile's portable `.zip`, the Knowledge Graph's reads of the profiles, Grok's launch
//! contribution and the per-agent sections of a prepared directory's `manifest.json`.
pub mod contributions;
pub mod export;
pub mod knowledge;
pub mod manifest;
pub mod store;
