//! The readiness gate and the thread runtimes: loaded once, off `state.json` plus the log's tail or off the whole log, and snapshotted
//! (orchestrator.ts 1161–1500, 9835–9899).
use super::state::*;
use super::*;
use orq_agent_host_1::agent_host::services::{EventCursor, LoadHeadOptions, SaveFoldSnapshotInput};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::thread_not_found;
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::create_serial_queue;
use orq_agent_host_orchestration_3::agent_host::orchestration::fold_ops::apply_events_chunked;
use orq_agent_host_store_1::agent_host::orchestration::ownership::thread_not_owned;
use orq_agent_host_store_1::agent_host::store::binding::binding_resume_cursor;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEventBody, InteractionMode, ThreadSessionStatus, create_empty_thread_state, restore_fold_state};
use rt::Deferred;
use rt::num::MAX_SAFE_INTEGER;
use serde_json::{Map, json};
use std::cell::Cell;
use orq_api_agent_chat_13::api_pkg::agent_chat::{DomainEvent, ProviderSessionBinding, ThreadFoldState};

/// [`Core::fold_from_disk`]'s answer.
pub(crate) struct FoldedThread {
    pub state: ThreadFoldState,
    pub derived: LogDerived,
    /// Events folded here: on top of the snapshot, or all of them.
    pub folded: i64,
    /// Byte length of the log the state covers; `None` when it is not known.
    pub log_bytes: Option<i64>,
    pub truncated: bool,
}

/// [`Core::load_usable_snapshot`]'s answer.
pub(crate) struct UsableSnapshot {
    pub state: ThreadFoldState,
    pub seq: i64,
    pub log_bytes: i64,
    pub derived: LogDerived,
}

/// [`Core::read_foreign_thread`]'s answer.
pub(crate) struct ForeignThread {
    pub loaded: FoldedThread,
    pub head: Option<ThreadHead>,
    pub binding: Option<ProviderSessionBinding>,
}

impl Core {
    /// TS's `whenReady`. Once the gate is open `task` runs at once; before, tasks queue and run in arrival order, one at a time, once it opens; a gate
    /// that failed answers each with its error rather than hanging.
    pub(crate) fn when_ready<T, F>(self: &Rc<Self>, task: impl FnOnce() -> F + 'static) -> Promise<Result<T>>
    where
        T: Clone + 'static,
        F: Future<Output = Result<T>> + 'static {
        if self.gate_open.get() {
            return rt::spawn(task());
        }
        let gate = self.gate.promise();
        self.gate_queue.run(move || async move {
            gate.await?;
            task().await
        })
    }

    /// Opens the gate, then starts the goal resumes the reconcile collected: after readiness, never on it.
    pub(crate) fn open_gate(self: &Rc<Self>) {
        if self.gate_open.replace(true) {
            return;
        }
        self.gate.resolve(Ok(()));
        self.start_goal_resumes();
    }

    /// The adapter registered under the id; fails with "No adapter registered for '…'.".
    pub(crate) fn adapter_for(self: &Rc<Self>, adapter_id: AgentAdapterId) -> Result<Rc<dyn AgentAdapter>> {
        self.adapter(adapter_id).ok_or_else(|| Error::new(format!("No adapter registered for '{adapter_id}'.")))
    }

    /// One runtime per thread, even under concurrent first touches: the in-flight load is memoised before its first wait. Two runtimes would drop the
    /// first one's subscribers and let two `commit`s interleave. A foreign thread fails with `THREAD_NOT_OWNED`. The boot-time settle a thread was
    /// spared runs before the runtime is published, and a thread deleted while it loaded is not published at all.
    pub(crate) fn load_runtime(self: &Rc<Self>, thread_id: &str) -> Promise<Result<Rc<ThreadRuntime>>> {
        // Host updates: another host's thread is never folded here.
        if self.ownership.is_foreign(thread_id) {
            return Promise::resolved(Err(thread_not_owned(thread_id).into()));
        }
        if let Some(existing) = self.runtime(thread_id) {
            if existing.parse_error.borrow().is_none() && !existing.binding_unread.get() {
                return Promise::resolved(Ok(existing));
            }
            let core = self.clone();
            return rt::spawn(async move {
                core.retry_failed_read(&existing).await;
                Ok(existing)
            });
        }
        let in_flight = self.loading_runtimes.borrow().get(thread_id).cloned();
        if let Some(in_flight) = in_flight {
            return in_flight;
        }
        let loaded: Deferred<Result<Rc<ThreadRuntime>>> = Deferred::new();
        let load = loaded.promise();
        self.loading_runtimes.borrow_mut().insert(thread_id.to_owned(), load.clone());
        let (core, thread_id, mine) = (self.clone(), thread_id.to_owned(), load.clone());
        rt::spawn(async move {
            let result = core.load_and_publish(&thread_id, &mine).await;
            // On success and failure alike: the runtime is in `runtimes` by then, and a transient read error must not poison the thread for the
            // life of the host.
            core.loading_runtimes.borrow_mut().shift_remove(&thread_id);
            loaded.resolve(result);
        })
        .detach();
        load
    }

