//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 162-194, 1211-1553): what only the transcript knows of a goal (goals
//! §6.1.4-5), and the throttled progress.
use super::ClaudeSession;
use super::state::TranscriptWalk;
use orq_adapter_claude_2::agent_host::adapters::claude::goal::{ClaudeTranscriptGoal, transcript_goal_from_last_row};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::GoalTranscriptRead;
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::{ClaudeGoalTranscriptChunk, ClaudeGoalTranscriptLast};
use orq_agent_host_boxes_1::agent_host::adapter::LogDetail;
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, is_unfinished_goal};
use rt::console::Logged;
use rt::{Result, time};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// One incremental read of the CLI's transcript for `goal_status` rows, or one set-point jump (goals §6.1.4). Local-file work of a turn's worth
/// of bytes; past this a stuck mount is given up on, like a background shell's tail.
const GOAL_TRANSCRIPT_READ_DEADLINE_MS: i64 = 5_000;

/// The resume scan reads a WHOLE transcript for its last `goal_status` row (goals §6.1.5), tens of megabytes on a long thread, so it gets longer.
const GOAL_TRANSCRIPT_SCAN_DEADLINE_MS: i64 = 30_000;

/// How long a stop waits for goal reads already in flight before `session.exited` goes out. A read that met the goal just before a stop would
/// otherwise be dropped: nothing may follow `session.exited`.
const GOAL_WORK_SETTLE_DEADLINE_MS: i64 = 5_000;

/// When a turn-end walk found no verdict, the transcript is read again after these delays, one after the other (~0.3 s and ~1.5 s after the turn
/// end).
///
/// The CLI writes a goal's met / impossible `goal_status` row only to its transcript, and an SDK session does NOT flush the transcript before
/// `result`: the hard flush is gated on `CLAUDE_CODE_EAGER_FLUSH` / `CLAUDE_CODE_IS_COWORK` (never set here: the chat spec keeps the Claude env to
/// `CLAUDE_CONFIG_DIR`), and the row is queued for the store's 100 ms write timer (2.1.280). Read at `result` alone, the verdict was missed and
/// the goal read "active" until the next turn ended.
const GOAL_VERDICT_REREAD_DELAYS_MS: [i64; 2] = [300, 1_200];

/// What [`ClaudeSession::check_goal_transcript`] is asked at.
pub(super) struct GoalTranscriptCheck {
    pub at_turn_end: bool,
    pub turn_id: Option<String>,
}

/// One piece of goal transcript work ([`ClaudeSession::queue_goal_work`]).
struct GoalWork<R, A, S> {
    label: &'static str,
    timeout_ms: i64,
    /// Runs when the piece's turn comes.
    read: R,
    apply: A,
    /// Runs last, whatever happened: applied, failed, timed out or skipped.
    settled: S,
}

impl ClaudeSession {
    /// The CLI session whose transcript is current: a fork or a re-init moves it.
    fn transcript_session_id(&self) -> Option<String> {
        self.normalizer.provider_session_id().or_else(|| self.resume_session_id.borrow().clone())
    }

    fn has_unfinished_goal(&self) -> bool {
        is_unfinished_goal(self.normalizer.goals.goal().as_ref())
    }

    /// `--resume` re-arms whatever goal the transcript's last `goal_status` row left running, and says nothing about it: compare that with the
    /// thread's goal once, now (goals §6.1.5). A new CLI session holds no goal at all, so a thread goal that a fresh start meets (a rewind to the
    /// very start, a lost cursor) is over.
    pub(super) fn reconcile_goal_on_start(self: &Rc<Self>) {
        if !self.started_from_cursor {
            self.emit(self.normalizer.reconcile_transcript_goal(&ClaudeTranscriptGoal::None, None));
            return;
        }
        let Some(session_id) = self.transcript_session_id() else { return };
        let epoch = self.normalizer.goal_epoch();
        let (transcript, id) = (self.goal_transcript.clone(), session_id.clone());
        self.queue_goal_work(GoalWork {
            label: "restore",
            timeout_ms: GOAL_TRANSCRIPT_SCAN_DEADLINE_MS,
            read: {
                let id = id.clone();
                move |_: &Rc<Self>| async move { transcript.read_last(&id).await }
            },
            apply: move |session: &Rc<Self>, found: Option<ClaudeGoalTranscriptLast>| {
                if let Some(found) = found {
                    return session.normalizer.reconcile_transcript_goal(&transcript_goal_from_last_row(found.row.as_ref()), Some(epoch));
                }
                if session.has_unfinished_goal() {
                    let message = format!(
                        "claude: the resumed transcript of thread {} is not there; its goal is left as the thread shows it",
                        session.thread_id
                    );
                    session.options.context.logger.debug(&message, Some(json!({ "sessionId": id }).into()));
                }
                Vec::new()
            },
            settled: |_: &Rc<Self>| {},
        });
        // A scan that failed or ran out of time placed nothing: reads then start at the tail, never at the first byte, where an earlier run of the
        // same goal may have been met. After a good scan this keeps its position.
        let transcript = self.goal_transcript.clone();
        self.queue_goal_work(GoalWork {
            label: "tail",
            timeout_ms: GOAL_TRANSCRIPT_READ_DEADLINE_MS,
            read: move |_: &Rc<Self>| async move { transcript.anchor_at_tail(&session_id).await },
            apply: |_: &Rc<Self>, _| Vec::new(),
            settled: |_: &Rc<Self>| {},
        });
    }

