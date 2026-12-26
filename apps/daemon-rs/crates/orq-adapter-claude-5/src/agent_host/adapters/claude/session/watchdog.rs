//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 2849-2910): the liveness watchdog (§3.1).
use super::ClaudeSession;
use orq_agent_host_support_2::agent_host::support::deadline::TURN_LIVENESS_WINDOWS;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeErrorClass;
use rt::time;
use std::rc::Rc;

impl ClaudeSession {
    pub(super) fn note_activity(&self) {
        self.last_activity_ms.set(self.now_ms());
        self.has_open_tool.set(!self.normalizer.live_tasks().is_empty());
    }

    pub(super) fn start_watchdog(&self) {
        self.clear_watchdog();
        self.last_activity_ms.set(self.now_ms());
        self.schedule_watchdog();
    }

    /// No goal window here, on purpose (goals §5.2 widens only the host's watchdog): a Claude goal turn ends whenever its evaluation is deferred,
    /// so it is never silent for longer than an ordinary turn.
    fn liveness_window_ms(&self) -> i64 {
        if self.has_open_tool.get() { TURN_LIVENESS_WINDOWS.active_tool_ms } else { TURN_LIVENESS_WINDOWS.idle_ms }
    }

    fn schedule_watchdog(&self) {
        let me = self.me.clone();
        let timer = time::set_timeout(self.liveness_window_ms(), move || {
            if let Some(session) = me.upgrade() {
                session.check_liveness();
            }
        });
        self.watchdog.replace(Some(timer));
    }

    pub(super) fn clear_watchdog(&self) {
        if let Some(timer) = self.watchdog.take() {
            timer.clear();
        }
    }

    fn check_liveness(self: &Rc<Self>) {
        self.watchdog.take();
        if self.closed.get() || self.normalizer.turn_state().is_none() {
            return;
        }
        // Paused entirely while an approval or a user-input request is pending: a turn waiting on a human is not a stalled turn (§3.1).
        if !self.pending_approvals.borrow().is_empty() || !self.pending_user_inputs.borrow().is_empty() {
            self.schedule_watchdog();
            return;
        }
        let window = self.liveness_window_ms();
        if self.now_ms() - self.last_activity_ms.get() < window {
            self.schedule_watchdog();
            return;
        }
        let minutes = rt::num::round_i64(window as f64 / 60_000.0);
        let reason = format!("Claude produced no activity for {minutes} minutes; the turn was cancelled.");
        self.emit(vec![self.normalizer.error(&reason, RuntimeErrorClass::ProviderError, None, None)]);
        self.stop(Some(&reason)).detach();
    }
}
