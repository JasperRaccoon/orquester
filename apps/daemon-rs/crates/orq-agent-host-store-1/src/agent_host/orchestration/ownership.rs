//! Port of apps/daemon/src/agent-host/orchestration/ownership.ts
//!
//! Agent host: which threads this host may touch.
//!
//! Every thread has exactly one writing host. A host knows two kinds of thread it does NOT own:
//!
//! - **foreign** at boot: the `{ "threadIds": string[] }` file the daemon names in `ORQUESTER_AGENT_HOST_FOREIGN_THREADS`, threads a retiring
//!   host still serves. They stay foreign until `POST /threads/:id/adopt` takes them in ([`ThreadOwnership::adopt`]).
//! - **released** while retiring: `POST /retire` keeps only the threads with live work (the owned set, [`ThreadOwnership::retire`]); every
//!   other thread, loaded or not, known or not, is foreign from then on, and each owned thread joins them once it is released at its first
//!   idle moment ([`ThreadOwnership::begin_release`]). `POST /unretire` takes them all back.
//!
//! A foreign thread is never folded, written, reconciled, swept, indexed, or given a provider session, and every request naming it answers
//! 409 `THREAD_NOT_OWNED` ([`ThreadOwnership::enter`]). A thread being released still counts as owned (the session is closed BEFORE the
//! thread leaves the owned set), but a request that arrives meanwhile waits for the release, then answers as the release left it.
//!
//! Requests in flight are counted per thread ([`ThreadOwnership::enter`], [`ThreadOwnership::track`]): a thread with one is never released,
//! and its end is a moment the retiring host looks at the thread again ([`ThreadOwnership::on_settled`]).
use crate::agent_host::store::AgentThreadStore;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_orchestration_1::agent_host::orchestration::fork::ForkHandoffStore;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::{LaunchConfigStore, ThreadLaunchConfig};
use orq_agent_host_1::agent_host::services::{
    AppendInput, AppendResult, AttachmentFilter, AttachmentPutInput, CopyPagesOptions, EventByteRange, EventCursor, EventRangeResult,
    EventsFromResult, ForeignThreadRead, LoadHeadOptions, PruneAttachmentsInput, SaveFoldSnapshotInput, ThreadStore, ThreadTail,
    UpsertSessionBindingInput,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatErrorCode, AttachmentRef, CommandReceipt, FoldSnapshotFile, ProviderSessionBinding, ThreadHead, ThreadItem, ThreadItemOutputResponse,
    ThreadItemOutputWindowQuery, ThreadItemOutputWindowResponse,
};
use orq_config_3::config_pkg::ForkHandoffRecord;
use rt::{Deferred, Error, Promise, Result};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// A thread id as the host's routes, its foreign-threads file and its store take it: a directory name, never a path.
pub fn is_thread_id(id: &str) -> bool {
    rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").test(id)
}

/// The foreign-threads file, `{ "threadIds": string[] }`. Anything else fails: a host that cannot tell which threads another host
/// serves must not boot and guess.
pub fn parse_foreign_threads_file(raw: &str) -> Result<Vec<String>> {
    let parsed = rt::json::parse(raw)?;
    let thread_ids = parsed.as_object().and_then(|file| file.get("threadIds")).and_then(Value::as_array);
    thread_ids
        .and_then(|ids| ids.iter().map(|id| id.as_str().filter(|id| is_thread_id(id)).map(str::to_owned)).collect())
        .ok_or_else(|| Error::new(r#"The foreign-threads file must be { "threadIds": [<thread id>, …] }."#))
}

/// The 409 every route answers for a thread another host owns.
pub fn thread_not_owned(thread_id: &str) -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::ThreadNotOwned, format!("Thread '{thread_id}' belongs to another agent host."))
        .with_detail(json!({ "threadId": thread_id }))
}

/// The 409 a retiring host answers a thread creation with.
pub fn host_retiring() -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::HostRetiring, "This agent host is retiring and takes no new threads.")
}

/// Ends what [`ThreadOwnership::enter`] counted. Only the first call does anything.
pub type ThreadExit = Rc<dyn Fn()>;

/// [`ThreadOwnership::adopt`]'s finisher: opens the gate the thread's requests wait at.
pub type FinishAdoption = Box<dyn FnOnce()>;

/// [`ThreadOwnership::begin_release`]'s finisher: `true` makes the thread foreign, `false` keeps it owned (the release found live work).
pub type FinishRelease = Box<dyn FnOnce(bool)>;

