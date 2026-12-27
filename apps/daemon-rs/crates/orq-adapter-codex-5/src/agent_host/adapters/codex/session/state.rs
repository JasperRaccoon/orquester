//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 190-199, 328-387): the resume cursor, the parked cards, the live tasks and
//! the request bookkeeping.
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_store_1::agent_host::orchestration::resume::is_usable_conversation_id;
use rt::Error;
use serde_json::{Value, json};

/// What a resumed session persists. Codex's cursor is just `{threadId}` (§4.1), which means the **minimal create-time cursor the host builds from
/// the resume picker is identical to the full one**: `resume_cursor_for` in `orchestration/resume.rs` returns exactly this shape, so §6.1 resume
/// needs no widening here, only the guarantee (and the test) that it round-trips.
pub(super) fn resume_cursor(provider_thread_id: &str) -> Value {
    json!({ "threadId": provider_thread_id })
}

/// The thread a persisted cursor names. One that fails its own shape check means "no resume", **never** an error (§4.1).
///
/// The id is shape-checked with the host's own rule rather than a local one, so a cursor the host would have refused to build cannot sneak in
/// through `meta.json` written by an older bundle. It is not a security boundary (the id rides `thread/resume {threadId}` as a JSON string, never
/// argv), but a `..`-shaped or flag-shaped id is a corrupt cursor, and §4.1 says a corrupt cursor means no resume.
pub(super) fn parse_resume_cursor(value: Option<&Value>) -> Option<&str> {
    value?.get("threadId")?.as_str().filter(|thread_id| is_usable_conversation_id(thread_id))
}

/// How a [`ParkedRequest`] ends. Each way writes the card's ONE resolution row there and then, on the stamps it was opened with.
pub(super) enum Settlement<T> {
    /// The user's own answer, a `cancel` among them.
    Answered(T),
    /// The session's own teardown cancels it (an interrupt, a Stop): a `withdrawn` row, nobody answered, and the handler answers the server's
    /// request as a cancel (`cancel`, or no answers), which a transport that answers inline needs before the interrupt reaches it (§4.1).
    Cancelled,
    /// Nobody's answer, once the wait on it has ended: a `withdrawn` row, and the handler ends writing nothing (`CodexRequestWithdrawn` with this
    /// reason).
    Withdrawn(String),
    /// The transport is gone: a `withdrawn` row, and the handler fails; nothing can be written back.
    Failed(Error),
}

/// Whose a parked card is, and what ends the wait on it.
#[derive(Clone)]
pub(super) struct ParkedAbout {
    /// The server's own JSON-RPC id: what `serverRequest/resolved` names.
    pub provider_request_id: String,
    /// The collab child whose card this is; `None` for this thread's own.
    pub child_thread_id: Option<String>,
    /// The provider turn that raised it, the request's own `turnId` (a child's own turn, for a child's card); `None` for a card asked outside any
    /// turn (an MCP elicitation may be), which no turn's end ends.
    pub provider_turn_id: Option<String>,
}

/// A server→client request waiting for a person, approval or question. Taken out of its map before it is settled, so it is settled once.
pub(super) struct ParkedRequest<T> {
    pub about: ParkedAbout,
    /// Calls back into the session: never with a borrow held.
    pub settle: Box<dyn FnOnce(Settlement<T>)>,
}

/// Live tasks, so a dead child can close every one with `status:"stopped"` (§3.1).
#[derive(Clone, Debug)]
pub(super) struct LiveTask {
    pub task_id: String,
    pub agent_id: Option<String>,
    pub agent_path: Option<String>,
}

/// The request bookkeeping of one collab child's items, under its namespaced item ids: the ones the user was asked about, and the file changes
/// whose card joins their diff. This thread's own are `CodexSession::asked_item_ids` and `file_changes_by_item`.
#[derive(Default)]
pub(super) struct RequestBookkeeping {
    pub asked: IndexSet<String>,
    /// `FileUpdateChange`s, as the item declared them.
    pub file_changes: IndexMap<String, Vec<Value>>,
}

/// An object of these fields in this order, the absent ones left out, as `JSON.stringify` leaves out an `undefined`.
pub(super) fn object<'a>(fields: impl IntoIterator<Item = (&'a str, Option<Value>)>) -> Value {
    fields.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect()
}

/// A field that TS reads without a check, on a frame the peer sent: where it is missing, TS throws.
pub(super) fn required_str<'a>(value: &'a Value, path: &[&str]) -> rt::Result<&'a str> {
    rt::json::get_str(value, path).ok_or_else(|| Error::type_error(format!("codex sent a frame without `{}`", path.join("."))))
}
