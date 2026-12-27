//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1215-1643, 3384-3421): the thread's goal (goals §6.2).
use super::CodexSession;
use super::state::object;
use super::turns::{same_turn_settings, selected_option_of};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::ThreadGoalStatus;
use orq_adapter_codex_3::agent_host::adapters::codex::goal::{
    CODEX_GOAL_COMMAND_MS, CODEX_GOAL_SETTLE_MS, GOAL_AT_BUDGET_SUMMARY, GOAL_BUDGET_REACHED_SUMMARY, NO_GOAL_SUMMARY, NO_GOAL_TO_EDIT_SUMMARY,
    agent_goal_from_codex, codex_goal_carry, codex_goal_status_summary,
};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::{CodexPeer, CodexRpcError, describe_error};
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::{GoalUpdatedEventsOptions, goal_updated_events, presentable_error};
use orq_agent_host_boxes_1::agent_host::adapter::{GoalCommandOptions, GoalCommandResult, HostGoalCommand};
use orq_agent_host_support_2::agent_host::support::deadline::{
    AGENT_HOST_DEADLINES, DeadlineExceededError, DeadlineOptions, with_deadline,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentGoal, AgentGoalStatus, GoalUpdatedPayload, ModelSelection};
use rt::time::{now_ms, set_timeout};
use rt::{Deferred, Error, Promise, Result, json};
use serde_json::{Value, json};
use std::rc::Rc;

/// One deadline shared by every step of one goal operation (a `/goal` command, a pause, a carry), on the wall clock the timers run on.
struct GoalBudget {
    /// What an expiry names: the whole operation, not the request that ran out.
    label: String,
    total_ms: i64,
    /// Epoch ms.
    deadline_at: i64,
}

impl GoalBudget {
    fn new(label: impl Into<String>, total_ms: i64) -> Self {
        Self { label: label.into(), total_ms, deadline_at: now_ms() + total_ms }
    }
    fn remaining(&self) -> i64 {
        self.deadline_at - now_ms()
    }
    fn exceeded(&self) -> Error {
        DeadlineExceededError::new(self.label.clone(), self.total_ms).into()
    }
}

/// [`CodexSession::read_goal_reply`]'s answer.
struct GoalReply {
    /// What may be shown: the tracker's latest word when the reply is stale.
    goal: Option<AgentGoal>,
    /// The goal the reply itself carried; `None` for none, and for one this version cannot read.
    replied: Option<AgentGoal>,
}

/// Goals §6.2.3: a provider refusal reads in the provider's own words ("cannot update goal for thread …: no goal exists", "goals feature is
/// disabled"), not behind our `thread/goal/set failed:` prefix, and a JSON-string message is unwrapped (fixtures README obs. 13). Anything else (a
/// deadline, a closed transport) is already worded by us.
fn goal_command_error(error: Error) -> Error {
    match error.downcast_ref::<CodexRpcError>() {
        Some(refusal) => Error::new(presentable_error(&refusal.provider_message)),
        None => error,
    }
}

/// Codex refusing a goal update because the thread has no goal. Its message is the only thing that tells this refusal apart: every refusal is
/// `-32600` (fixtures README observations 13 and 23).
fn is_no_goal_refusal(error: &Error) -> bool {
    error.downcast_ref::<CodexRpcError>().is_some_and(|refusal| rt::re!(r"\bno goal exists\b", "i").test(&refusal.provider_message))
}

/// A command's answer in words.
fn said(summary: impl Into<String>) -> GoalCommandResult {
    GoalCommandResult { summary: summary.into(), not_paused: false }
}

/// `done`: nothing to say, the goal's own updates tell the story. Otherwise there was no goal.
fn done_or_no_goal(done: bool) -> GoalCommandResult {
    said(if done { "" } else { NO_GOAL_SUMMARY })
}

