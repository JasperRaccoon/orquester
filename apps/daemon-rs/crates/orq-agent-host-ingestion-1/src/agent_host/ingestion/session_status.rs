//! Port of apps/daemon/src/agent-host/ingestion/session-status.ts
//!
//! Runtime session/turn lifecycle → `thread.session-set` (spec §5.1).
//!
//! `session.*`, `thread.started`, the turn lifecycle and `runtime.error` all fold onto one [`ThreadSessionState`]. The turn itself is
//! settled **by the fold from session status**, not by `turn.completed`: leaving `running` for `idle`/`ready` settles it `completed`, for
//! `stopped` `interrupted`, for `error` `failed`. That keeps a late checkpoint or diff from extending the recorded duration.
//!
//! There is no `interrupted` session status: §5.1 folds it into `stopped`.
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeEvent, RuntimeEventType, ThreadSessionState};

/// Whether the event moves the session state machine.
pub const fn is_session_lifecycle_event(event: &RuntimeEvent) -> bool {
    matches!(
        event.event_type(),
        RuntimeEventType::SessionStarted
            | RuntimeEventType::SessionStateChanged
            | RuntimeEventType::SessionExited
            | RuntimeEventType::ThreadStarted
            | RuntimeEventType::TurnStarted
            | RuntimeEventType::TurnCompleted
            | RuntimeEventType::TurnAborted
            | RuntimeEventType::RuntimeError
    )
}

/// What [`next_session_state`] folds.
#[derive(Clone, Copy, Debug)]
pub struct NextSessionStateInput<'a> {
    /// One [`is_session_lifecycle_event`] accepts; any other keeps the previous status and active turn.
    pub event: &'a RuntimeEvent,
    /// What ingestion last emitted for the thread, or the head after a host restart.
    pub previous: &'a ThreadSessionState,
}

/// Fold one lifecycle event onto the previous session state: what `thread.session-set` carries.
pub fn next_session_state(input: NextSessionStateInput<'_>) -> ThreadSessionState {
    let _ = input;
    todo!()
}

/// Whether two session states are the same fact, `next` being [`next_session_state`] of `event` over `previous`. Claude's CLI emits ~3
/// `system/status` frames per turn whose only value is `"requesting"`, so without this every turn writes three identical
/// `thread.session-set` rows.
///
/// TS compares `resumeCursor` with `===`, which a [`serde_json::Value`] cannot answer for an object, so `event` does: an object or array
/// cursor a `session.started` brought (`payload.resume`) is a new reference and never the same, however equal; one carried over from
/// `previous` is the same. Primitive cursors compare by value.
pub fn same_session_state(previous: &ThreadSessionState, next: &ThreadSessionState, event: &RuntimeEvent) -> bool {
    let _ = (previous, next, event);
    todo!()
}
