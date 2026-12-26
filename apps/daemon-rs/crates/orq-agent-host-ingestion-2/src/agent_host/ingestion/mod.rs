//! Port of apps/daemon/src/agent-host/ingestion/index.ts
// Ported from T3 Code (MIT): apps/server/src/orchestration/Layers/ProviderRuntimeIngestion.ts
//!
//! Ingestion: the runtime → domain hop (spec §5.1 ingestion rules, §5.6 batching).
//!
//! This is where the §5.1 rules live, so no adapter decides which runtime event becomes a message, an activity, a session transition or
//! nothing at all. It is also the write-side batcher of §5.6: assistant, reasoning and plan deltas buffer per message and flush every 250 ms
//! or 8 KB, whichever first.
//!
//! Batching uses the host timer clock; timestamps and event ids are provided by the orchestration boundary.
//!
//! Invariants:
//! - **it never fails on a provider event.** A malformed frame produces a `runtime.warning` activity and ingestion continues (§10);
//! - **per-thread ordering is total.** Domain events reach `sink` in the order they were produced, one `sink` call at a time per thread;
//! - **a `tool.updated` row is persisted already slimmed** (§5.6), because a streaming update's `data` carries the whole output accumulated
//!   so far.
use indexmap::IndexSet;
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, Ingestion, IngestionDrainOptions, LivenessRegistry};
use orq_agent_host_boxes_1::agent_host::adapter::{Clock, IdGen, LogDetail};
use orq_agent_host_orchestration_2::agent_host::orchestration::runtime_seams::system_clock;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, RuntimeEvent, ThreadSessionState};
use rt::{LocalBoxFuture, Promise, Result};
use std::rc::{Rc, Weak};

pub mod buffer;
pub mod test_harness;

pub use orq_agent_host_ingestion_1::agent_host::ingestion::coalesce::{project_snapshot_activities, slim_activity_event};

/// What the host knows about a thread that ingestion cannot derive from the event stream alone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IngestionThreadContext {
    /// The head's session state, used as the base after a host restart.
    pub session: Option<ThreadSessionState>,
    /// The adapter that produced this thread's frames, stamped into `DomainEventMetadata::adapter_key` (§5.1). Without it a forensic read of
    /// `events.ndjson` can only join against the head's *current* adapter, which a model change may have moved (R5 #17).
    pub adapter: Option<AgentAdapterId>,
    /// True when the user renamed the thread. §5.1: a manual rename is **never** overwritten by `thread.metadata.updated`.
    pub title_manual: bool,
}

/// `{ warn(message, detail?) }`: the part of the host's logger ingestion uses.
pub trait IngestionLogger {
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>);
}

/// `(thread_id, events)`: where translated domain events go. Called once at a time per thread; a failure is logged, never raised.
pub type IngestionSink = Rc<dyn Fn(&str, Vec<AppendableDomainEvent>) -> LocalBoxFuture<'static, Result<()>>>;
/// `thread_id` → the head's view of the thread. A failure is logged and reads as `None`.
pub type ThreadContextLookup = Rc<dyn Fn(&str) -> Result<Option<IngestionThreadContext>>>;
/// [`IngestionOptions::placeholder_checkpoint`].
pub type PlaceholderCheckpointHook = Rc<dyn Fn(PlaceholderCheckpointInput) -> Result<Option<PlaceholderCheckpoint>>>;
/// [`IngestionOptions::on_account_event`].
pub type AccountEventHook = Rc<dyn Fn(&RuntimeEvent) -> Result<()>>;

/// What [`PlaceholderCheckpointHook`] is asked about.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaceholderCheckpointInput {
    pub thread_id: String,
    pub turn_id: String,
    pub event_id: String,
    pub created_at: String,
}

/// What [`PlaceholderCheckpointHook`] answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaceholderCheckpoint {
    pub turn_count: i64,
}

/// Session-tool secrets (design 2026-10-14 §5 "Secrets", `session-tools/secret-redaction.ts`). Nothing here fails: an implementer that cannot
/// check something fails closed.
pub trait IngestionSecrets {
    /// Every runtime event passes here before anything else reads it, so no value a tool handed the thread reaches a row, a log line or the
    /// index. The same `Rc` when nothing changed.
    fn redact_event(&self, event: Rc<RuntimeEvent>) -> Rc<RuntimeEvent>;
    /// The rows about to be written, streamed text masked after joining; `final_` releases every held tail (the thread's flush). `mint_id`
    /// names a release row. The default, TS's absent method, passes them on.
    fn mask_outgoing(&self, _thread_id: &str, events: Vec<AppendableDomainEvent>, _mint_id: &dyn Fn() -> String, _final_: bool) -> Vec<AppendableDomainEvent> {
        events
    }
    /// Drops a released thread's values.
    fn forget(&self, thread_id: &str);
}

