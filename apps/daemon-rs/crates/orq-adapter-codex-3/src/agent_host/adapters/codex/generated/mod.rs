//! Port of apps/daemon/src/agent-host/adapters/codex/_generated/index.ts
//!
//! Barrel for the generated `codex app-server` protocol bindings: `CodexProtocol::v2::ThreadStartParams` as in TS, and the method
//! catalogue of `meta`.
pub mod protocol;
pub use self::protocol as CodexProtocol;
pub use orq_adapter_codex_2::agent_host::adapters::codex::generated::meta::{self, *};