    /// [`Self::load_runtime`]'s load. `load` is the entry it runs under.
    async fn load_and_publish(self: &Rc<Self>, thread_id: &str, load: &Promise<Result<Rc<ThreadRuntime>>>) -> Result<Rc<ThreadRuntime>> {
        let runtime = self.build_runtime(thread_id, false).await?;
        // `delete_thread` evicts the in-flight entry as its last act, so an entry that is no longer ours means the thread was deleted while
        // this read was in flight. Caching it now would resurrect a runtime whose store directory is gone. The caller still gets its object;
        // it is simply not published.
        if !self.loading_runtimes.borrow().get(thread_id).is_some_and(|current| current.ptr_eq(load)) {
            return Ok(runtime);
        }
        // The boot-time settle this thread was spared, run BEFORE the runtime is published. Every concurrent caller awaits this same
        // load, so the first thing anyone can see of the thread is already settled.
        let settle = self.boot_settle_pending.borrow_mut().shift_remove(thread_id);
        if settle {
            self.settle_on_first_load(&runtime).await;
        }
        self.runtimes.borrow_mut().insert(thread_id.to_owned(), runtime.clone());
        Ok(runtime)
    }

    /// A thread marked `error` because a file could not be read is read again on its next touch, and works again once the file does. The fold
    /// needs no second pass: a log that could not be read never became a runtime. Of what only the small files hold, the fork's strategy and the
    /// binding (which never marks the thread) are taken in; the head's restart marks are the boot reconcile's, which has passed.
    async fn retry_failed_read(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) {
        // Still unreadable: the head's cursor stands in until the next touch.
        if runtime.binding_unread.get()
            && let Ok(binding) = self.store.load_binding(&runtime.id).await
        {
            let mut held = runtime.binding.borrow_mut();
            if held.is_none() {
                *held = binding;
            }
            runtime.binding_unread.set(false);
        }
        let parse_error = self.store.reread_thread(&runtime.id).await;
        let recovered = parse_error.is_none() && runtime.parse_error.borrow().is_some();
        if recovered {
            let head = self.store.load_head(&runtime.id, LoadHeadOptions::default()).await.ok().flatten();
            if runtime.fork_strategy.get().is_none() {
                runtime.fork_strategy.set(head.and_then(|head| head.fork_strategy));
            }
        }
        *runtime.parse_error.borrow_mut() = parse_error;
    }

    /// One thread's fold state, off disk: `state.json` plus the log's tail when the snapshot still matches the log, the whole log otherwise.
    /// The log is the only authority. Either way the fold yields to the event loop every 500 events.
    pub(crate) async fn fold_from_disk(self: &Rc<Self>, thread_id: &str) -> Result<FoldedThread> {
        if let Some(snapshot) = self.load_usable_snapshot(thread_id).await {
            let from = EventCursor { byte_offset: snapshot.log_bytes, after_seq: snapshot.seq };
            let tail = self.store.read_events_from(thread_id, from).await?;
            // A cut at the very line the snapshot points at, or a log that ends exactly there but on another sequence, is a log that is not the
            // one the snapshot was taken of.
            let stale = tail.mismatch
                || (tail.truncated && tail.events.is_empty())
                || (tail.events.is_empty() && self.store.last_seq(thread_id).await? != snapshot.seq);
            if !stale {
                return Ok(FoldedThread {
                    state: apply_events_chunked(snapshot.state, &tail.events).await,
                    derived: advance_log_derived(snapshot.derived, &tail.events),
                    folded: tail.events.len() as i64,
                    log_bytes: Some(tail.log_bytes),
                    truncated: tail.truncated,
                });
            }
            self.logger.info(
                "agent-host: the fold snapshot no longer matches the log; folding the log",
                Some(json!({ "threadId": thread_id, "snapshotSeq": snapshot.seq }).into()),
            );
        }

        let whole = self.store.read_events_from(thread_id, EventCursor { byte_offset: 0, after_seq: 0 }).await?;
        if !whole.mismatch {
            return Ok(FoldedThread {
                state: apply_events_chunked(create_empty_thread_state(), &whole.events).await,
                derived: advance_log_derived(LogDerived::default(), &whole.events),
                folded: whole.events.len() as i64,
                log_bytes: Some(whole.log_bytes),
                truncated: whole.truncated,
            });
        }
        // A log that does not open on seq 1 cannot be read by position at all; it is folded exactly as it always was, and never snapshotted.
        let tail = self.store.read_all(thread_id).await?;
        Ok(FoldedThread {
            state: apply_events_chunked(create_empty_thread_state(), &tail.events).await,
            derived: advance_log_derived(LogDerived::default(), &tail.events),
            folded: tail.events.len() as i64,
            log_bytes: None,
            truncated: tail.truncated,
        })
    }

