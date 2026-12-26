//! Goals across a deploy (goals §5.5, §5.7): the resumes a handover owes after the gate, and the hold a deploy's drain asks for
//! (orchestrator.ts 8184–8460, 8884–9332).
use super::state::*;
use super::*;
use orq_agent_host_boxes_1::agent_host::adapter::GoalCommandResult;

rt::string_enum! {
    /// Why this host lets go of a held goal ([`Core::release_held_goal`]).
    pub(crate) enum GoalReleaseReason { Lease = "lease", Idle = "idle" }
}

impl Core {
    /// This host is stopping, or `/stop` marked its threads: a resume still owed keeps its mark for the next host.
    pub(crate) fn host_stopping(self: &Rc<Self>) -> bool {
        self.stopped.get() || self.handover_started.get()
    }

    /// Resume every thread in [`Core::goal_resume_pending`], chained on [`Core::goal_resumes`]. Only once the gate is open.
    pub(crate) fn start_goal_resumes(self: &Rc<Self>) {
        todo!()
    }

    /// One thread's session resumed WITHOUT a turn: the provider continues the goal by itself. A held goal is set going first.
    pub(crate) async fn resume_goal_session(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        todo!()
    }

    /// Goals §5.7: set the goal a previous host held going again, or say it could not be.
    pub(crate) async fn resume_held_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: Option<&Rc<dyn AgentAdapter>>) -> Result<()> {
        todo!()
    }

    /// One `goal.status` row with the [`GOAL_HELD_FOR_UPDATE_KEY`] flag. A failure is logged.
    pub(crate) fn append_goal_hold_row(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, summary: &str) -> Promise<()> {
        todo!()
    }

    /// The row that takes back the hold's promise ([`GOAL_RESUME_FAILED_SUMMARY`]).
    pub(crate) fn append_goal_resume_failed(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Promise<()> {
        todo!()
    }

    /// The session resumed for a goal is closed again: the user or a stop came first.
    pub(crate) async fn stop_resumed_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    /// Drops the resume mark of a thread this host could not load, straight on `meta.json`. A failure is logged.
    pub(crate) async fn clear_goal_resume_mark_on_disk(self: &Rc<Self>, thread_id: &str) {
        todo!()
    }

    pub(crate) fn hold_continuing_goals(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {

        todo!()
    }

    /// Release each held goal that has sat idle behind other work for `GOAL_HOLD_IDLE_MS`.
    pub(crate) fn let_go_of_idle_holds(self: &Rc<Self>, now_ms: i64) {
        todo!()
    }

    /// The adapter to pause the thread's goal through, when there is one to hold now.
    pub(crate) fn holdable_goal_adapter(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Option<Rc<dyn AgentAdapter>> {
        todo!()
    }

    /// Mark, then pause, on the thread's effect queue. A pause that did not land takes its mark back.
    pub(crate) fn hold_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, adapter: &Rc<dyn AgentAdapter>) -> Promise<()> {
        todo!()
    }

    /// The pause landed: held from here on, whatever changed while the provider answered. One row says why the goal stopped.
    pub(crate) async fn complete_hold(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        todo!()
    }

    /// A pause that did not land: the mark set before it asked goes again.
    pub(crate) async fn unmark_unheld_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        todo!()
    }

    /// A pause the hold stopped waiting for (its deadline expired) that lands after all is adopted as a hold, on the thread's effect queue, unless the
    /// thread is held already, the user acted on its goal during the lease, or it is gone.
    pub(crate) fn adopt_late_pause(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, pausing: Promise<Result<GoalCommandResult>>) {
        todo!()
    }

    /// (Re)arm the lease's clock.
    pub(crate) fn arm_goal_hold_timer(self: &Rc<Self>, ms: i64) {
        todo!()
    }

    /// The lease ran out (or a retirement ended): every goal this host holds is let go of.
    pub(crate) fn check_goal_hold_lease(self: &Rc<Self>) {
        todo!()
    }

    /// Set a goal this host held going again; a failure says so on the timeline.
    pub(crate) async fn release_held_goal(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, why: GoalReleaseReason) -> Result<()> {
        todo!()
    }

    /// The held thread's session, started again when it is gone, before its goal is resumed.
    pub(crate) async fn resume_held_session(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<()> {
        todo!()
    }

    pub(crate) fn resume_goal_sessions_after_handover(self: &Rc<Self>, thread_ids: &[String]) -> Promise<Result<Vec<String>>> {

        todo!()
    }

    /// The user acted on the goal (a `/goal`, a message, a Stop): the hold and its mark go, and it is not held again this lease. True when it was held.
    pub(crate) fn release_goal_hold_for_user(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> bool {
        todo!()
    }
}