impl CodexSession {
    /// A host-parsed `/goal …` (goals §4.6, §5.1, §6.2.3), mapped onto `thread/goal/*` the way Codex's own TUI maps it. A provider refusal fails
    /// in the provider's own words.
    ///
    /// ONE deadline (`CODEX_GOAL_COMMAND_MS`) covers the whole command, so a wedged goal store cannot hold the thread's effect queue (Stop, the next
    /// turn) for a deadline per request. Within it the command first waits, briefly, for this home's goal to settle: a resume snapshot still on its
    /// way or a carry still landing (fix round 1).
    ///
    /// A `pause` skips that wait: pausing is idempotent, and a Stop's pause must never stall behind a snapshot that may not come, past the host's
    /// own `AGENT_HOST_DEADLINES.goal_pause_ms`. A model picked together with the command is applied before any goal request.
    ///
    /// The goal itself moves only through `thread.goal.updated` rows; the summary is text only for `status`, for a goal a command found missing (or,
    /// on `resume`, out of budget) and for a `clear` that found nothing to clear. A `resume` handed `only_if_paused` (the host's own, of a goal it
    /// held for a deploy, goals §5.7) sets the goal going only when Codex's reply to the `get` says `paused`, and otherwise answers `not_paused`
    /// with no text.
    pub fn goal_command(self: &Rc<Self>, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        let session = self.clone();
        rt::spawn(async move {
            let peer = session.require_peer()?;
            let thread_id = session.require_provider_thread_id()?;
            session.run_goal_command(&peer, &thread_id, command, options).await.map_err(goal_command_error)
        })
    }

    async fn run_goal_command(
        &self,
        peer: &CodexPeer,
        thread_id: &str,
        command: HostGoalCommand,
        options: GoalCommandOptions,
    ) -> Result<GoalCommandResult> {
        let kind = match &command {
            HostGoalCommand::Status => "status",
            HostGoalCommand::Set { .. } => "set",
            HostGoalCommand::Edit { .. } => "edit",
            HostGoalCommand::Pause => "pause",
            HostGoalCommand::Resume => "resume",
            HostGoalCommand::Clear => "clear",
        };
        let budget = GoalBudget::new(format!("codex /goal {kind}"), CODEX_GOAL_COMMAND_MS);
        if command != HostGoalCommand::Pause {
            self.goals_settled(CODEX_GOAL_SETTLE_MS.min(budget.remaining())).await;
        }
        self.apply_goal_model_selection(peer, thread_id, options.model_selection.as_ref(), &budget).await;
        Ok(match command {
            HostGoalCommand::Status => said(codex_goal_status_summary(self.read_goal(peer, thread_id, &budget).await?.as_ref())),
            HostGoalCommand::Set { objective } => {
                // Replacing a goal, unfinished or complete, is clear, then set, so the new one starts from zero rather than inheriting the old one's
                // tokens and time (goals §3.2, the TUI's own rule).
                if self.read_goal(peer, thread_id, &budget).await?.is_some() {
                    self.clear_goal(peer, thread_id, &budget).await?;
                }
                let params = json!({ "threadId": thread_id, "objective": objective, "status": ThreadGoalStatus::Active.as_str() });
                self.set_goal(peer, params, &budget).await?;
                said("")
            }
            HostGoalCommand::Edit { objective } => {
                // `set {objective}` with no goal would CREATE one, active: not what an edit asked for (fix round 1, ruling 1).
                if self.read_goal(peer, thread_id, &budget).await?.is_none() {
                    return Ok(said(NO_GOAL_TO_EDIT_SUMMARY));
                }
                self.set_goal(peer, json!({ "threadId": thread_id, "objective": objective }), &budget).await?;
                said("")
            }
            HostGoalCommand::Pause => {
                // Decided on the tracker's latest word, not a `get`: a Stop may be waiting on this. A goal at its budget stays there whatever is sent.
                if self.goal_status() == Some(AgentGoalStatus::BudgetLimited) {
                    return Ok(said(GOAL_AT_BUDGET_SUMMARY));
                }
                // Sent without a `get`: idempotent. A goal that is not there is Codex's refusal, answered like the rest.
                done_or_no_goal(self.set_goal_unless_missing(peer, thread_id, ThreadGoalStatus::Paused, &budget).await?)
            }
            HostGoalCommand::Resume => {
                let GoalReply { goal, replied } = self.read_goal_reply(peer, thread_id, &budget).await?;
                if options.only_if_paused {
                    // Goals §5.7, the host's own resume of a goal it held: decided on what Codex REPLIED, not on the tracker: a notification queued
                    // before the hold's pause (a progress flush still saying `active`) can have reached the tracker during the `get`, and the goal
                    // would stay paused for good. A goal going already, or one that ended, blocked or hit a limit meanwhile, is left as it is.
                    if replied.map(|goal| goal.status) != Some(AgentGoalStatus::Paused) {
                        return Ok(GoalCommandResult { summary: String::new(), not_paused: true });
                    }
                } else {
                    match goal.map(|goal| goal.status) {
                        None => return Ok(said(NO_GOAL_SUMMARY)),
                        Some(AgentGoalStatus::BudgetLimited) => return Ok(said(GOAL_BUDGET_REACHED_SUMMARY)),
                        Some(_) => {}
                    }
                }
                done_or_no_goal(self.set_goal_unless_missing(peer, thread_id, ThreadGoalStatus::Active, &budget).await?)
            }
            HostGoalCommand::Clear => done_or_no_goal(self.clear_goal(peer, thread_id, &budget).await?),
        })
    }