    /// `state.json`, validated beyond what the store checks: the state must deserialize field-wise, be this thread's, sit at the file's own `seq`, and
    /// carry the orchestrator's `extras`. Anything else is a cache miss, never an error: the log is folded instead.
    pub(crate) async fn load_usable_snapshot(self: &Rc<Self>, thread_id: &str) -> Option<UsableSnapshot> {
        let file = match self.store.load_fold_snapshot(thread_id).await {
            Ok(file) => file?,
            Err(error) => {
                self.logger.warn(&format!("agent-host: failed to read the fold snapshot of {thread_id}"), Some((&error).into()));
                return None;
            }
        };
        let usable = restore_fold_state(&file.state).zip(parse_log_derived(file.extras.as_ref())).filter(|(state, _)| {
            state.seq == file.seq
                && state.head.as_ref().is_some_and(|head| head.id == thread_id)
                && (0..=MAX_SAFE_INTEGER).contains(&file.log_bytes)
        });
        let Some((state, derived)) = usable else {
            self.logger.info("agent-host: discarding an unusable fold snapshot", Some(json!({ "threadId": thread_id }).into()));
            return None;
        };
        Some(UsableSnapshot { state, seq: file.seq, log_bytes: file.log_bytes, derived })
    }

    /// Write `state.json` for the runtime as it stands, off the command path: fire-and-forget on the store's own per-thread queue, a failure logged and
    /// nothing else. `log_bytes` must be the log's length right after the last event the state holds.
    pub(crate) fn write_fold_snapshot(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, log_bytes: i64) {
        runtime.events_since_snapshot.set(0);
        // A deleted thread's directory is about to go, and a headless state is no thread at all.
        if runtime.deleted.get() || runtime.state.borrow().head.is_none() {
            return;
        }
        runtime.last_snapshot_at.set(self.now_ms());
        let LogDerived { reverted_to, title_manual } = runtime.log_derived.get();
        let mut extras = Map::new();
        extras.insert("revertedTo".to_owned(), json!(reverted_to));
        extras.insert("titleManual".to_owned(), json!(title_manual));
        // Its collections are shared; the clone is gone before the next commit folds.
        let state = runtime.state.borrow().clone();
        let saved = self.store.save_fold_snapshot(SaveFoldSnapshotInput {
            thread_id: &runtime.id,
            seq: state.seq,
            log_bytes,
            state: &state,
            extras: Some(extras),
        });
        let (logger, thread_id) = (self.logger.clone(), runtime.id.clone());
        rt::spawn(async move {
            if let Err(error) = saved.await {
                logger.warn(&format!("agent-host: failed to write the fold snapshot for {thread_id}"), Some((&error).into()));
            }
        })
        .detach();
    }

    /// Host updates: another host's thread, read in place through the store's write-free read. For a read that creates a
    /// thread here (a fork of a parent a retiring host still serves); the view is never published and never written.
    pub(crate) async fn read_foreign_thread(self: &Rc<Self>, thread_id: &str) -> Result<ForeignThread> {
        let read = self.store.read_thread_read_only(thread_id).await?.filter(|read| read.head.is_some());
        let Some(read) = read else { return Err(thread_not_found(thread_id).into()) };
        Ok(ForeignThread {
            loaded: FoldedThread {
                state: apply_events_chunked(create_empty_thread_state(), &read.events).await,
                derived: advance_log_derived(LogDerived::default(), &read.events),
                folded: read.events.len() as i64,
                log_bytes: None,
                truncated: read.truncated,
            },
            head: read.head,
            binding: read.binding,
        })
    }

