//! The host processes: tokens, sockets, clients, launch environment, spawn, readiness and confirmed kills (`supervisor.ts`).
use super::{AgentHostEnvInput, AgentHostSupervisor};
use crate::agent_chat::host_client::AgentHostClient;
use indexmap::IndexMap;
use std::rc::Rc;

impl AgentHostSupervisor {
    /// The token the primary's client authenticates with. `None` before the first adoption/spawn.
    pub fn current_token(&self) -> Option<String> {
        self.tokens.borrow().get(&self.primary_generation.get()).cloned()
    }

    /// Every live host's token: the primary's and each retiring one's. A host calls back on the daemon's socket with its own (design
    /// 2026-10-14 §1.1), so each must be accepted. Never logged.
    pub fn host_tokens(&self) -> Vec<String> {
        todo!()
    }

    /// The plain client of host `generation`: its own socket and token, no routing. What the adapters probe, stop, retire and adopt
    /// through, and each [`HostEndpoint::client`](crate::agent_chat::host_directory::HostEndpoint).
    pub fn client_for(&self, generation: i64) -> Rc<AgentHostClient> {
        todo!()
    }

    /// The primary's plain client, for the global calls a pending restart makes (the goal hold).
    pub fn primary_client(&self) -> Rc<AgentHostClient> {
        self.client_for(self.primary_generation.get())
    }

    /// Pids the `/api/system/processes/kill` guard must refuse (§3.1 "Kill guard"): every host. With tmux the host lives in the
    /// `orqsvc-` service session the guard already excludes; without it the host is a plain daemon child and would otherwise be a
    /// legal target. **Provider children stay legal targets**: only the host itself is protected.
    pub fn protected_pids(&self) -> Vec<i64> {
        todo!()
    }
}

/// The explicit launch environment of §8: the host inherits `TMPDIR`, `NPM_CONFIG_PREFIX`, `PATH` and `HOME` **by explicit copy**,
/// never by spreading the daemon's own environment, which holds push and daemon secrets.
///
/// `PATH` is the SESSION path: the host resolves provider binaries the user installed into `~/.local/bin`, `~/.npm-global/bin` and
/// friends, exactly as a terminal tab would.
pub fn build_agent_host_env(input: &AgentHostEnvInput) -> IndexMap<String, String> {
    todo!()
}
