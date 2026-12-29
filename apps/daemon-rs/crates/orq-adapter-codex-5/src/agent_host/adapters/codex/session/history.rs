//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts (lines 1071-1213, 2000-2045, 3441-3446): native compaction, the thread's own turns
//! and the rewind.
use super::state::object;
use super::{CodexInterruptOptions, CodexSession};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::ThreadHistoryMode;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::RuntimeEventDraft;
use orq_agent_host_boxes_1::agent_host::adapter::RollbackTarget;
use orq_agent_host_store_1::agent_host::orchestration::resume::is_usable_conversation_id;
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    ProviderSession, ProviderThreadTurnSnapshot, RuntimeEventBody, RuntimeWarningPayload, ThreadSnapshot,
};
use rt::{Error, Promise, Result, json};
use serde_json::{Value, json};
use std::cell::Cell;
use std::rc::Rc;

/// `thread/turns/list` paging: 50 turns a page, 20 pages at most, a thousand turns, which bounds even a rewind's lookup of a turn it never finds.
const TURNS_PAGE_SIZE: i64 = 50;
const MAX_TURN_PAGES: usize = 20;

/// [`CodexSession::list_turns`]' options.
#[derive(Clone, Copy, Default)]
struct ListTurnsOptions<'a> {
    /// Stop at this turn.
    through: Option<&'a str>,
    /// ... and the one before it.
    include_previous: bool,
    /// Every item's payload (`itemsView: "full"`). Without, the server answers its default `summary` view (fixture 12): the ids alone.
    with_items: bool,
    /// Another thread than the session's own.
    thread_id: Option<&'a str>,
}

/// A listed turn's id.
fn turn_id(turn: &Value) -> Option<&str> {
    json::get_str(turn, &["id"])
}

impl CodexSession {
    /// Native compaction (`compaction: {type:"native"}`).
    ///
    /// The request returns `{}` immediately; completion is observed through the turn lifecycle, because compaction runs as a **whole extra turn**
    /// and `thread/compacted` never fires (fixtures README observation 8). A Stop before that turn's `turn/started` is kept until it arrives.
    pub fn compact(self: &Rc<Self>) -> Promise<Result<()>> {
        let session = self.clone();
        rt::spawn(async move {
            session.require_peer()?;
            let params = json!({ "threadId": session.require_provider_thread_id()? });
            let pending: Rc<Cell<bool>> = Rc::default();
            session.pending_compaction.replace(Some(pending.clone()));
            let asked = session.request("thread/compact/start", params, AGENT_HOST_DEADLINES.submit_ms).await;
            if asked.is_err() {
                session.pending_compaction.borrow_mut().take_if(|kept| Rc::ptr_eq(kept, &pending));
            }
            asked.map(|_| ())
        })
    }

    /// The compaction a Stop was kept for has begun: interrupt its turn.
    pub(super) fn stop_started_compaction(self: &Rc<Self>, turn_id: &str) {
        let (session, turn_id) = (self.clone(), turn_id.to_owned());
        let stopping = self.interrupt_turn(Some(&turn_id), CodexInterruptOptions::default());
        rt::spawn(async move {
            let Err(error) = stopping.await else { return };
            if session.exit_handled.get() {
                return;
            }
            let payload = RuntimeWarningPayload {
                message: "Codex did not stop the context compaction.".to_owned(),
                detail: Some(error.message().into()),
                reason: None,
                resets_at: None,
            };
            session.emit(RuntimeEventDraft { turn_id: Some(turn_id), ..RuntimeEventDraft::new(RuntimeEventBody::RuntimeWarning(payload)) });
        })
        .detach();
    }

    /// Read the thread out of band (`ThreadSnapshot`), oldest turn first.
    ///
    /// `thread/resume` hands back `turns: []` with `excludeTurns: true`, so history is hydrated through `thread/turns/list` (fixtures README obs.
    /// 17).
    pub fn read_thread(self: &Rc<Self>) -> Promise<Result<ThreadSnapshot>> {
        let session = self.clone();
        rt::spawn(async move {
            let turns = session.list_turns(TURNS_PAGE_SIZE, ListTurnsOptions { with_items: true, ..Default::default() }).await?;
            // `thread/turns/list` returns newest-first; the snapshot reads oldest-first.
            let turns = turns.into_iter().rev().map(|mut turn| ProviderThreadTurnSnapshot {
                id: turn_id(&turn).unwrap_or_default().to_owned(),
                items: turn.get_mut("items").and_then(Value::as_array_mut).map(std::mem::take).unwrap_or_default(),
            });
            Ok(ThreadSnapshot { thread_id: session.thread_id.clone(), turns: turns.collect() })
        })
    }

    /// Roll the conversation back. `Some` when the rewind moved the session onto another provider thread (a legacy rollout's fork).
    ///
    /// Paginated threads use `thread/turns/list` → `thread/revert {beforeTurnId}` (fixtures README observation 7). Legacy rollouts refuse that
    /// endpoint and newer CLIs have removed `thread/rollback`, so fork them at the same id. `beforeTurnId` is the first turn that goes: "excluded
    /// from the replacement history, together with every later turn".
    ///
    /// That turn is the one the host NAMED, never a count: the fold's turn ids are Codex's own (`turn/started`'s `turn.id` live,
    /// `thread/turns/list`'s on a replay), while a thread whose own list is longer or
    /// shorter (compaction runs as a whole extra turn, observation 8; a resume replays only the newest page) would take a count-based cut in the
    /// wrong place without refusing. The list is paged newest-first only as far back as that turn, and an id it does not hold is a refusal, never a
    /// guess.
    ///
    /// Neither endpoint touches the working tree ("This only changes persisted conversation history"), so the checkpoint restore stays
    /// Orquester's job.
    pub fn rollback_thread(self: &Rc<Self>, target: RollbackTarget) -> Promise<Result<Option<ProviderSession>>> {
        let session = self.clone();
        rt::spawn(async move { session.rollback(target).await })
    }

