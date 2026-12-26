//! Port of apps/daemon/src/agent-host/two-hosts.fixture.ts
//!
//! A stand-in agent host process for `two_hosts_test.rs` (host updates, spec 2026-11-01 P2.7): the real host (`start_agent_host`: store, index,
//! server, ingestion) with a scripted Claude adapter in place of the CLI. The generation, socket, token and foreign threads come from the
//! environment, exactly as the daemon passes them (`AGENT_HOST_ENV`).
//!
//! stdout, one JSON line each: `{ "ready": true }` once the gate is open, then `{ "call": kind, "threadId": … }` for every provider call the host
//! makes. stdin, one JSON line each: `{ "emit": RuntimeEvent }`, pushed onto the adapter's event stream as the provider's own.
//!
//! The binary `two_hosts_fixture` of this crate runs it.

/// The whole process, given `[appdir]`. Starts the runtime itself and never returns.
pub fn main(_args: &[String]) -> ! {
    todo!()
}
