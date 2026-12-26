//! Host updates (spec 2026-11-01 P2.3): retire, release, adopt; then the drain and the stop (orchestrator.ts 9334–9641).
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_agent_host_store_1::agent_host::orchestration::retire::RetireLiveWork;

impl Core {
    /// What keeps a thread on a retiring host (R18): see [`RetireLiveWork`].
    pub(crate) fn retire_live_work(self: &Rc<Self>, thread_id: &str) -> Option<RetireLiveWork> {
        todo!()
    }

    /// Hold the thread's continuing goal for the adopting host, asked again only `RETIRE_RELEASE_BACKSTOP_MS` after a refusal.
    pub(crate) fn hold_goal_for_retire(self: &Rc<Self>, thread_id: &str) {
        todo!()
    }

    /// R19's release of one owned thread, on its effect queue behind everything it owes the provider: its live work checked once more, its provider session
    /// closed as a restart closes it (cursor kept), its session written `stopped`, its head and every queued write flushed, all while the thread is still
    /// owned, and only then dropped from memory. False when live work came back meanwhile.
    pub(crate) async fn release_thread(self: &Rc<Self>, thread_id: &str) -> Result<bool> {
        todo!()
    }

    /// Every thread an adapter has a session for, in adapter then session order.
    pub(crate) fn live_session_thread_ids(self: &Rc<Self>) -> IndexSet<String> {
        self.all_adapters().iter().flat_map(|(_, adapter)| adapter.list_sessions()).map(|session| session.thread_id).collect()
    }

    /// R17's last step, never awaited: the index brought up to the adopted thread's log from its cursor. A failure is logged.
    pub(crate) async fn catch_up_adopted_index(self: &Rc<Self>, thread_id: &str) {
        todo!()
    }

    pub(crate) fn adopt_thread(self: &Rc<Self>, thread_id: &str) -> Promise<Result<bool>> {

        todo!()
    }

    pub(crate) fn retire(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        todo!()
    }

    pub(crate) fn unretire(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        todo!()
    }

    /// Every queue flushed, twice over what a queue feeds. `final_`: the teardown's, which also releases what ingestion held back and starts no release.
    pub(crate) async fn drain(self: &Rc<Self>, final_: bool) -> Result<()> {
        todo!()
    }

    /// The first call runs [`Self::run_stop`]; every other waits for it.
    pub(crate) fn stop(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }

    pub(crate) async fn run_stop(self: &Rc<Self>) -> Result<()> {

        todo!()
    }
}
