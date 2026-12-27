//! Port of apps/daemon/src/workflows/gates/launcher.ts
//!
//! Gates (spec 2026-11-10 §6.3): the launcher's queued message. The message is posted as a NEW turn only (`ifIdle`: refused, unrecorded,
//! while the chat works or waits for its user; never a steer), under a command id the gate persisted before the first post, so a re-post
//! after a restart is deduped by the host's receipt. While the chat is busy it waits for idle (event-driven, `wait_for_idle`), then posts
//! again under the same id.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatCommandName, TURN_NOT_IDLE};
use orq_chat_client_1::chat_client::{DaemonApi, SendCommandOptions, ToolError, send_command};
use orq_workflows_1::workflows::contracts::{Clock, WorkflowLogger};
use orq_workflows_2::workflows::run_context::sleep_until;
use orq_workflows_agent_2::workflows::agent::watch::{IdleWaitResult, WaitForIdleInput, wait_for_idle};
use rt::Result;
use rt::abort::AbortSignal;
use rt::date::Date;
use serde_json::json;
use std::rc::Rc;

/// How long to wait before posting again after the daemon answered HOST_UNAVAILABLE.
const RETRY_MS: f64 = 5_000.0;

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
    loop {
        if input.signal.aborted() {
            return Ok(LauncherDelivery::Cancelled);
        }
        if input.clock.now().get_time() >= input.until.get_time() {
            return Ok(LauncherDelivery::Timeout);
        }
        let body = json!({ "input": input.text, "interactionMode": "default", "ifIdle": true });
        let opts = SendCommandOptions { command_id: Some(input.command_id.clone()), ..SendCommandOptions::without_delay() };
        let Err(error) = send_command(&*input.api, &input.session_id, AgentChatCommandName::Turn, body, opts).await else {
            return Ok(LauncherDelivery::Delivered);
        };
        let Some(refusal) = error.downcast_ref::<ToolError>() else { return Err(error) };
        if refusal.code == TURN_NOT_IDLE.as_str() {
            let waited = wait_for_idle(WaitForIdleInput {
                api: input.api.clone(),
                session_id: input.session_id.clone(),
                clock: input.clock.clone(),
                signal: input.signal.clone(),
                until: input.until,
                logger: input.log.clone(),
            })
            .await;
            match waited {
                IdleWaitResult::Cancelled => return Ok(LauncherDelivery::Cancelled),
                IdleWaitResult::Closed => return Ok(LauncherDelivery::Closed),
                IdleWaitResult::Timeout => return Ok(LauncherDelivery::Timeout),
                IdleWaitResult::Idle => continue,
            }
        }
        if refusal.code == "HOST_UNAVAILABLE" || refusal.code == "INTERNAL" {
            if let Some(log) = &input.log {
                log.debug("gate launcher message: daemon unavailable, retrying", json!({ "code": refusal.code }));
            }
            let retry_at = Date::new(input.clock.now().get_time() + RETRY_MS);
            if !sleep_until(&input.clock, retry_at, &input.signal).await {
                return Ok(LauncherDelivery::Cancelled);
            }
            continue;
        }
        if refusal.code.ends_with("NOT_FOUND") {
            return Ok(LauncherDelivery::Closed);
        }
        return Ok(LauncherDelivery::Refused { message: refusal.message.clone() });
    }
}

#[cfg(test)]
#[path = "launcher_test.rs"]
mod launcher_test;
