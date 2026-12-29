//! Host updates: retire, release, adopt; then the drain and the stop (orchestrator.ts 9334–9641).
use super::state::*;
use super::*;
use super::commit::PersistSessionOptions;
use super::continuation::binding_status;
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::{IngestionDrainOptions, LoadHeadOptions};
use orq_agent_host_boxes_1::agent_host::adapter::StopSessionOptions;
use orq_agent_host_index_1::agent_host::index::{CatchUpInput, IndexedThreadMeta};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::thread_not_found;
use orq_agent_host_orchestration_3::agent_host::orchestration::continuation_policy::request_pending;
use orq_agent_host_store_1::agent_host::orchestration::retire::{RETIRE_RELEASE_BACKSTOP_MS, RetireLiveWork};
use orq_api_agent_chat_13::api_pkg::agent_chat::{ProviderSessionStatus, ThreadSessionState, ThreadSessionStatus};
use serde_json::json;

impl Core {
    /// What keeps a thread on a retiring host: see [`RetireLiveWork`].
    pub(crate) fn retire_live_work(self: &Rc<Self>, thread_id: &str) -> Option<RetireLiveWork> {
        if self.loading_runtimes.borrow().contains_key(thread_id) || self.ownership.in_flight(thread_id) > 0 {
            return Some(RetireLiveWork::Busy);
        }
        // A continuation waiting to try its start again is a turn on its way.
        if self.continuation_retry_timers.borrow().contains_key(thread_id) {
            return Some(RetireLiveWork::Turn);
        }
        // A goal pause that outlived its deadline may land yet: its mark must be written here.
        if self.late_pauses.borrow().contains(thread_id) {
            return Some(RetireLiveWork::Goal);
        }
        let runtime = &self.runtime(thread_id)?;
        let head = self.head_of(runtime)?;
        if runtime.deleted.get() {
            return None;
        }
        if self.turn_is_active(runtime)
            || matches!(self.current_session(runtime).status, ThreadSessionStatus::Starting | ThreadSessionStatus::Running)
            || runtime.compacting.borrow().is_some()
            || !runtime.queued_turns.borrow().is_empty()
            || runtime.history_buffer.borrow().is_some()
            // An approval or a question waits for the user (`continuation_policy`).
            || request_pending(&runtime.state.borrow().pending)
        {
            return Some(RetireLiveWork::Turn);
        }
        // The live work `/health` and the stop's revival read (`live_work_of`): the liveness registry's.
        if !self.liveness.live_tasks(thread_id).is_empty() {
            return Some(RetireLiveWork::Background);
        }
        if runtime.pending_wake.borrow().is_some() {
            return Some(RetireLiveWork::Wake);
        }
        // A goal held for the handover (its mark on the head) goes with the thread: the adopting host's reconcile resumes it. One still
        // continuing is held first.
        let continuing = !runtime.goal_held_for_handover.get() && self.goal_continuing_now(runtime, &head, self.adapter(head.adapter).as_ref());
        continuing.then_some(RetireLiveWork::Goal)
    }

    /// Hold the thread's continuing goal for the adopting host, asked again only `RETIRE_RELEASE_BACKSTOP_MS` after a refusal.
    pub(crate) fn hold_goal_for_retire(self: &Rc<Self>, thread_id: &str) {
        let Some(runtime) = self.runtime(thread_id) else { return };
        let Some(adapter) = self.holdable_goal_adapter(&runtime) else { return };
        let now = self.now_ms();
        let asked = self.retire_hold_asked_at.borrow().get(thread_id).copied();
        if asked.is_some_and(|asked| now - asked < RETIRE_RELEASE_BACKSTOP_MS) {
            return;
        }
        self.retire_hold_asked_at.borrow_mut().insert(thread_id.to_owned(), now);
        self.hold_goal(&runtime, &adapter).detach();
    }

