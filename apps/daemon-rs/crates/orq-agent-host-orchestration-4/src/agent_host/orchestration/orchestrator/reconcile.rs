//! §3.3's boot reconcile: an orphan settled or continued, stale turns and leftover work closed (orchestrator.ts 7853–8182, 8462–8784, 9723–9833).
use super::state::*;
use super::*;
use indexmap::IndexSet;
use orq_api_agent_chat_13::api_pkg::agent_chat::Turn;

impl Core {
    /// When the thread's log was last written (ISO).
    pub(crate) fn last_write_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> String {
        todo!()
    }

    /// When a crashed host's turn is settled at: its last sign of life, never now.
    pub(crate) fn crash_settle_at(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> String {
        todo!()
    }

    /// Settle the thread's turn as failed: an error row and an `error` session. `settled_at`: `None` is now.
    pub(crate) async fn settle_as_error(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, message: &str, settled_at: Option<&str>) -> Result<()> {
        todo!()
    }

    /// §3.4: settle a turn start queued longer ago than [`PENDING_TURN_GRACE_MS`]: its send never happened.
    pub(crate) async fn settle_stale_pending_turns(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    /// Some adapter has a session for the thread.
    pub(crate) fn has_live_session(self: &Rc<Self>, thread_id: &str) -> bool {
        todo!()
    }

    /// Closes the calls, tasks and requests the log still shows running that no process can end any more (`leftover_work_closings`).
    /// `running_turn_id` as `LeftoverWorkInput::running_turn_id`.
    pub(crate) async fn close_leftover_work(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        running_turn_id: Option<Option<&str>>,
    ) -> Result<()> {
        todo!()
    }

    /// A start row for each background shell a log from before those rows shows running (`legacy_launch_starts`).
    pub(crate) async fn record_legacy_launches(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    /// [`Self::record_legacy_launches`], then [`Self::close_leftover_work`]. A failure is logged.
    pub(crate) async fn repair_leftovers(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, running_turn_id: Option<Option<&str>>) {
        todo!()
    }

    /// The boot-time settle a thread the reconcile did not fold was spared, on its first load. A failure is logged.
    pub(crate) async fn settle_on_first_load(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        todo!()
    }

    pub(crate) fn reconcile(self: &Rc<Self>) -> Promise<()> {

        todo!()
    }

    /// One thread of [`Self::reconcile`], and an adopted one. `live`: the threads a provider session of this host serves, which it leaves alone.
    pub(crate) async fn reconcile_thread(self: &Rc<Self>, thread_id: &str, live: &IndexSet<String>) -> Result<()> {
        todo!()
    }
}

/// §3.3's orphan predicate: a turn was in flight, or a continuation was prepared and never sent, or an intentional stop marked a running turn that the
/// host's own teardown then settled ([`continues_settled_turn`]). One expression for both of its readers, the boot decision off `meta.json` (A1, `turns:
/// None`) and the full path off the folded state, so the two never disagree in the direction that drops a turn.
pub(crate) fn is_orphaned_head(head: &ThreadHead, turns: Option<&[Turn]>) -> bool {
    todo!()
}

/// How many automatic resumes in a row the thread's work already had after unexpected host stops.
pub(crate) fn prior_crash_attempts(head: &ThreadHead, turns: Option<&[Turn]>) -> i64 {
    todo!()
}

/// A turn started after `turn_id`.
pub(crate) fn has_later_turn(turns: Option<&[Turn]>, turn_id: &str) -> bool {
    todo!()
}

/// A turn was in flight when the head was written.
pub(crate) fn is_live_orphan(head: &ThreadHead) -> bool {
    todo!()
}

/// The marker names a turn the stop's own teardown settled, still the thread's latest.
pub(crate) fn continues_settled_turn(head: &ThreadHead, turns: Option<&[Turn]>) -> bool {
    todo!()
}