    /// Read what the transcript gained since the last read, after a `result` (`at_turn_end`) or an `active_goal: null`, while a goal is running
    /// (goals §6.1.4, §6.1.6). Whether background work was live, and which goal run this is, are taken NOW: by the time the read lands a task may
    /// have finished and the next goal may have been set.
    pub(super) fn check_goal_transcript(self: &Rc<Self>, input: GoalTranscriptCheck) {
        // A new walk reads on from where the last one stopped, so it supersedes a re-read still pending for an earlier turn end.
        self.cancel_verdict_reread();
        if self.closed.get() || !self.has_unfinished_goal() {
            return;
        }
        let background_live = !self.normalizer.live_tasks().is_empty();
        self.queue_transcript_walk(TranscriptWalk {
            session_id: self.transcript_session_id(),
            turn_id: input.turn_id,
            at_turn_end: input.at_turn_end,
            background_live,
            epoch: self.normalizer.goal_epoch(),
            reread: 0,
            // With background work live the CLI skipped the evaluation: no verdict is coming for this turn end.
            awaits_verdict: input.at_turn_end && !background_live,
        });
    }

    /// Walks run ONE at a time, in the order they were asked for. A walk queues its next chunk only once its current one has landed, so two turn
    /// ends close together used to interleave on the goal chain (the first walk's next chunk behind the second walk's first), and a row one walk
    /// read was stamped with the OTHER turn's id, and the older walk's final phase could land after the newer one's.
    fn queue_transcript_walk(self: &Rc<Self>, walk: TranscriptWalk) {
        let walk = Rc::new(walk);
        if self.transcript_walking.replace(true) {
            self.transcript_walks_waiting.borrow_mut().push_back(walk);
            return;
        }
        self.queue_transcript_chunk(walk);
    }

    /// A walk is over: start the next one asked for (which reads on from here, so it supersedes any re-read of this one) or, with none waiting,
    /// re-read later for a verdict this walk did not find yet.
    fn transcript_walk_ended(self: &Rc<Self>, walk: &TranscriptWalk) {
        let next = self.transcript_walks_waiting.borrow_mut().pop_front();
        if let Some(next) = next {
            self.queue_transcript_chunk(next);
            return;
        }
        self.transcript_walking.set(false);
        self.schedule_verdict_reread(walk);
    }

    /// Whether `walk` may still find its verdict: the goal is unfinished and the walk's epoch still current (no stdout goal news since).
    fn verdict_may_come(&self, walk: &TranscriptWalk) -> bool {
        !self.closed.get() && walk.epoch == self.normalizer.goal_epoch() && self.has_unfinished_goal()
    }