/// [`ThreadOwnership::enter`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EnterThreadOptions {
    /// A request that only READS a foreign thread (a fork of a parent another host serves) passes uncounted instead of failing.
    pub reads_foreign: bool,
}

/// [`create_thread_ownership`]'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadOwnershipInput {
    /// The threads another host serves at boot.
    pub foreign_thread_ids: Vec<String>,
}

/// Which threads this host owns, and what is in flight for each. Shared as `Rc<ThreadOwnership>`.
pub struct ThreadOwnership {
    /// Boot-foreign threads not adopted yet.
    foreign: RefCell<IndexSet<String>>,
    /// While retiring: the threads still owned. `None` while not retiring.
    owned: RefCell<Option<IndexSet<String>>>,
    /// A release or an adoption under way, per thread: requests wait for its finisher.
    releases: RefCell<IndexMap<String, Deferred<()>>>,
    counts: RefCell<IndexMap<String, i64>>,
    listeners: RefCell<Vec<Rc<dyn Fn(&str)>>>,
}

/// An ownership that owns every thread but the foreign ones named.
pub fn create_thread_ownership(input: ThreadOwnershipInput) -> Rc<ThreadOwnership> {
    Rc::new(ThreadOwnership {
        foreign: RefCell::new(input.foreign_thread_ids.into_iter().collect()),
        owned: RefCell::default(),
        releases: RefCell::default(),
        counts: RefCell::default(),
        listeners: RefCell::default(),
    })
}

