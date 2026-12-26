//! Port of apps/daemon/src/agent-host/support/lifeline.fixture.ts
//!
//! A stand-in agent host for `lifeline_test.rs`: it starts one dummy CLI through the lifeline, `spawn_provider_child`
//! (`provider`) or the Claude SDK hook (`claude`), prints `spawned <pid>`, and then lives until the test kills it. In
//! `graceful` mode the dummy exits by itself first and the fixture prints `released` once the watcher has exited.
//!
//! The binary `lifeline_fixture` of this crate runs it.

/// The whole process, given `[mode, dummy script for /bin/sh -c, fifo path (the dummy's $0)]`. Never returns.
///
/// It starts the runtime itself: `graceful` needs a pipe the dummy and its watcher inherit at fd 4, and that fd must be taken
/// before the runtime opens its own.
pub fn main(args: &[String]) -> ! {
    todo!()
}
