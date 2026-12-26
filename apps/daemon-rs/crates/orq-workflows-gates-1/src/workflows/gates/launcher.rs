//! Port of apps/daemon/src/workflows/gates/launcher.ts
//!
//! Gates (spec 2026-11-10 §6.3): the launcher's queued message. The message is posted as a NEW turn only (`ifIdle`: refused, unrecorded,
//! while the chat works or waits for its user; never a steer), under a command id the gate persisted before the first post, so a re-post
//! after a restart is deduped by the host's receipt. While the chat is busy it waits for idle (event-driven, `wait_for_idle`), then posts
//! again under the same id.
use orq_chat_client_1::chat_client::DaemonApi;
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use rt::Result;
use rt::abort::AbortSignal;
use rt::date::Date;
use std::rc::Rc;

/// How long to wait before posting again after the daemon answered HOST_UNAVAILABLE.
const RETRY_MS: i64 = 5_000;

/// What became of the message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LauncherDelivery {
    Delivered,
    Closed,
    Refused { message: String },
    Timeout,
    Cancelled,
}

/// [`deliver_to_launcher`]'s input.
#[derive(Clone)]
pub struct DeliverToLauncherInput {
    pub api: Rc<dyn DaemonApi>,
    pub session_id: String,
    pub command_id: String,
    pub text: String,
    pub clock: Rc<dyn Clock>,
    pub signal: AbortSignal,
    /// Give up then (the agent phase's deadline).
    pub until: Date,
    pub log: Option<Rc<dyn WorkflowLogger>>,
}

/// Posts the message once the chat is idle. Fails only on an error that is no `ToolError`.
pub async fn deliver_to_launcher(input: DeliverToLauncherInput) -> Result<LauncherDelivery> {
    todo!()
}