    /// A runtime built from disk, not published. `read_only`: another host's thread ([`Self::read_foreign_thread`]).
    pub(crate) async fn build_runtime(self: &Rc<Self>, thread_id: &str, read_only: bool) -> Result<Rc<ThreadRuntime>> {
        let (loaded, persisted_head, binding) = if read_only {
            let foreign = self.read_foreign_thread(thread_id).await?;
            (foreign.loaded, foreign.head, Ok(foreign.binding))
        } else {
            // An earlier load may have left the store an error that only a second read clears.
            self.store.reread_thread(thread_id).await;
            let loaded = self.fold_from_disk(thread_id).await?;
            let head = self.store.load_head(thread_id, LoadHeadOptions::default()).await.ok().flatten();
            let binding = self.store.load_binding(thread_id).await;
            (loaded, head, binding)
        };
        let binding_unread = binding.is_err();
        let binding = binding.unwrap_or(None);
        let launch = self.launch_configs.load(thread_id).await.ok().flatten();
        let FoldedThread { state, derived, folded, log_bytes, truncated } = loaded;
        let persisted = persisted_head.as_ref();
        // A resumed thread with no timeline of its own still owes its history, including after a host restart, when nothing replayed it the
        // first time.
        let history_pending = state.items.is_empty()
            && (binding_resume_cursor(binding.as_ref()).is_some() || state.head.as_ref().is_some_and(|head| head.session.resume_cursor.is_some()));
        let runtime = Rc::new(ThreadRuntime {
            id: thread_id.to_owned(),
            commands: create_serial_queue(),
            effects: create_serial_queue(),
            captures: create_serial_queue(),
            continue_after_restart: RefCell::new(persisted.and_then(|head| head.continue_after_restart.clone())),
            crash_resumed_turn: RefCell::new(persisted.and_then(|head| head.crash_resumed_turn.clone())),
            pending_wake: RefCell::new(persisted.and_then(|head| head.pending_wake.clone())),
            background_work_live: Cell::new(persisted.is_some_and(|head| head.background_work_live)),
            auto_continues: RefCell::new(persisted.and_then(|head| head.auto_continues.clone())),
            user_interrupted_turn_id: RefCell::default(),
            resume_goal_after_restart: Cell::new(persisted.is_some_and(|head| head.resume_goal_after_restart)),
            goal_held_for_handover: Cell::new(persisted.is_some_and(|head| head.goal_held_for_handover)),
            fork_strategy: Cell::new(persisted.and_then(|head| head.fork_strategy)),
            session_started_at: Cell::new(None),
            goal_resumed_at: Cell::new(None),
            binding: RefCell::new(binding),
            binding_unread: Cell::new(binding_unread),
            events_since_head_save: Cell::new(0),
            events_since_snapshot: Cell::new(folded),
            // Nothing written yet by this runtime: the first write is never delayed.
            last_snapshot_at: Cell::new(0),
            log_derived: Cell::new(derived),
            compacting: RefCell::default(),
            queued_turns: RefCell::default(),
            bound: RefCell::default(),
            watchdog: RefCell::default(),
            subscribers: RefCell::default(),
            parse_error: RefCell::new(self.store.thread_error(thread_id)),
            launch: RefCell::new(launch.map(Rc::new)),
            history_pending: Cell::new(history_pending),
            history_buffer: RefCell::default(),
            history_import: Cell::new(None),
            // Both as the log leaves them: a restart re-derives them.
            reverted_to: Cell::new(derived.reverted_to),
            title_manual: Cell::new(derived.title_manual),
            checkpoints_unavailable: Cell::new(false),
            deleted: Cell::new(state.deleted),
            host_closed_requests: RefCell::default(),
            fork_handoff: RefCell::default(),
            state: RefCell::new(state),
        });
        // A long fold is paid once: the next load of this thread starts from here, even if it is never written to again (an idle open tab would
        // otherwise be folded from the top on every host restart). Never for a log cut at a malformed line.
        if !read_only
            && !truncated
            && folded >= FOLD_SNAPSHOT_EVENT_INTERVAL
            && let Some(log_bytes) = log_bytes
        {
            self.write_fold_snapshot(&runtime, log_bytes);
        }
        Ok(runtime)
    }
}

/// `reverted_to` and `title_manual` after `events`, exactly as the whole log gives them.
pub(crate) fn advance_log_derived(from: LogDerived, events: &[Rc<DomainEvent>]) -> LogDerived {
    let LogDerived { mut reverted_to, mut title_manual } = from;
    for event in events {
        match &event.body {
            DomainEventBody::ThreadReverted(payload) => reverted_to = Some(payload.turn_count),
            DomainEventBody::ThreadSessionSet(payload)
                if reverted_to.is_some()
                    && payload.session.status == ThreadSessionStatus::Running
                    && payload.session.active_turn_id.is_some() =>
            {
                reverted_to = None;
            }
            DomainEventBody::ThreadMetaUpdated(payload) if !title_manual && payload.title.is_some() && event.command_id.is_some() => {
                title_manual = true;
            }
            _ => {}
        }
    }
    LogDerived { reverted_to, title_manual }
}

/// A fold snapshot's `extras`; `None` when they are not this orchestrator's.
pub(crate) fn parse_log_derived(extras: Option<&Map<String, Value>>) -> Option<LogDerived> {
    let extras = extras?;
    let title_manual = extras.get("titleManual")?.as_bool()?;
    let reverted_to = match extras.get("revertedTo")? {
        Value::Null => None,
        count => Some(rt::json::int(count).filter(|count| (0..=MAX_SAFE_INTEGER).contains(count))?),
    };
    Some(LogDerived { reverted_to, title_manual })
}
