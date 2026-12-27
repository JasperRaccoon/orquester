//! Port of apps/daemon/src/agent-host/ingestion/session-status.ts
//!
//! Runtime session/turn lifecycle → `thread.session-set` (spec §5.1).
//!
//! `session.*`, `thread.started`, the turn lifecycle and `runtime.error` all fold onto one [`ThreadSessionState`]. The turn itself is
//! settled **by the fold from session status**, not by `turn.completed`: leaving `running` for `idle`/`ready` settles it `completed`, for
//! `stopped` `interrupted`, for `error` `failed`. That keeps a late checkpoint or diff from extending the recorded duration.
//!
//! There is no `interrupted` session status: §5.1 folds it into `stopped`.
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    RuntimeEvent, RuntimeEventBody, RuntimeEventType, RuntimeSessionExitKind, RuntimeSessionState, RuntimeTurnState, ThreadSessionState,
    ThreadSessionStatus,
};
use serde_json::Value;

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

/// TS also takes a `waiting` and any unknown state here, both as `running`; [`RuntimeSessionState`] is closed, so an adapter that sees one
/// on the wire (Codex's `thread/status/changed` active flag) has to emit `Running` for it (§5.1).
const fn thread_status_from_runtime_state(state: RuntimeSessionState) -> ThreadSessionStatus {
    match state {
        RuntimeSessionState::Starting => ThreadSessionStatus::Starting,
        RuntimeSessionState::Running => ThreadSessionStatus::Running,
        RuntimeSessionState::Ready => ThreadSessionStatus::Ready,
        RuntimeSessionState::Stopped => ThreadSessionStatus::Stopped,
        RuntimeSessionState::Error => ThreadSessionStatus::Error,
    }
}

const fn status_allows_active_turn(status: ThreadSessionStatus) -> bool {
    matches!(status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running)
}

/// The session status a terminal `turn.completed` leaves behind, chosen so that `settled_turn_state_for_session_status` settles the turn
/// with the state the provider reported: `ready` settles it `completed`, `error` `failed`, `stopped` `interrupted`. `cancelled` collapses
/// onto `interrupted`: the same user-visible fact, the turn stopped before it finished.
const fn turn_status_from_turn_state(state: RuntimeTurnState) -> ThreadSessionStatus {
    match state {
        RuntimeTurnState::Completed => ThreadSessionStatus::Ready,
        RuntimeTurnState::Failed => ThreadSessionStatus::Error,
        RuntimeTurnState::Interrupted | RuntimeTurnState::Cancelled => ThreadSessionStatus::Stopped,
    }
}

/// `own ?? previous ?? fallback`.
fn error_text(own: Option<&String>, previous: &ThreadSessionState, fallback: &str) -> Option<String> {
    Some(own.or(previous.last_error.as_ref()).map_or_else(|| fallback.to_owned(), Clone::clone))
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
    let NextSessionStateInput { event, previous } = input;
    let active_turn_id = &previous.active_turn_id;

    let status = match &event.body {
        RuntimeEventBody::SessionStateChanged(payload) => thread_status_from_runtime_state(payload.state),
        RuntimeEventBody::TurnStarted(_) => ThreadSessionStatus::Running,
        RuntimeEventBody::SessionExited(_) | RuntimeEventBody::TurnAborted(_) => ThreadSessionStatus::Stopped,
        // The WHOLE `RuntimeTurnState` vocabulary counts here, because §5.1 settles the turn from the session status and nowhere else:
        // letting `interrupted`/`cancelled` fall through to `ready` would record every user Stop as a completed turn (R5 #2).
        RuntimeEventBody::TurnCompleted(payload) => turn_status_from_turn_state(payload.state),
        RuntimeEventBody::RuntimeError(_) => ThreadSessionStatus::Error,
        // A provider thread/session start notification can arrive during an active turn; preserve that lifecycle state.
        RuntimeEventBody::SessionStarted(_) | RuntimeEventBody::ThreadStarted(_) => {
            if active_turn_id.is_some() {
                ThreadSessionStatus::Running
            } else {
                ThreadSessionStatus::Ready
            }
        }
        _ => previous.status,
    };

    let next_active_turn_id = match &event.body {
        RuntimeEventBody::TurnStarted(_) => event.turn_id.clone(),
        // A runtime error stops the turn: the projector settles it `failed`.
        RuntimeEventBody::TurnCompleted(_)
        | RuntimeEventBody::TurnAborted(_)
        | RuntimeEventBody::SessionExited(_)
        | RuntimeEventBody::RuntimeError(_) => None,
        RuntimeEventBody::SessionStateChanged(_) if !status_allows_active_turn(status) => None,
        _ => active_turn_id.clone(),
    };

    let kept_error = || {
        if status == ThreadSessionStatus::Ready { None } else { previous.last_error.clone() }
    };
    let last_error = match &event.body {
        RuntimeEventBody::SessionStateChanged(payload) if payload.state == RuntimeSessionState::Error => {
            error_text(payload.reason.as_ref(), previous, "Provider session error")
        }
        // Only a genuine failure records an error; an interrupt is a user action and must not leave `lastError` set on the head.
        RuntimeEventBody::TurnCompleted(payload) => {
            if payload.state == RuntimeTurnState::Failed {
                error_text(payload.error_message.as_ref(), previous, "Turn failed")
            } else {
                None
            }
        }
        RuntimeEventBody::TurnAborted(_) => None,
        RuntimeEventBody::SessionExited(payload) => {
            if payload.exit_kind == RuntimeSessionExitKind::Error {
                error_text(payload.reason.as_ref(), previous, "Provider exited")
            } else {
                None
            }
        }
        RuntimeEventBody::RuntimeError(payload) => Some(payload.message.clone()),
        _ => kept_error(),
    };

    let provider_thread_id = match &event.body {
        RuntimeEventBody::ThreadStarted(payload) => Some(payload.provider_thread_id.clone()),
        _ => previous.provider_thread_id.clone(),
    };
    let resume_cursor = match &event.body {
        RuntimeEventBody::SessionStarted(payload) if payload.resume.is_some() => payload.resume.clone(),
        _ => previous.resume_cursor.clone(),
    };

    ThreadSessionState { status, resume_cursor, provider_thread_id, active_turn_id: next_active_turn_id, last_error, origin: rt::Origin::new() }
}

/// Whether two session states are the same fact, `next` being [`next_session_state`] of `event` over `previous`. Claude's CLI emits ~3
/// `system/status` frames per turn whose only value is `"requesting"`, so without this every turn writes three identical
/// `thread.session-set` rows.
///
/// TS compares `resumeCursor` with `===`, which a [`serde_json::Value`] cannot answer for an object, so `event` does: an object or array
/// cursor a `session.started` brought (`payload.resume`) is a new reference and never the same, however equal; one carried over from
/// `previous` is the same. Primitive cursors compare by value.
pub fn same_session_state(previous: &ThreadSessionState, next: &ThreadSessionState, event: &RuntimeEvent) -> bool {
    let brought = event.as_session_started().and_then(|started| started.payload.resume.as_ref());
    previous.status == next.status
        && previous.active_turn_id == next.active_turn_id
        && previous.provider_thread_id == next.provider_thread_id
        && previous.last_error == next.last_error
        && !matches!(brought, Some(Value::Object(_) | Value::Array(_)))
        && match (&previous.resume_cursor, &next.resume_cursor) {
            (Some(a), Some(b)) => rt::json::deep_equal(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
}

// session-status.test.ts itself is ported in orq-agent-host-ingestion-2, with its harness.
#[cfg(test)]
#[path = "same_session_state_test.rs"]
mod same_session_state_test;