    async fn rollback(&self, target: RollbackTarget) -> Result<Option<ProviderSession>> {
        let peer = self.require_peer()?;
        let provider_thread_id = self.require_provider_thread_id()?;

        let legacy = *self.history_mode.borrow() == ThreadHistoryMode::Legacy;
        let through = target.first_removed_turn_id.as_str();
        let turns = self.list_turns(i64::MAX, ListTurnsOptions { through: Some(through), include_previous: legacy, ..Default::default() }).await?;
        let id_at = |index: usize| turns.get(index).and_then(turn_id);
        let index = turns.iter().position(|turn| turn_id(turn) == Some(through));
        let Some((index, before_turn_id)) = index.and_then(|index| Some((index, id_at(index)?))) else {
            return Err(Error::new("codex: the turn to rewind to is no longer in this thread"));
        };
        if legacy {
            return self.fork_legacy_thread(before_turn_id, id_at(index + 1)).await.map(Some);
        }

        let params = json!({ "threadId": provider_thread_id, "beforeTurnId": before_turn_id });
        self.request_on(&peer, "thread/revert", params, AGENT_HOST_DEADLINES.session_open_ms).await?;
        // The revert is durable now. Fetching the full history here could time out and report failure after Codex had already discarded the turns.
        Ok(None)
    }

    /// Verify the last retained id before moving the session off the old rollout.
    async fn fork_legacy_thread(&self, before_turn_id: &str, last_kept_id: Option<&str>) -> Result<ProviderSession> {
        let peer = self.require_peer()?;
        let thread_id = self.require_provider_thread_id()?;
        let mut params = self.thread_params([("threadId", thread_id.clone().into()), ("beforeTurnId", before_turn_id.into())]);
        params.insert("excludeTurns".to_owned(), true.into());
        params.insert("deferGoalContinuation".to_owned(), true.into());
        let forked = self.request("thread/fork", params.into(), AGENT_HOST_DEADLINES.session_open_ms).await?;
        let new_id = json::get_str(&forked, &["thread", "id"]).filter(|id| is_usable_conversation_id(id) && *id != thread_id);
        let Some(new_id) = new_id else { return Err(Error::new("Codex did not return a new thread for this rewind.")) };

        let moved = async {
            let kept = self.list_turns(1, ListTurnsOptions { thread_id: Some(new_id), ..Default::default() }).await?;
            if kept.first().and_then(turn_id) != last_kept_id {
                return Err(Error::new("Codex did not preserve the requested rewind boundary."));
            }
            self.adopt_thread(&forked)?;
            Ok(self.summary())
        }
        .await;

        // Only the chosen thread should remain loaded. An unsubscribe failure must not undo the switch or kill the process serving the new thread.
        let unused = if self.provider_thread_id.borrow().as_deref() == Some(new_id) { thread_id } else { new_id.to_owned() };
        let options = DeadlineOptions::new("codex thread/unsubscribe", AGENT_HOST_DEADLINES.cancel_ms);
        let unsubscribed = with_deadline(peer.request_raw("thread/unsubscribe", Some(json!({ "threadId": unused }))), options);
        let logger = self.options.context.logger.clone();
        rt::spawn(async move {
            if let Err(error) = unsubscribed.await {
                logger.warn("codex: could not unsubscribe after rewind", Some((&error).into()));
            }
        })
        .detach();
        moved
    }

    /// Page `thread/turns/list` newest-first, the server's default direction, through the requested turn (and its predecessor for a legacy fork), or
    /// until `limit` or the end of history. At most `MAX_TURN_PAGES` pages. Each turn is Codex's `Turn` as it came.
    async fn list_turns(&self, limit: i64, options: ListTurnsOptions<'_>) -> Result<Vec<Value>> {
        let peer = self.require_peer()?;
        let provider_thread_id = match options.thread_id {
            Some(thread_id) => thread_id.to_owned(),
            None => self.require_provider_thread_id()?,
        };
        let mut turns: Vec<Value> = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TURN_PAGES {
            let left = limit.saturating_sub(turns.len() as i64);
            if left <= 0 {
                break;
            }
            let params = object([
                ("threadId", Some(provider_thread_id.clone().into())),
                ("limit", Some(left.min(TURNS_PAGE_SIZE).into())),
                ("cursor", cursor.map(Value::from)),
                ("itemsView", options.with_items.then(|| "full".into())),
            ]);
            let mut response = self.request_on(&peer, "thread/turns/list", params, AGENT_HOST_DEADLINES.session_open_ms).await?;
            match response.get_mut("data") {
                Some(Value::Array(data)) => turns.append(data),
                _ => return Err(Error::type_error("codex sent a turn list without `data`")),
            }
            if let Some(through) = options.through
                && let Some(index) = turns.iter().position(|turn| turn_id(turn) == Some(through))
                && (!options.include_previous || index + 1 < turns.len())
            {
                break;
            }
            cursor = json::get_str(&response, &["nextCursor"]).map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        Ok(turns)
    }
}
