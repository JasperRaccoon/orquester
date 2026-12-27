//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 2917-3031): the liveness watchdog (§3.1), 10 minutes with no activity,
//! widened to 30 while a tool call is open.
use super::{CodexInterruptOptions, CodexSession};
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_agent_host_support_2::agent_host::support::deadline::TURN_LIVENESS_WINDOWS;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoalStatus, RuntimeEventBody, RuntimeWarningPayload};
use rt::time::{now_ms, set_timeout};
use std::rc::Rc;

impl CodexSession {
    /// The window in force right now: **10 minutes with no activity, widened to 30 while a tool call is open** (§3.1, stated there and nowhere else).
    fn liveness_window_ms(&self) -> i64 {
        if !self.live_tasks.borrow().is_empty() || !self.normaliser.open_item_ids().is_empty() {
            TURN_LIVENESS_WINDOWS.active_tool_ms
        } else {
            TURN_LIVENESS_WINDOWS.idle_ms
        }
    }

    /// Nothing for this watchdog to watch: no turn, a card open, or an active goal.
    ///
    /// A turn waiting on a human is not a stalled turn, and a watchdog that ignored that would cancel every request the user left open over lunch
    /// (§3.1). While the thread's goal is active, the HOST's turn watchdog owns its turns: a 60-minute window, and an interrupt that pauses the goal.
    /// This one's interrupt pauses nothing, so firing it would only make Codex continue the goal in a new turn: it stands down entirely, and takes the
    /// turn back the moment the goal is no longer active (fix round 1, ruling 2).
    fn liveness_stands_down(&self) -> bool {
        self.active_turn_id.borrow().is_none() || self.has_liveness_pause() || self.goal_status() == Some(AgentGoalStatus::Active)
    }

    /// Arm the watchdog, sleeping on the REMAINING window rather than restarting a timer on every frame: a turn produces hundreds of deltas and a timer
    /// per delta is pure churn. Activity only moves `last_activity_at`; the timer re-arms itself for whatever is left.
    pub(super) fn arm_liveness_watchdog(&self) {
        self.disarm_liveness_watchdog();
        if self.liveness_stands_down() {
            return;
        }
        let remaining = (self.last_activity_at.get() + self.liveness_window_ms() - now_ms()).max(50);
        let me = self.me.clone();
        let timer = set_timeout(remaining, move || {
            if let Some(session) = me.upgrade() {
                session.liveness_expired();
            }
        });
        self.liveness_timer.replace(Some(timer.unref()));
    }

    fn liveness_expired(self: &Rc<Self>) {
        self.liveness_timer.take();
        // Re-check the pause immediately before cancelling. A goal that went active while we slept stands this watchdog down too. Or activity landed while
        // we slept, or a tool opened and widened the window: sleep on the remainder instead of cancelling.
        let window = self.liveness_window_ms();
        if self.liveness_stands_down() || now_ms() - self.last_activity_at.get() < window {
            self.arm_liveness_watchdog();
            return;
        }
        let minutes = (window + 30_000) / 60_000;
        let message = format!("No Codex activity for {minutes} minutes; stopping the turn.");
        let turn_id = self.active_turn_id.borrow().clone();
        let payload = RuntimeWarningPayload { message, detail: None, reason: None, resets_at: None };
        self.emit(RuntimeEventDraft { turn_id, ..RuntimeEventDraft::new(RuntimeEventBody::RuntimeWarning(payload)) });
        // The interrupt is best effort; the turn is settled either way.
        self.interrupt_turn(None, CodexInterruptOptions::default()).detach();
    }

    pub(super) fn disarm_liveness_watchdog(&self) {
        if let Some(timer) = self.liveness_timer.take() {
            timer.clear();
        }
    }

    /// Paused entirely while an approval or user-input request is pending (§3.1).
    fn has_liveness_pause(&self) -> bool {
        !self.pending_approvals.borrow().is_empty() || !self.pending_user_inputs.borrow().is_empty()
    }

    /// A goal that stopped being active hands a running turn back: arm the watchdog when it is not (the arm itself declines while the goal, or a pending
    /// request, still holds it).
    pub(super) fn refresh_liveness_watchdog(&self) {
        if self.active_turn_id.borrow().is_some() && self.liveness_timer.borrow().is_none() {
            self.arm_liveness_watchdog();
        }
    }

    pub(super) fn disarm_if_idle(&self) {
        if self.has_liveness_pause() {
            self.disarm_liveness_watchdog();
        } else {
            self.arm_liveness_watchdog();
        }
    }

    /// The deadline does not start until the protocol has produced observable progress (§3.1), which is exactly what this stamp records.
    pub(super) fn note_activity(&self) {
        self.last_activity_at.set(now_ms());
        self.refresh_liveness_watchdog();
    }
}
