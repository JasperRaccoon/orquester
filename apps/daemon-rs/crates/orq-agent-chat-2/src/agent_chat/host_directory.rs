//! Port of apps/daemon/src/agent-chat/host-directory.ts
//!
//! Host updates (spec 2026-11-01 P2.4 R24): which agent host serves a thread.
//!
//! During an update the daemon talks to more than one host: the **primary** (current code; every new thread and every non-thread
//! route) and up to `MAX_RETIRING_HOSTS` **retiring** hosts, each keeping the threads that were working when it retired until they
//! go idle. The supervisor owns that state and implements this trait; the routing client (`host_client.rs`) and the summary poll
//! read it, so no caller of the client has to know a second host exists.
use super::host_client::HostClient;
use async_trait::async_trait;
use std::rc::Rc;

rt::string_enum! {
    /// What a live host does for the daemon.
    pub enum HostRole { Primary = "primary", Retiring = "retiring" }
}

/// One live host the daemon can address.
#[derive(Clone)]
pub struct HostEndpoint {
    pub generation: i64,
    pub role: HostRole,
    /// A client bound to this host's own socket and token (an `AgentHostClient`): no routing.
    pub client: Rc<dyn HostClient>,
}

/// Which host serves what; used as `Rc<dyn HostDirectory>`.
#[async_trait(?Send)]
pub trait HostDirectory {
    /// The primary, or `None` while none is ready (a restart or a switch in progress: answer 503).
    fn primary(&self) -> Option<HostEndpoint>;
    /// Every live host, the primary first. The summary poll merges over these (P2.4 R25).
    fn hosts(&self) -> Vec<HostEndpoint>;
    /// The host a request about `thread_id` must go to: the retiring host that owns it, else the primary. Resolves only once no
    /// adoption of the thread is in flight (I2: release → adopt → the primary accepts commands), so a caller never reaches a host
    /// that does not own it yet. `None` when no host can serve it now (no primary).
    async fn host_for_thread(&self, thread_id: &str) -> rt::Result<Option<HostEndpoint>>;
    /// A host answered 409 `THREAD_NOT_OWNED` for `thread_id`: re-read ownership (and start or await the adoption that answer
    /// implies) before the caller retries once.
    async fn ownership_stale(&self, thread_id: &str, generation: i64) -> rt::Result<()>;
}

/// One host that is always the primary and owns every thread: the daemon's directory while only one host exists. Routing over it
/// is exactly a single-socket client. TS default generation: 0.
pub fn single_host_directory(client: Rc<dyn HostClient>, generation: i64) -> Rc<dyn HostDirectory> {
    Rc::new(SingleHost(HostEndpoint { generation, role: HostRole::Primary, client }))
}

struct SingleHost(HostEndpoint);
#[async_trait(?Send)]
impl HostDirectory for SingleHost {
    fn primary(&self) -> Option<HostEndpoint> {
        Some(self.0.clone())
    }
    fn hosts(&self) -> Vec<HostEndpoint> {
        vec![self.0.clone()]
    }
    async fn host_for_thread(&self, _thread_id: &str) -> rt::Result<Option<HostEndpoint>> {
        Ok(Some(self.0.clone()))
    }
    async fn ownership_stale(&self, _thread_id: &str, _generation: i64) -> rt::Result<()> {
        Ok(())
    }
}