/// What [`create_ingestion`] is built with. [`Self::new`] takes the two required ones.
#[derive(Clone)]
pub struct IngestionOptions {
    /// The store's append, in order, per thread.
    pub sink: IngestionSink,
    /// Fed on every task transition (§3.1 background liveness).
    pub liveness: Rc<dyn LivenessRegistry>,
    /// `None`: the system clock.
    pub clock: Option<Rc<dyn Clock>>,
    /// `None`: `evt_…` ids of the time, a counter and a random suffix.
    pub id_gen: Option<Rc<dyn IdGen>>,
    /// The head's view of a thread (§5.1 title rule, §3.3 restart, §5.1 metadata).
    pub thread_context: Option<ThreadContextLookup>,
    /// §5.4: `turn.diff.updated` produces a **placeholder** checkpoint. The turn count is the checkpoint service's to know, so it is resolved
    /// through this hook; `None` (no git repo, a real checkpoint already exists, the turn is not running) skips the placeholder. A failure is
    /// logged and skips it too.
    pub placeholder_checkpoint: Option<PlaceholderCheckpointHook>,
    /// §5.1: `auth.status` and `account.rate-limits.updated`, the only two events it is called with, are **not thread facts**: they update the
    /// provider snapshot (§6.3). Ingestion writes nothing for them and hands them here. A failure is logged.
    pub on_account_event: Option<AccountEventHook>,
    pub logger: Option<Rc<dyn IngestionLogger>>,
    /// The host's registered session-tool names (design 2026-10-14 §1.5): an MCP call naming one is stamped `data.sessionTool`, the provenance
    /// marker slimming and the UI read. `None`: no session tools, nothing stamped.
    pub session_tool_names: Option<Rc<IndexSet<String>>>,
    pub secrets: Option<Rc<dyn IngestionSecrets>>,
}
impl IngestionOptions {
    /// The required ones, every other absent.
    pub fn new(sink: IngestionSink, liveness: Rc<dyn LivenessRegistry>) -> Self {
        Self {
            sink,
            liveness,
            clock: None,
            id_gen: None,
            thread_context: None,
            placeholder_checkpoint: None,
            on_account_event: None,
            logger: None,
            session_tool_names: None,
            secrets: None,
        }
    }
}

/// Ids when the caller injects none.
fn default_id_gen() -> Rc<dyn IdGen> {
    todo!()
}

/// [`create_ingestion`]'s closure. Its threads are `Rc`s in one `RefCell` map, each with its own cells: a buffer or coalescing timer holds
/// `Weak`s of this and of its thread, and no borrow is held while `sink`, a hook, the logger, `secrets` or `liveness` runs.
struct HostIngestion {
    me: Weak<HostIngestion>,
    options: IngestionOptions,
    clock: Rc<dyn Clock>,
    ids: Rc<dyn IdGen>,
}

impl Ingestion for HostIngestion {
    fn ingest(&self, event: Rc<RuntimeEvent>) -> Promise<Result<()>> {
        let _ = event;
        todo!()
    }
    fn flush_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let _ = (thread_id, turn_id);
        todo!()
    }
    fn finalize_reasoning(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        let _ = (thread_id, turn_id);
        todo!()
    }
    fn flush_thread(&self, thread_id: &str) -> Promise<Result<()>> {
        let _ = thread_id;
        todo!()
    }
    fn forget(&self, thread_id: &str) -> Promise<Result<()>> {
        let _ = thread_id;
        todo!()
    }
    fn drain(&self, options: IngestionDrainOptions) -> Promise<Result<()>> {
        let _ = options;
        todo!()
    }
}

/// The host's ingestion. Keep the `Rc`: a pending buffer or coalescing timer of a dropped one delivers nothing.
pub fn create_ingestion(options: IngestionOptions) -> Rc<dyn Ingestion> {
    let clock = options.clock.clone().unwrap_or_else(system_clock);
    let ids = options.id_gen.clone().unwrap_or_else(default_id_gen);
    Rc::new_cyclic(|me| HostIngestion { me: me.clone(), options, clock, ids })
}
