//! Port of apps/daemon/src/agent-host/adapters/codex/seam-testing.ts
//!
//! Codex adapter, test support: the orchestrator seam. The real orchestrator and the real ingestion over the real Codex adapter and session, driving
//! the scripted mock `codex app-server` ([`super::testing`]), so a test reads what the HOST did with a frame (the rows in the log, the thread's
//! pending requests), not just what the adapter emitted.
use super::testing::{MockCodexServer, MockReceived, MockTurnScript};
use orq_agent_host_2::agent_host::orchestration::testing::FakeThreadStore;
use orq_agent_host_boxes_1::agent_host::adapter::AgentAdapter;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::Orchestrator;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, RuntimeEvent, ThreadActivityItem};
use rt::abort::AbortController;
use rt::events::Emitter;
use rt::{LocalBoxFuture, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// One teardown step of the calling test.
pub type Cleanup = Box<dyn FnOnce() -> LocalBoxFuture<'static, Result<()>>>;

/// The adapter's events the consumer is done with: an event counts as handled once the consumer asks for the next one. The orchestrator's loop awaits
/// all of an event's handling (`settle_stranded_questions` after a `turn.completed` included) before it pulls again, so a test waits on what the host
/// has DONE, not on a sleep.
#[derive(Default)]
struct Handled {
    events: RefCell<Vec<Rc<RuntimeEvent>>>,
    receipts: Emitter<Rc<RuntimeEvent>>,
}

/// One host with the Codex adapter over a mock peer. Used as `Rc<OrchestratedCodex>`; made by [`orchestrated_codex`].
pub struct OrchestratedCodex {
    pub orchestrator: Rc<dyn Orchestrator>,
    store: Rc<FakeThreadStore>,
    server: MockCodexServer,
    /// The real adapter with its stream counted in `handled`.
    adapter: Rc<dyn AgentAdapter>,
    handled: Rc<Handled>,
    abort: AbortController,
    /// `orchestrator.consume(adapter)`.
    consumed: Promise<()>,
    stopped: Cell<bool>,
}
impl OrchestratedCodex {
    /// The one thread's (`thread-1`) log, as the store holds it.
    pub fn log(&self) -> Vec<Rc<DomainEvent>> {
        todo!()
    }
    /// Every frame the mock peer received, in the order it read them.
    pub fn received(&self) -> Result<Vec<MockReceived>> {
        self.server.received()
    }
    /// Resolves once the host has handled an event that `matches` (already, or the next one).
    pub async fn wait_for_handled(&self, matches: impl Fn(&RuntimeEvent) -> bool) {
        todo!()
    }
    /// A round trip to the mock: it has read every frame sent before.
    pub async fn provider_barrier(&self) -> Result<()> {
        todo!()
    }
    /// Stops the adapter, then the host. A second call does nothing.
    pub async fn stop(&self) -> Result<()> {
        todo!()
    }
}

/// One host with the Codex adapter over a mock peer that runs `script` for every turn. `cleanups` is the calling test's teardown list, to be run
/// last first: the removal of the mock's temp dir and the host's stop are pushed there.
pub async fn orchestrated_codex(script: MockTurnScript, cleanups: &mut Vec<Cleanup>) -> Result<Rc<OrchestratedCodex>> {
    todo!()
}

/// The activity rows a log appended, in order.
pub fn activities_of(log: &[Rc<DomainEvent>]) -> Vec<ThreadActivityItem> {
    todo!()
}