    /// The release of one owned thread, on its effect queue behind everything it owes the provider: its live work checked once more, its provider session
    /// closed as a restart closes it (cursor kept), its session written `stopped`, its head and every queued write flushed, all while the thread is still
    /// owned, and only then dropped from memory. False when live work came back meanwhile.
    pub(crate) async fn release_thread(self: &Rc<Self>, thread_id: &str) -> Result<bool> {
        let loading = self.loading_runtimes.borrow().get(thread_id).cloned();
        if let Some(loading) = loading {
            let _ = loading.await;
        }
        self.boot_settle_pending.borrow_mut().shift_remove(thread_id);
        self.goal_resume_pending.borrow_mut().shift_remove(thread_id);
        let Some(runtime) = self.runtime(thread_id) else { return Ok(true) };
        runtime.commands.drain().await;
        let (core, thread) = (self.clone(), runtime.clone());
        runtime.effects.run(move || async move { core.release_runtime(&thread).await }).await
    }

    /// [`Self::release_thread`]'s work on the effect queue.
    async fn release_runtime(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<bool> {
        let thread_id = runtime.id.as_str();
        if self.retire_live_work(thread_id).is_some() {
            return Ok(false);
        }
        let head = self.head_of(runtime);
        let adapter = head.as_ref().and_then(|head| self.adapter(head.adapter));
        let watchdog = runtime.watchdog.take();
        if let Some(watchdog) = watchdog {
            watchdog.stop();
        }
        let with_session = adapter.filter(|adapter| adapter.has_session(thread_id));
        if let Some(adapter) = &with_session
            && let Err(error) = adapter.stop_session(thread_id, StopSessionOptions::default()).await
        {
            // A session that may still run is never handed over: the thread stays, and is looked at again at its next event or the backstop.
            self.logger.warn(
                &format!("agent-host: could not close {thread_id}'s provider session; it stays on this host"),
                Some((&error).into()),
            );
            return Ok(false);
        }
        runtime.bound.replace(None);
        self.release_provider_threads(thread_id);
        if head.is_some() && !runtime.deleted.get() {
            if with_session.is_some() {
                self.upsert_binding(runtime, binding_status(ProviderSessionStatus::Stopped)).await;
                let session = ThreadSessionState { status: ThreadSessionStatus::Stopped, active_turn_id: None, ..self.current_session(runtime) };
                self.persist_session(runtime, session, PersistSessionOptions::default()).await?;
            }
            self.save_head_now(runtime).await;
        }
        let _ = self.ingestion.flush_thread(thread_id).await;
        runtime.captures.drain().await;
        runtime.commands.drain().await;
        self.store.drain().await?;
        for timers in [&self.pending_wake_timers, &self.continuation_retry_timers] {
            let timer = timers.borrow_mut().shift_remove(thread_id);
            if let Some(timer) = timer {
                timer.clear();
            }
        }
        self.goals_held.borrow_mut().shift_remove(thread_id);
        self.goal_hold_idle_since.borrow_mut().shift_remove(thread_id);
        self.goal_hold_released.borrow_mut().shift_remove(thread_id);
        self.retire_hold_asked_at.borrow_mut().shift_remove(thread_id);
        self.live_usage_limits.borrow_mut().shift_remove(thread_id);
        runtime.subscribers.borrow_mut().clear();
        let _ = self.ingestion.forget(thread_id).await;
        self.runtimes.borrow_mut().shift_remove(thread_id);
        self.released_while_retiring.borrow_mut().insert(thread_id.to_owned());
        Ok(true)
    }

    /// Every thread an adapter has a session for, in adapter then session order.
    pub(crate) fn live_session_thread_ids(self: &Rc<Self>) -> IndexSet<String> {
        self.all_adapters().iter().flat_map(|(_, adapter)| adapter.list_sessions()).map(|session| session.thread_id).collect()
    }

    /// The adoption's last step, never awaited: the index brought up to the adopted thread's log from its cursor. A failure is logged.
    pub(crate) async fn catch_up_adopted_index(self: &Rc<Self>, thread_id: &str) {
        let Some(index) = self.index() else { return };
        let caught_up = async {
            let Some(head) = self.store.load_head(thread_id, LoadHeadOptions { seed_runtime: Some(false) }).await? else {
                // Gone while another host held it (deleted there): its rows are a cache of nothing.
                index.delete_thread(thread_id);
                return Ok(());
            };
            let (store, read_id) = (self.store.clone(), thread_id.to_owned());
            let input = CatchUpInput {
                meta: IndexedThreadMeta { thread_id: thread_id.to_owned(), project_path: head.project_path, title: head.title },
                log_seq: self.store.last_seq(thread_id).await?,
                read: Rc::new(move |cursor| Box::pin(store.read_events_from(&read_id, cursor))),
            };
            index.catch_up(input).await;
            Ok::<(), Error>(())
        };
        if let Err(error) = caught_up.await {
            self.logger.warn(&format!("agent-host: the thread index could not catch up the adopted {thread_id}"), Some((&error).into()));
        }
    }

    pub(crate) fn adopt_thread(self: &Rc<Self>, thread_id: &str) -> Promise<Result<bool>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let running = core.adoptions.borrow().get(&thread_id).cloned();
            if let Some(running) = running {
                let _ = running.await;
                return Ok(false);
            }
            // A thread whose directory is gone (deleted on the host that held it) is answered 404, which the daemon reads as "gone"; its index rows are a cache
            // of nothing.
            if !core.store.list_threads().await?.contains(&thread_id) {
                if let Some(finish) = core.ownership.adopt(&thread_id)? {
                    finish();
                }
                if let Some(index) = core.index() {
                    index.delete_thread(&thread_id);
                }
                return Err(thread_not_found(&thread_id).into());
            }
            // Off the foreign set first (fails with HOST_RETIRING on a retiring host): the reconcile below loads and writes the thread, which only an owner may.
            // Requests for it wait meanwhile. It answers once the thread is servable: a continuation the reconcile starts runs on.
            let Some(finish) = core.ownership.adopt(&thread_id)? else { return Ok(false) };
            let (host, id) = (core.clone(), thread_id.clone());
            let run: Promise<Result<bool>> = rt::spawn(async move {
                if let Err(error) = host.reconcile_adopted(&id).await {
                    host.logger.warn(&format!("agent-host: the reconcile of the adopted {id} failed"), Some((&error).into()));
                }
                finish();
                host.start_goal_resumes();
                host.start_index_catch_up(&id);
                host.logger.info("agent-host: adopted a thread from another host", Some(json!({ "threadId": id }).into()));
                Ok(true)
            });
            core.adoptions.borrow_mut().insert(thread_id.clone(), run.clone());
            let adopted = run.await;
            core.adoptions.borrow_mut().shift_remove(&thread_id);
            adopted
        })
    }

    async fn reconcile_adopted(self: &Rc<Self>, thread_id: &str) -> Result<()> {
        // A command the old host accepted and the daemon retries here answers its receipt.
        if let Err(error) = self.store.refresh_receipts().await {
            self.logger.warn("agent-host: could not read the receipts another host wrote", Some((&error).into()));
        }
        // Nothing the previous owner left running for it may run beside the session resumed here.
        if let Some(stop_foreign) = &self.options.stop_foreign_provider_processes {
            stop_foreign(thread_id).await?;
        }
        // Exactly the boot's per-thread reconcile: an orphan settled or continued, a marker or a revival applied, a pending wake delivered, a held goal queued
        // for its resume.
        self.reconcile_thread(thread_id, &self.live_session_thread_ids()).await
    }

    /// [`Self::catch_up_adopted_index`], in [`Core::index_catch_ups`] while it runs.
    fn start_index_catch_up(self: &Rc<Self>, thread_id: &str) {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        let catch_up = rt::spawn(async move { core.catch_up_adopted_index(&thread_id).await });
        self.index_catch_ups.borrow_mut().push(catch_up.clone());
        let core = self.clone();
        rt::spawn(async move {
            catch_up.clone().await;
            core.index_catch_ups.borrow_mut().retain(|running| !running.ptr_eq(&catch_up));
        })
        .detach();
    }

    pub(crate) fn retire(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        // What the boot left owed (`boot_settle_pending`, `goal_resume_pending`) stays: a foreign thread is never loaded nor resumed here, and an unretire owes it
        // again.
        let core = self.clone();
        self.when_ready(move || async move { Ok(core.retirement.retire().await) })
    }

    pub(crate) fn unretire(self: &Rc<Self>) -> Promise<Result<Vec<String>>> {
        let core = self.clone();
        self.when_ready(move || async move {
            let kept = core.ownership.owned_thread_ids().unwrap_or_default();
            core.retirement.unretire();
            // A release already under way ends first: its thread is brought back in with the others.
            core.retirement.drain().await;
            let taken = core.released_while_retiring.take();
            // Each released thread comes back as a thread from a stopped host does: a handover mark its release left (a held goal) is acted on again.
            let live = core.live_session_thread_ids();
            for thread_id in &taken {
                if let Err(error) = core.reconcile_thread(thread_id, &live).await {
                    core.logger.warn(&format!("agent-host: the reconcile of {thread_id} after an unretire failed"), Some((&error).into()));
                }
            }
            core.start_goal_resumes();
            // Holds a retirement made with no lease behind them are let go of here.
            core.check_goal_hold_lease();
            let served: IndexSet<String> = kept.into_iter().chain(taken).collect();
            let mut served: Vec<String> = served.into_iter().collect();
            rt::sort::sort(&mut served);
            Ok(served)
        })
    }

    /// Every queue flushed, twice over what a queue feeds. `final_`: the teardown's, which also releases what ingestion held back and starts no release.
    pub(crate) async fn drain(self: &Rc<Self>, final_: bool) -> Result<()> {
        self.retirement.drain().await;
        if !final_ {
            let catch_ups = self.index_catch_ups.borrow().clone();
            for catch_up in catch_ups {
                catch_up.await;
            }
        }
        let goal_resumes = self.goal_resumes.borrow().clone();
        goal_resumes.await;
        for runtime in self.all_runtimes() {
            runtime.commands.drain().await;
            runtime.effects.drain().await;
            runtime.captures.drain().await;
            runtime.commands.drain().await;
        }
        // The teardown's drain is final: ingestion also releases what it held back.
        self.ingestion.drain(IngestionDrainOptions { final_ }).await?;
        self.store.drain().await?;
        for runtime in self.all_runtimes() {
            runtime.captures.drain().await;
            runtime.commands.drain().await;
        }
        // Host updates: what settled just now may owe a release (never at the teardown).
        if !final_ {
            self.retirement.settle().await;
        }
        Ok(())
    }

    /// The first call runs [`Self::run_stop`]; every other waits for it.
    pub(crate) fn stop(self: &Rc<Self>) -> Promise<Result<()>> {
        let stopping = self.stopping.borrow().clone();
        stopping.unwrap_or_else(|| {
            let core = self.clone();
            let stopping = rt::spawn(async move { core.run_stop().await });
            self.stopping.replace(Some(stopping.clone()));
            stopping
        })
    }

    pub(crate) async fn run_stop(self: &Rc<Self>) -> Result<()> {
        self.stopped.set(true);
        self.retirement.stop();
        // A held goal is the next host's to resume (its mark is on the head, which the saves below rewrite with it), never this host's.
        if let Some(timer) = self.goal_hold_timer.take() {
            timer.clear();
        }
        for runtime in self.all_runtimes() {
            let watchdog = runtime.watchdog.borrow().clone();
            if let Some(watchdog) = watchdog {
                watchdog.stop();
            }
        }
        // A pending wake's mark stays on the head for the next host; only this host's expiry clocks go. Likewise a continuation waiting to retry: its
        // prepared marker is the next host's.
        for timers in [&self.pending_wake_timers, &self.continuation_retry_timers] {
            for (_, timer) in timers.take() {
                timer.clear();
            }
        }
        self.drain(true).await?;
        let mut visited = Vec::new();
        while let Some(runtime) = self.next_runtime(&mut visited) {
            self.note_work_the_teardown_stopped(&runtime).await;
        }
        self.drain(true).await?;
        visited.clear();
        while let Some(runtime) = self.next_runtime(&mut visited) {
            self.save_head_now(&runtime).await;
        }
        Ok(())
    }

    /// The next step of TS's `for (const runtime of runtimes.values())` with a wait in its body: a runtime loaded meanwhile is visited too, one deleted is not.
    fn next_runtime(&self, visited: &mut Vec<Rc<ThreadRuntime>>) -> Option<Rc<ThreadRuntime>> {
        let next = self.runtimes.borrow().values().find(|runtime| !visited.iter().any(|seen| Rc::ptr_eq(seen, runtime))).cloned()?;
        visited.push(next.clone());
        Some(next)
    }
}