    /// The tracked goal's status.
    pub(super) fn goal_status(&self) -> Option<AgentGoalStatus> {
        self.goals.current().map(|goal| goal.status)
    }

    /// Goals §6.2.4: bounded at `AGENT_HOST_DEADLINES.goal_pause_ms` and never in the interrupt's way: a refusal or an expiry is logged and the
    /// interrupt goes out regardless. Awaited, because the pause must land before the interrupt does: pause-then-interrupt is ordered per thread
    /// (goals §3.2).
    pub(super) async fn pause_goal_before_interrupt(&self) {
        if self.goal_status() != Some(AgentGoalStatus::Active) {
            return;
        }
        let (Ok(peer), Ok(thread_id)) = (self.require_peer(), self.require_provider_thread_id()) else { return };
        let budget = GoalBudget::new("codex goal pause", AGENT_HOST_DEADLINES.goal_pause_ms);
        let params = json!({ "threadId": thread_id, "status": ThreadGoalStatus::Paused.as_str() });
        if let Err(error) = self.set_goal(&peer, params, &budget).await {
            self.log_warn("codex: could not pause the goal before interrupting", &goal_command_error(error));
        }
    }

    /// `thread/goal/get`. A stale reply (a notification observed since, or the resume snapshot not read yet) is never emitted, and the tracker's
    /// latest word is answered instead (#8615's stale re-emit, goals §6.2.5). Any other reply is observed: no notification follows a `get`, so a fold
    /// that fell behind the provider catches up only here.
    async fn read_goal(&self, peer: &CodexPeer, thread_id: &str, budget: &GoalBudget) -> Result<Option<AgentGoal>> {
        Ok(self.read_goal_reply(peer, thread_id, budget).await?.goal)
    }

    /// [`Self::read_goal`]'s answer, and the goal the reply itself carried: what Codex held as it answered. The two differ only when a notification
    /// was observed during the `get`, and that notification can be OLDER than the reply (goal notifications trail replies, fixtures README observation
    /// 23): the tracker's word is what may be emitted, but a decision about the goal as it stands (the host's conditional resume, goals §5.7) is
    /// taken on the reply.
    async fn read_goal_reply(&self, peer: &CodexPeer, thread_id: &str, budget: &GoalBudget) -> Result<GoalReply> {
        let sent_at = self.goals.notification_count();
        let response = self.goal_request(peer, "thread/goal/get", json!({ "threadId": thread_id }), budget).await?;
        let raw = response.get("goal").filter(|goal| !goal.is_null());
        let replied = raw.and_then(agent_goal_from_codex);
        if self.goals.is_stale(sent_at) {
            return Ok(GoalReply { goal: self.goals.current(), replied });
        }
        if raw.is_some() && replied.is_none() {
            // Refused rather than read as "no goal": a `set` would then skip the clear and edit a goal the user never saw.
            return Err(Error::new("codex answered with a goal this version cannot read"));
        }
        self.emit_goal(self.goals.responded(replied.clone(), sent_at));
        Ok(GoalReply { goal: replied.clone(), replied })
    }

