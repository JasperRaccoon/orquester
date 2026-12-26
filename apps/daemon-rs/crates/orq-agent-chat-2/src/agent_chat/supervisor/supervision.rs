//! Boot adoption, the health tick, manual restarts and the end of supervision (`supervisor.ts`).
use super::{AgentHostSupervisor, SupervisorInitOptions};
use rt::Promise;

impl AgentHostSupervisor {
    /// Boot adoption: the five cases of §3.1, in order:
    ///   1. probe the socket with the token;
    ///   2. healthy and the same protocol version → adopt;
    ///   3. healthy but a version mismatch → adopt, then drain-restart;
    ///   4. the socket answers but rejects the token → foreign; log, never kill;
    ///   5. nothing answers → spawn, poll READINESS (not just the socket), adopt.
    ///
    /// Queued at the call, awaited or not.
    pub fn init(&self, options: SupervisorInitOptions) -> Promise<rt::Result<()>> {
        todo!()
    }

    /// Runtime supervision, driven by the daemon's 15 s unref'd interval. Queued at the call, awaited or not.
    pub fn check_health(&self) -> Promise<rt::Result<()>> {
        todo!()
    }

    /// The §6.3 `POST /api/agent-host/stop`: ask the host to write continuation markers and drain, then restart it. The new
    /// instance id, or `None` when the replacement never reached readiness. Queued at the call, awaited or not.
    ///
    /// It never asks for an agent goals §5.7 hold: a manual stop restarts at once, and the host's `/stop` writes the §5.5 resume
    /// marks that carry a continuing goal across it.
    ///
    /// Host updates (spec 2026-11-01 P2.4 R30): with hosts retiring, it ends each of them at once, as the retirement cap would, and
    /// restarts the primary only when it is stale or not healthy: first, so the threads it adopts land on the new one.
    pub fn restart_now(&self) -> Promise<rt::Result<Option<String>>> {
        todo!()
    }

    /// Daemon shutdown. Under tmux the host is deliberately LEFT RUNNING (the point of §3.1), so this only stops supervising. The
    /// no-tmux direct children are killed: they die with the daemon regardless.
    pub fn stop(&self) {
        todo!()
    }
}
