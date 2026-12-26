//! Port of apps/daemon/src/machines/routes.ts
//!
//! The machines routes (`machine_routes`, tailnet machines spec §4.1, §4.2, §4.8), on both transports (the bearer hook gates remote HTTP like every
//! other route).
//!
//! Who asks is the request's server-stamped principal: `user` is the owner and sees every machine; any other principal (an agent chat's tools, an
//! external MCP client) sees only machines visible to agents (never Hidden, never the daemon host, never one with every use off) — a machine hidden
//! from it answers 404 `MACHINE_NOT_FOUND` exactly like an unknown id — and may only wake, and only a Free-use machine (an Ask-first one is 403
//! `MACHINE_APPROVAL_REQUIRED`: `wake_machine` wakes it after the owner's card, through [`wake_approved_for_agent`], which no HTTP route reaches).
//! Policy changes, pairing and removal are the owner's (403 `MACHINE_OWNER_ONLY`).
use super::registry::MachineRegistry;
use async_trait::async_trait;
use fastify::Fastify;
use orq_api_5::api_pkg::{MachineSummary, RemoveByoMachineResponse, RestartMachineResponse, WakeMachineResponse};
use orq_contracts_1::mcp::daemon_api_contract::DaemonOutcome;
use rt::console::Logger;
use rt::{LocalBoxFuture, Result};
use std::rc::Rc;

/// What removal needs from the box service.
#[async_trait(?Send)]
pub trait MachineRemoval {
    /// Unpair a paired machine (`ByoMachines::remove`): uninstall, revoke, delete the record. Only `uninstalled` is read.
    async fn remove_box(&self, box_id: &str) -> Result<RemoveByoMachineResponse>;
    /// Every bring-your-own box id now (to find the one "Pair over SSH" created).
    fn byo_box_ids(&self) -> Vec<String>;
    /// Whether the Ephemeral AI VMs plugin is on (pairing needs it).
    fn pairing_enabled(&self) -> bool;
}

/// What [`register_machine_routes`] serves.
#[derive(Clone)]
pub struct MachineRoutesDeps {
    pub registry: Rc<MachineRegistry>,
    pub boxes: Rc<dyn MachineRemoval>,
    /// Restart a paired machine through its `orq-agent` (`restart.rs`); absent: restart is unavailable.
    pub restart: Option<Rc<dyn Fn(MachineSummary) -> LocalBoxFuture<'static, Result<RestartMachineResponse>>>>,
    /// Only `error` is used (default: `console`).
    pub logger: Option<Rc<dyn Logger>>,
}

/// The wake `wake_machine` runs after the owner approved its card for an Ask-first machine: a daemon-internal call
/// (`DaemonApi::machine_wake_approved`, in-process only), never an HTTP route, so no caller can skip the card by calling the route. The machine must
/// still be one the chat may see.
pub async fn wake_approved_for_agent(registry: &MachineRegistry, machine_id: &str, thread_id: &str) -> Result<DaemonOutcome<WakeMachineResponse>> {
    todo!()
}

/// Register every machines route.
pub fn register_machine_routes(app: &Fastify, deps: MachineRoutesDeps) {
    todo!()
}