impl ThreadOwnership {
    /// True between an accepted `/retire` and an `/unretire`.
    pub fn retiring(&self) -> bool {
        self.owned.borrow().is_some()
    }
    /// True while another host may be serving threads beside this one: this host retires, or it booted with foreign threads it has not
    /// adopted yet. Shared files then need a merge, not an overwrite (the receipts ring).
    pub fn shared(&self) -> bool {
        self.retiring() || !self.foreign.borrow().is_empty()
    }
    /// Owned by another host: boot-foreign and not adopted, or (retiring) released.
    pub fn is_foreign(&self, thread_id: &str) -> bool {
        self.foreign.borrow().contains(thread_id) || self.owned.borrow().as_ref().is_some_and(|owned| !owned.contains(thread_id))
    }
    /// While retiring: the threads this host still owns, releasing ones included, sorted. Else `None`.
    pub fn owned_thread_ids(&self) -> Option<Vec<String>> {
        let mut ids: Vec<String> = self.owned.borrow().as_ref()?.iter().cloned().collect();
        ids.sort_unstable();
        Some(ids)
    }
    /// Take a foreign thread in, owned at once (the adoption's own reconcile writes it), while requests for it wait for the returned
    /// finisher. `None` when it was not foreign (nothing to do). Fails with [`host_retiring`] on a retiring host: only the primary adopts.
    pub fn adopt(self: &Rc<Self>, thread_id: &str) -> Result<Option<FinishAdoption>> {
        if self.retiring() {
            return Err(host_retiring().into());
        }
        if !self.foreign.borrow_mut().shift_remove(thread_id) {
            return Ok(None);
        }
        Ok(Some(self.gate(thread_id)))
    }
    /// A release or an adoption of the thread is under way: requests wait for its finisher.
    fn gate(self: &Rc<Self>, thread_id: &str) -> FinishAdoption {
        let gate = Deferred::new();
        self.releases.borrow_mut().insert(thread_id.to_owned(), gate.clone());
        let (ownership, thread_id) = (self.clone(), thread_id.to_owned());
        Box::new(move || {
            ownership.releases.borrow_mut().shift_remove(&thread_id);
            gate.resolve(());
        })
    }
    /// Retire, keeping `owned`, and answer the owned set, sorted. Repeatable: a second call keeps the current owned set.
    pub fn retire(&self, owned: impl IntoIterator<Item = String>) -> Vec<String> {
        if !self.retiring() {
            let foreign = self.foreign.borrow();
            let kept = owned.into_iter().filter(|thread_id| !foreign.contains(thread_id)).collect();
            *self.owned.borrow_mut() = Some(kept);
        }
        self.owned_thread_ids().unwrap_or_default()
    }
    /// Stop retiring; every released thread is owned again (the boot-foreign ones stay foreign).
    pub fn unretire(&self) {
        *self.owned.borrow_mut() = None;
    }
    /// Start releasing an owned thread, when nothing is in flight for it. `None` when the thread cannot be released now (not retiring,
    /// not owned, already releasing, a request in flight). Requests arriving meanwhile wait for the finisher.
    pub fn begin_release(self: &Rc<Self>, thread_id: &str) -> Option<FinishRelease> {
        let owns = self.owned.borrow().as_ref().is_some_and(|owned| owned.contains(thread_id));
        if !owns || self.releasing(thread_id) || self.counts.borrow().contains_key(thread_id) {
            return None;
        }
        let finish = self.gate(thread_id);
        let (ownership, thread_id) = (self.clone(), thread_id.to_owned());
        Some(Box::new(move |released| {
            if released && let Some(owned) = ownership.owned.borrow_mut().as_mut() {
                owned.shift_remove(&thread_id);
            }
            finish();
        }))
    }
    /// True while the finisher of [`Self::begin_release`] (or of [`Self::adopt`]) has not run for the thread.
    pub fn releasing(&self, thread_id: &str) -> bool {
        self.releases.borrow().contains_key(thread_id)
    }
    /// The gate of one request for a thread: waits out a release or an adoption in flight, then fails with [`thread_not_owned`] for a foreign
    /// thread, else counts the request in flight until the returned exit runs. With nothing to wait for, the request is already counted when
    /// this returns.
    pub fn enter(self: &Rc<Self>, thread_id: &str, options: EnterThreadOptions) -> Promise<Result<ThreadExit>> {
        let (ownership, thread_id) = (self.clone(), thread_id.to_owned());
        rt::spawn(async move {
            loop {
                let release = ownership.releases.borrow().get(&thread_id).map(Deferred::promise);
                let Some(release) = release else { break };
                release.await;
            }
            if ownership.is_foreign(&thread_id) {
                if options.reads_foreign {
                    return Ok(Rc::new(|| {}) as ThreadExit);
                }
                return Err(thread_not_owned(&thread_id).into());
            }
            Ok(ownership.count(&thread_id))
        })
    }
    fn count(self: &Rc<Self>, thread_id: &str) -> ThreadExit {
        *self.counts.borrow_mut().entry(thread_id.to_owned()).or_insert(0) += 1;
        let (ownership, thread_id, done) = (self.clone(), thread_id.to_owned(), Cell::new(false));
        Rc::new(move || {
            if !done.replace(true) {
                ownership.settle_one(&thread_id);
            }
        })
    }
    fn settle_one(&self, thread_id: &str) {
        {
            let mut counts = self.counts.borrow_mut();
            let left = counts.get(thread_id).copied().unwrap_or(1) - 1;
            if left > 0 {
                counts.insert(thread_id.to_owned(), left);
                return;
            }
            counts.shift_remove(thread_id);
        }
        // By index: a listener may add another while they are told.
        let mut index = 0;
        loop {
            let listener = self.listeners.borrow().get(index).cloned();
            let Some(listener) = listener else { break };
            listener(thread_id);
            index += 1;
        }
    }
    /// Count internal work (an effect) for an owned thread while `work` runs; answers what it answers.
    pub fn track<T: Clone + 'static>(self: &Rc<Self>, thread_id: &str, work: Promise<T>) -> Promise<T> {
        let exit = self.count(thread_id);
        rt::spawn(async move {
            let answer = work.await;
            exit();
            answer
        })
    }
    /// Requests and tracked work in flight for the thread.
    pub fn in_flight(&self, thread_id: &str) -> i64 {
        self.counts.borrow().get(thread_id).copied().unwrap_or(0)
    }
    /// Every thread with a request or tracked work in flight.
    pub fn in_flight_thread_ids(&self) -> Vec<String> {
        self.counts.borrow().keys().cloned().collect()
    }
    /// Told whenever a thread's last request or tracked work ends. For the ownership's life: a listener that would keep its owner alive holds
    /// a `Weak`.
    pub fn on_settled(&self, listener: impl Fn(&str) + 'static) {
        self.listeners.borrow_mut().push(Rc::new(listener));
    }
}

