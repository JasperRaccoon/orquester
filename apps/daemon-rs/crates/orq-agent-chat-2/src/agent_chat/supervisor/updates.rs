//! Host updates (spec 2026-11-01 Phase 2, `supervisor.ts`): the switch, the retiring hosts, adoption, and who serves a thread.
//!
//! State: one primary (`primary_generation`) and up to `MAX_RETIRING_HOSTS` retiring hosts (`retiring`). An update moves the primary
//! through `switching` (retire → spawn the next generation → promote, or unretire on failure); each retiring host is polled until it
//! owns nothing (exit), dies (adopt what it owned), or reaches the cap (stop, adopt). Every thread a retiring host stops owning is
//! adopted by the primary before any request for it reaches the primary (`adoptions`, `host_for_thread`).
use super::AgentHostSupervisor;
use crate::agent_chat::host_directory::{HostDirectory, HostEndpoint};
use async_trait::async_trait;

#[async_trait(?Send)]
impl HostDirectory for AgentHostSupervisor {
    /// The primary, or `None` while none is ready: a restart, or an update's switch.
    fn primary(&self) -> Option<HostEndpoint> {
        todo!()
    }

    /// The primary (when ready) first, then every retiring host: the old primary mid-switch too.
    fn hosts(&self) -> Vec<HostEndpoint> {
        todo!()
    }

    /// The host `thread_id`'s requests go to: the retiring host that owns it, else the primary, once no switch and no adoption of it
    /// is in flight (I2). `None` when no host can serve it within 20 s (no primary, or an adoption still failing): the caller
    /// answers 503.
    async fn host_for_thread(&self, thread_id: &str) -> rt::Result<Option<HostEndpoint>> {
        todo!()
    }

    /// Every retiring host's owned set is re-read: one that released the thread before our poll saw it has it adopted now, and a
    /// thread none of them still owns is the primary's to adopt. A thread a retiring host still lists, or that cannot be re-read, is
    /// never moved on a 409 alone (I1). Either way the adoption is awaited (bounded) before the caller retries once.
    async fn ownership_stale(&self, thread_id: &str, _generation: i64) -> rt::Result<()> {
        todo!()
    }
}
