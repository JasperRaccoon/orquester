//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts (lines 162-194, 1211-1553): what only the transcript knows of a goal (goals
//! §6.1.4-5), and the throttled progress.
use super::ClaudeSession;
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

impl ClaudeSession {
    /// Read what the transcript gained since the last read, after a `result` (`at_turn_end`) or an `active_goal: null`, while a goal is running
    /// (goals §6.1.4, §6.1.6). Whether background work was live, and which goal run this is, are taken NOW: by the time the read lands a task may
    /// have finished and the next goal may have been set.
    pub(super) fn check_goal_transcript(self: &Rc<Self>, input: GoalTranscriptCheck) {
        todo!()
    }

    /// A goal (re)started: judge it by rows written from here on (goals §6.1.4).
    pub(super) fn mark_goal_set_point(self: &Rc<Self>) {
        todo!()
    }

    /// Flush the throttled `progress` at `due_at_ms` (epoch ms).
    pub(super) fn schedule_goal_flush(self: &Rc<Self>, due_at_ms: i64) {
        todo!()
    }
}