/// A store [`guard_thread_writes`] wraps. TS wraps any object in a `Proxy` over a table of its writing methods; here each trait has its own
/// wrapper, which passes reads through and refuses these writes:
///
/// - the thread store: `append`, `save_fold_snapshot`, `save_head`, `upsert_session_binding`, `put_receipt`, `put_attachment`,
///   `prune_attachments` (when it names a thread), `delete_thread`, `copy_pages` (by the thread copied INTO), and `log_raw_frame`, which is
///   dropped rather than refused (a diagnostic, never awaited);
/// - `launch.json` and `fork-handoff.json`: `save`.
pub trait GuardThreadWrites {
    /// `self` behind the guard.
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self>;
}
impl GuardThreadWrites for dyn AgentThreadStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        Rc::new(Guarded { store: self, ownership })
    }
}
impl GuardThreadWrites for dyn LaunchConfigStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        Rc::new(Guarded { store: self, ownership })
    }
}
impl GuardThreadWrites for dyn ForkHandoffStore {
    fn guarded(self: Rc<Self>, ownership: Rc<ThreadOwnership>) -> Rc<Self> {
        Rc::new(Guarded { store: self, ownership })
    }
}

/// A store behind the guard.
struct Guarded<S: ?Sized> {
    store: Rc<S>,
    ownership: Rc<ThreadOwnership>,
}
impl<S: ?Sized> Guarded<S> {
    /// `write`, unless another host owns the thread.
    fn write<T: Clone>(&self, thread_id: &str, write: impl FnOnce(&S) -> Promise<Result<T>>) -> Promise<Result<T>> {
        match self.check(thread_id) {
            Ok(()) => write(&self.store),
            Err(error) => Promise::resolved(Err(error)),
        }
    }
    fn check(&self, thread_id: &str) -> Result<()> {
        if self.ownership.is_foreign(thread_id) { Err(thread_not_owned(thread_id).into()) } else { Ok(()) }
    }
}

impl ThreadStore for Guarded<dyn AgentThreadStore> {
    fn append(&self, input: AppendInput) -> Promise<Result<AppendResult>> {
        self.write(&input.thread_id.clone(), |store| store.append(input))
    }
    fn read_tail(&self, thread_id: &str, after_seq: i64) -> Promise<Result<Option<ThreadTail>>> {
        self.store.read_tail(thread_id, after_seq)
    }
    fn read_all(&self, thread_id: &str) -> Promise<Result<ThreadTail>> {
        self.store.read_all(thread_id)
    }
    fn read_events_from(&self, thread_id: &str, input: EventCursor) -> Promise<Result<EventsFromResult>> {
        self.store.read_events_from(thread_id, input)
    }
    fn read_event_range(&self, thread_id: &str, input: EventByteRange) -> Promise<Result<EventRangeResult>> {
        self.store.read_event_range(thread_id, input)
    }
    fn last_seq(&self, thread_id: &str) -> Promise<Result<i64>> {
        self.store.last_seq(thread_id)
    }
    fn load_fold_snapshot(&self, thread_id: &str) -> Promise<Result<Option<FoldSnapshotFile>>> {
        self.store.load_fold_snapshot(thread_id)
    }
    fn save_fold_snapshot(&self, input: SaveFoldSnapshotInput<'_>) -> Promise<Result<()>> {
        self.write(input.thread_id, |store| store.save_fold_snapshot(input.clone()))
    }
    fn load_head(&self, thread_id: &str, options: LoadHeadOptions) -> Promise<Result<Option<ThreadHead>>> {
        self.store.load_head(thread_id, options)
    }
    fn save_head(&self, head: &ThreadHead) -> Promise<Result<()>> {
        self.write(&head.id, |store| store.save_head(head))
    }
    fn load_binding(&self, thread_id: &str) -> Promise<Result<Option<ProviderSessionBinding>>> {
        self.store.load_binding(thread_id)
    }
    fn upsert_session_binding(&self, input: UpsertSessionBindingInput) -> Promise<Result<ProviderSessionBinding>> {
        self.write(&input.thread_id.clone(), |store| store.upsert_session_binding(input))
    }
    fn list_threads(&self) -> Promise<Result<Vec<String>>> {
        self.store.list_threads()
    }
    fn delete_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        self.write(thread_id, |store| store.delete_thread(thread_id))
    }
    fn get_receipt(&self, command_id: &str) -> Promise<Result<Option<CommandReceipt>>> {
        self.store.get_receipt(command_id)
    }
    fn put_receipt(&self, receipt: CommandReceipt) -> Promise<Result<()>> {
        self.write(&receipt.thread_id.clone(), |store| store.put_receipt(receipt))
    }
    fn put_attachment(&self, input: AttachmentPutInput) -> Promise<Result<AttachmentRef>> {
        self.write(&input.thread_id.clone(), |store| store.put_attachment(input))
    }
    fn resolve_attachment(&self, thread_id: &str, attachment_id: &str) -> Promise<Result<String>> {
        self.store.resolve_attachment(thread_id, attachment_id)
    }
    fn copy_pages(
        &self,
        from_thread_id: &str,
        to_thread_id: &str,
        keep: AttachmentFilter,
        options: CopyPagesOptions,
    ) -> Option<Promise<Result<Vec<String>>>> {
        match self.check(to_thread_id) {
            Ok(()) => self.store.copy_pages(from_thread_id, to_thread_id, keep, options),
            Err(error) => Some(Promise::resolved(Err(error))),
        }
    }
    fn prune_attachments(&self, input: PruneAttachmentsInput) -> Promise<Result<()>> {
        match input.thread_id.clone() {
            Some(thread_id) => self.write(&thread_id, |store| store.prune_attachments(input)),
            None => self.store.prune_attachments(input),
        }
    }
    fn log_raw_frame(&self, thread_id: &str, frame: &Value) {
        if !self.ownership.is_foreign(thread_id) {
            self.store.log_raw_frame(thread_id, frame);
        }
    }
    fn drain(&self) -> Promise<Result<()>> {
        self.store.drain()
    }
}