    /// Read the transcript again after the next of [`GOAL_VERDICT_REREAD_DELAYS_MS`], for a verdict the CLI had not written yet when `walk` looked
    /// (goals §6.1.4). Bounded, and only while it can still come ([`Self::verdict_may_come`]) and the turn end evaluated at all. The walk the
    /// re-read queues is stamped with the turn that ended, judges no phase (the turn end already did), and goes through the same serialised walks.
    fn schedule_verdict_reread(&self, walk: &TranscriptWalk) {
        let Some(delay) = GOAL_VERDICT_REREAD_DELAYS_MS.get(walk.reread) else { return };
        if !walk.awaits_verdict || !self.verdict_may_come(walk) {
            return;
        }
        self.cancel_verdict_reread();
        let (me, walk) = (self.me.clone(), walk.clone());
        let timer = time::set_timeout(*delay, move || {
            let Some(session) = me.upgrade() else { return };
            session.verdict_reread_timer.take();
            if session.verdict_may_come(&walk) {
                session.queue_transcript_walk(TranscriptWalk { at_turn_end: false, reread: walk.reread + 1, ..walk });
            }
        });
        self.verdict_reread_timer.replace(Some(timer));
    }

    pub(super) fn cancel_verdict_reread(&self) {
        if let Some(timer) = self.verdict_reread_timer.take() {
            timer.clear();
        }
    }

    /// One chunk of a transcript walk (goals §6.1.4): one `read_new`, its position committed and its rows applied together, and the next chunk
    /// queued behind it while the transcript has more. Each chunk is its own bounded step, so a delta too big for one deadline still finishes. The
    /// turn-end phase is judged once, after the last chunk: "still unmet" needs every row. A goal (re)started meanwhile ends the walk (its epoch
    /// moved), and so does a chunk that could not be read: the next turn end reads on from the last position committed.
    ///
    /// A walk whose epoch has moved by the time a chunk STARTS ends without reading at all: the rows it would consume belong to what came after
    /// that stdout news, and a read it then discarded would commit their position, so the next walk would never see them.
    fn queue_transcript_chunk(self: &Rc<Self>, walk: Rc<TranscriptWalk>) {
        let continued = Rc::new(Cell::new(false));
        let (reading, applying, continues) = (walk.clone(), walk.clone(), continued.clone());
        self.queue_goal_work(GoalWork {
            label: "read",
            timeout_ms: GOAL_TRANSCRIPT_READ_DEADLINE_MS,
            // `None`: stale, ended without reading. `Some(None)`: no transcript.
            read: move |session: &Rc<Self>| {
                let current = reading.epoch == session.normalizer.goal_epoch();
                let transcript = session.goal_transcript.clone();
                async move {
                    if !current {
                        return Ok(None);
                    }
                    match &reading.session_id {
                        Some(session_id) => transcript.read_new(session_id).await.map(Some),
                        None => Ok(Some(None)),
                    }
                }
            },
            apply: move |session: &Rc<Self>, chunk: Option<Option<ClaudeGoalTranscriptChunk>>| {
                let Some(chunk) = chunk else { return Vec::new() };
                if chunk.is_none() {
                    let message = format!("claude: no transcript to read the goal of thread {} from", session.thread_id);
                    let session_id = applying.session_id.clone().map_or(Logged::Undefined, Logged::from);
                    session.options.context.logger.debug(&message, Some(LogDetail::Fields(vec![("sessionId", session_id)])));
                }
                let chunk = chunk.unwrap_or_default();
                let more = chunk.more && applying.epoch == session.normalizer.goal_epoch();
                // Without the file the verdict is unknown, but the phase is not: with background work live the CLI did not evaluate at all.
                let read = GoalTranscriptRead {
                    turn_id: applying.turn_id.clone(),
                    background_live: applying.background_live,
                    at_turn_end: applying.at_turn_end && !more,
                    epoch: Some(applying.epoch),
                };
                let events = session.normalizer.apply_goal_transcript_rows(&chunk.rows, read);
                if more {
                    continues.set(true);
                    session.queue_transcript_chunk(applying);
                }
                events
            },
            settled: move |session: &Rc<Self>| {
                if !continued.get() {
                    session.transcript_walk_ended(&walk);
                }
            },
        });
    }

    /// A goal (re)started: judge it by rows written from here on (goals §6.1.4).
    pub(super) fn mark_goal_set_point(self: &Rc<Self>) {
        let Some(session_id) = self.transcript_session_id().filter(|_| !self.closed.get()) else { return };
        let transcript = self.goal_transcript.clone();
        self.queue_goal_work(GoalWork {
            label: "set-point",
            timeout_ms: GOAL_TRANSCRIPT_READ_DEADLINE_MS,
            read: move |_: &Rc<Self>| async move { transcript.mark_set_point(&session_id).await },
            apply: |_: &Rc<Self>, _| Vec::new(),
            settled: |_: &Rc<Self>| {},
        });
    }