    /// `thread/goal/set`. Its reply is NOT read for the goal: the set's own `thread/goal/updated` follows and says the same, while a notification
    /// queued before the set can trail the reply, so a goal read off the reply would be overwritten by an older state for a moment, a `paused` →
    /// `resumed` → `paused` flicker (fixtures README observation 23).
    async fn set_goal(&self, peer: &CodexPeer, params: Value, budget: &GoalBudget) -> Result<()> {
        self.goal_request(peer, "thread/goal/set", params, budget).await?;
        Ok(())
    }

    /// A status-only set, answered `false` when Codex refuses it for want of a goal ("cannot update goal for thread …: no goal exists", fixtures
    /// README observation 23), so `pause`/`resume` answer `No goal is set.` like every other command rather than an error row quoting the provider.
    ///
    /// No notification follows a refusal, so it is the only word that the thread has no goal: read like a `get` that found none. A fold that still
    /// shows one (the chip offering Pause on a goal that is gone) is cleared exactly as a `thread/goal/cleared` would clear it, unless a notification
    /// since has made the refusal stale.
    async fn set_goal_unless_missing(&self, peer: &CodexPeer, thread_id: &str, status: ThreadGoalStatus, budget: &GoalBudget) -> Result<bool> {
        let sent_at = self.goals.notification_count();
        match self.set_goal(peer, json!({ "threadId": thread_id, "status": status.as_str() }), budget).await {
            Ok(()) => Ok(true),
            Err(error) if is_no_goal_refusal(&error) => {
                self.emit_goal(self.goals.responded(None, sent_at));
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Goals §4.6 `GoalCommandOptions::model_selection`: Codex starts the goal's turns itself, on the thread's own settings, so a model picked
    /// together with the command must reach the thread BEFORE the goal request: the next turn the user sends would be too late.
    /// `thread/settings/update` sets them for subsequent turns, sticky like `turn/start`'s overrides (fixtures README observation 10), and is spelled
    /// the way `send_turn` spells those: the model always, effort and service tier when the selection names them.
    ///
    /// Only when the selection differs from the one this session last applied: model, effort or tier. Best-effort, inside the command's one deadline but
    /// never more than half of what is left of it, so a wedged update still leaves the goal request its turn: a refusal or an expiry is logged, the
    /// session keeps the model it has, and the command goes on.
    async fn apply_goal_model_selection(&self, peer: &CodexPeer, thread_id: &str, selection: Option<&ModelSelection>, budget: &GoalBudget) {
        let Some(selection) = selection.filter(|selection| !same_turn_settings(&self.model_selection.borrow(), selection)) else { return };
        let effort = selected_option_of(selection, "effort");
        let params = object([
            ("threadId", Some(thread_id.into())),
            ("model", Some(selection.model.clone().into())),
            ("effort", effort.clone().map(Value::from)),
            ("serviceTier", selected_option_of(selection, "serviceTier").map(Value::from)),
        ]);
        let half = GoalBudget::new(format!("{} (model)", budget.label), budget.remaining().div_euclid(2));
        match self.goal_request(peer, "thread/settings/update", params, &half).await {
            Ok(_) => {
                self.model_selection.replace(selection.clone());
                self.normaliser.note_thread_settings(&selection.model, effort.as_deref());
            }
            Err(error) => {
                let detail = json!({ "threadId": self.thread_id, "model": selection.model, "error": describe_error(&goal_command_error(error)) });
                self.options.context.logger.warn("codex: could not apply the model picked with /goal", Some(detail.into()));
            }
        }
    }

    /// `thread/goal/clear`: true when there was a goal to clear, whose `thread/goal/cleared` follows and is the row. With nothing to clear no
    /// notification comes, so that reply is the only word that the thread has no goal: the one clear reply that is read.
    async fn clear_goal(&self, peer: &CodexPeer, thread_id: &str, budget: &GoalBudget) -> Result<bool> {
        let sent_at = self.goals.notification_count();
        let response = self.goal_request(peer, "thread/goal/clear", json!({ "threadId": thread_id }), budget).await?;
        let cleared = json::get_bool(&response, &["cleared"]) == Some(true);
        if !cleared {
            self.emit_goal(self.goals.responded(None, sent_at));
        }
        Ok(cleared)
    }

    /// One request inside `budget`: it gets what is left of the operation's one deadline, and an expiry names the whole operation. An expiry fails the
    /// request WITHOUT killing the child: a goal store slow to answer is not a wedged turn, and killing the child would end the turn it is running.
    async fn goal_request(&self, peer: &CodexPeer, method: &str, params: Value, budget: &GoalBudget) -> Result<Value> {
        let timeout_ms = budget.remaining();
        if timeout_ms <= 0 {
            return Err(budget.exceeded());
        }
        let options = DeadlineOptions::new(budget.label.clone(), timeout_ms).signal(self.options.context.signal.clone());
        with_deadline(peer.request_raw(method, Some(params)), options)
            .await
            .map_err(|error| if error.is::<DeadlineExceededError>() { budget.exceeded() } else { error })
    }

    /// Resolves once this home's goal has settled ([`CodexGoalTracker::settled`]) or `timeout_ms` has passed, never fails: a snapshot that never comes
    /// (an unreadable goal store) must not fail the command, only stop delaying it. A reply the command then reads before the snapshot is stale.
    ///
    /// [`CodexGoalTracker::settled`]: orq_adapter_codex_3::agent_host::adapters::codex::goal::CodexGoalTracker::settled
    async fn goals_settled(&self, timeout_ms: i64) {
        if self.goals.settled() || timeout_ms <= 0 {
            return;
        }
        let waiter = Deferred::new();
        self.goal_settle_waiters.borrow_mut().push(waiter.clone());
        let settled = waiter.promise();
        let timer = set_timeout(timeout_ms, move || {
            waiter.resolve(());
        });
        settled.await;
        timer.clear();
    }

    /// Wake the waiting commands once settled, or all of them, when the session is gone.
    pub(super) fn release_goal_waiters(&self, force: bool) {
        if self.goal_settle_waiters.borrow().is_empty() || (!force && !self.goals.settled()) {
            return;
        }
        let waiters = self.goal_settle_waiters.take();
        for waiter in waiters {
            waiter.resolve(());
        }
    }

    pub(super) fn emit_goal(&self, payload: Option<GoalUpdatedPayload>) {
        for draft in goal_updated_events(payload, GoalUpdatedEventsOptions::default()) {
            self.emit(draft);
        }
        self.refresh_liveness_watchdog();
    }

    /// Goals §6.2.2: re-create, on this account's home, the unfinished goal the resume snapshot (or a fresh thread) says it does not know. Only once the
    /// thread is open (the snapshot can be read before the resume's own reply) and only once.
    pub(super) fn maybe_carry_goal(self: &Rc<Self>) {
        if self.provider_thread_id.borrow().is_none() {
            return;
        }
        if let Some(goal) = self.goals.take_carry() {
            let session = self.clone();
            rt::spawn(async move { session.carry_goal(goal).await }).detach();
        }
    }

    /// The carried goal comes back through its own `thread/goal/updated`, which the tracker names `restored` and which settles the carry.
    async fn carry_goal(&self, goal: AgentGoal) {
        let Err(error) = self.recreate_goal(&goal).await else { return };
        let error = goal_command_error(error);
        self.log_warn("codex: could not carry the goal to this account", &error);
        if self.exit_handled.get() || self.host_initiated_close.get() {
            // The session is gone, and nothing more belongs on its stream.
            return;
        }
        // The new home has no goal, so the thread's is cleared, and the user is told why rather than watching it vanish.
        self.warn("Could not carry this thread's goal over to the new account, so it was cleared.", Some(describe_error(&error).into()));
        self.emit_goal(self.goals.carry_failed());
        self.release_goal_waiters(false);
    }

    async fn recreate_goal(&self, goal: &AgentGoal) -> Result<()> {
        let peer = self.require_peer()?;
        let carry = codex_goal_carry(goal);
        let params = object([
            ("threadId", Some(self.require_provider_thread_id()?.into())),
            ("objective", Some(carry.objective.into())),
            ("status", Some(carry.status.as_str().into())),
            ("tokenBudget", carry.token_budget.map(Value::from)),
        ]);
        self.set_goal(&peer, params, &GoalBudget::new("codex goal carry", CODEX_GOAL_COMMAND_MS)).await
    }
}