impl AgentThreadStore for Guarded<dyn AgentThreadStore> {
    fn thread_error(&self, thread_id: &str) -> Option<String> {
        self.store.thread_error(thread_id)
    }
    fn reread_thread(&self, thread_id: &str) -> Promise<Option<String>> {
        self.store.reread_thread(thread_id)
    }
    fn pending_attachments_dir(&self) -> Option<String> {
        self.store.pending_attachments_dir()
    }
    fn read_item(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        self.store.read_item(thread_id, item_id)
    }
    fn read_tool_output(&self, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        self.store.read_tool_output(thread_id, item_id)
    }
    fn read_tool_output_window(
        &self,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        self.store.read_tool_output_window(thread_id, item_id, window)
    }
    fn read_thread_read_only(&self, thread_id: &str) -> Promise<Result<Option<ForeignThreadRead>>> {
        self.store.read_thread_read_only(thread_id)
    }
    fn refresh_receipts(&self) -> Promise<Result<()>> {
        self.store.refresh_receipts()
    }
    fn sweep_startup(&self) -> Promise<Result<()>> {
        self.store.sweep_startup()
    }
    fn drop_idle_replay_cursors(&self, now_ms: Option<i64>) -> i64 {
        self.store.drop_idle_replay_cursors(now_ms)
    }
    fn close(&self) {
        self.store.close();
    }
}

#[async_trait(?Send)]
impl LaunchConfigStore for Guarded<dyn LaunchConfigStore> {
    async fn load(&self, thread_id: &str) -> Result<Option<ThreadLaunchConfig>> {
        self.store.load(thread_id).await
    }
    async fn save(&self, thread_id: &str, config: &ThreadLaunchConfig) -> Result<()> {
        self.check(thread_id)?;
        self.store.save(thread_id, config).await
    }
    async fn remove(&self, thread_id: &str) -> Result<()> {
        self.check(thread_id)?;
        self.store.remove(thread_id).await
    }
}

#[async_trait(?Send)]
impl ForkHandoffStore for Guarded<dyn ForkHandoffStore> {
    async fn load(&self, thread_id: &str) -> Result<Option<ForkHandoffRecord>> {
        self.store.load(thread_id).await
    }
    async fn save(&self, thread_id: &str, record: &ForkHandoffRecord) -> Result<()> {
        self.check(thread_id)?;
        self.store.save(thread_id, record).await
    }
}

/// Ownership, held at the one place every thread write passes: the store, wrapped so a write naming a thread this host does not own
/// never reaches its files, whatever path asked for it (a timer that still holds a released runtime, a late adapter row, a route), and
/// fails with [`thread_not_owned`]. Reads pass through untouched. A thread being released is still owned, so its last rows land.
pub fn guard_thread_writes<S: GuardThreadWrites + ?Sized>(store: Rc<S>, ownership: Rc<ThreadOwnership>) -> Rc<S> {
    store.guarded(ownership)
}