    /// One piece of goal transcript work, after every piece before it, and never before the caller is done with the frame at hand. The read is
    /// bounded; the normaliser is only touched once it has landed, so a read that outlived its deadline changes nothing (and moves no read
    /// position: `abandon_pending`). A failure is a debug line, never an error (§6.1.4).
    fn queue_goal_work<T, F, R, A, S>(self: &Rc<Self>, work: GoalWork<R, A, S>)
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static,
        R: FnOnce(&Rc<Self>) -> F + 'static,
        A: FnOnce(&Rc<Self>, T) -> Vec<RuntimeEvent> + 'static,
        S: FnOnce(&Rc<Self>) + 'static,
    {
        let (this, before) = (self.clone(), self.goal_work.borrow().clone());
        let done = rt::spawn(async move {
            if before.is_settled() {
                rt::promise::after_microtasks(1).await;
            } else {
                before.await;
            }
            let GoalWork { label, timeout_ms, read, apply, settled } = work;
            this.run_goal_work(label, timeout_ms, read, apply).await;
            settled(&this);
        });
        self.goal_work.replace(done);
    }

    async fn run_goal_work<T: Clone + 'static, F: Future<Output = Result<T>> + 'static>(
        self: &Rc<Self>,
        label: &str,
        timeout_ms: i64,
        read: impl FnOnce(&Rc<Self>) -> F,
        apply: impl FnOnce(&Rc<Self>, T) -> Vec<RuntimeEvent>,
    ) {
        if !self.goal_output_open.get() {
            return;
        }
        let transcript = self.goal_transcript.clone();
        let deadline = DeadlineOptions::new(format!("claude/goal/{label}"), timeout_ms).on_timeout(move || transcript.abandon_pending());
        match with_deadline(read(self), deadline).await {
            Ok(result) => {
                if self.goal_output_open.get() {
                    let events = apply(self, result);
                    self.emit(events);
                }
            }
            Err(error) => {
                let message = format!("claude: the goal transcript {label} for thread {} failed", self.thread_id);
                self.options.context.logger.debug(&message, Some(json!({ "error": error.message() }).into()));
            }
        }
    }

    /// Flush the throttled `progress` at `due_at_ms` (epoch ms).
    pub(super) fn schedule_goal_flush(self: &Rc<Self>, due_at_ms: i64) {
        if self.closed.get() || self.goal_flush_timer.borrow().is_some() {
            return;
        }
        let me = self.me.clone();
        let timer = time::set_timeout((due_at_ms - self.now_ms()).max(0), move || {
            let Some(session) = me.upgrade() else { return };
            session.goal_flush_timer.take();
            if session.closed.get() || !session.goal_output_open.get() {
                return;
            }
            match session.normalizer.goals.pending_progress_due_at_ms() {
                // The window moved on since this timer was set: wait for its end.
                Some(due) if due > session.now_ms() => session.schedule_goal_flush(due),
                _ => session.emit(session.normalizer.flush_goal_progress()),
            }
        });
        self.goal_flush_timer.replace(Some(timer));
    }

    /// Let goal work already under way land before `session.exited` does, ALL of it: a walk queues its next chunk only when the last one lands, so
    /// the chain grows while it is being awaited, and the verdict of a goal run (well over 1 MiB of transcript since its set point) sits in the
    /// walk's LAST chunk. The chain is re-awaited until it stops changing, all within one budget; nothing new is queued meanwhile (the session is
    /// closed), only the rest of walks begun before the stop.
    pub(super) async fn settle_goal_work(&self) {
        // `session.exited` never goes out within the call that began the teardown.
        rt::promise::after_microtasks(1).await;
        let deadline = time::monotonic_ms() + GOAL_WORK_SETTLE_DEADLINE_MS as f64;
        loop {
            let work = self.goal_work.borrow().clone();
            let remaining = deadline - time::monotonic_ms();
            if remaining <= 0.0 {
                return;
            }
            let waited = work.clone();
            let settled = with_deadline(
                async move {
                    waited.await;
                    Ok(())
                },
                DeadlineOptions::new("claude/goal/settle", remaining as i64),
            );
            // A read stuck past its own deadline and this one never holds a stop.
            if settled.await.is_err() || self.goal_work.borrow().ptr_eq(&work) {
                return;
            }
        }
    }
}
