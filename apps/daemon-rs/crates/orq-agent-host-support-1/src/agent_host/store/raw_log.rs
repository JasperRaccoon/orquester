//! Port of apps/daemon/src/agent-host/store/raw-log.ts
//!
//! `raw.ndjson`: the untranslated provider-frame log (spec §3.1). Ported in spirit from T3 Code (MIT):
//! `apps/server/src/provider/Layers/EventNdjsonLogger.ts`.
//!
//! What this writer owes, all of it from §3.1:
//! - **one writer per thread.** Two writers rotating the same file race, so the store hands out exactly one.
//! - **best-effort, never blocking.** `write()` is synchronous bookkeeping into a bounded buffer; the flush is what touches
//!   the disk, and a writer that cannot open its file degrades to a no-op.
//! - **bounded.** 10 MiB per file, 10 files and 14 days per thread, plus per-record caps on string length, field count and
//!   nesting depth. The total-bytes ceiling is host-wide and lives in [`prune_raw_log_directory`].
//! - **redacted.** Every record is scrubbed structurally (env-shaped maps, credential-named keys) and then textually
//!   ([`redact_stderr`](crate::agent_host::support::stderr::redact_stderr)) before a byte reaches the file.
use indexmap::IndexSet;
use rt::time::Timer;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Whether a key names a credential, in any spelling: the key is split into words at separators AND camelCase humps
/// (`chatgptAccessToken`, `refresh_token`, `X-Api-Key`, `APIKey`), and the last word (or the last two) decides.
pub fn is_secret_key(key: &str) -> bool {
    let _ = key;
    todo!()
}

/// What a [`RawFrameLog`] is made with.
#[derive(Clone, Default)]
pub struct RawLogOptions {
    /// Absolute path of the thread's `raw.ndjson`.
    pub file_path: String,
    /// Home dirs collapsed to `~` in the textual redaction pass.
    pub home_dirs: Vec<String>,
    /// The host clock used by rotation and the age sweep. Default: `rt::time::now_ms`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
}

/// One thread's raw log. The store owns exactly one per thread and closes it when the thread is deleted or the host drains.
pub struct RawFrameLog {
    options: RawLogOptions,
    /// The whole pending payload: the lines, each with its newline.
    pending: RefCell<String>,
    pending_records: Cell<usize>,
    timer: RefCell<Option<Timer>>,
    disabled: Cell<bool>,
    closed: Cell<bool>,
}

impl RawFrameLog {
    pub fn new(options: RawLogOptions) -> Rc<Self> {
        Rc::new(RawFrameLog {
            options,
            pending: RefCell::default(),
            pending_records: Cell::new(0),
            timer: RefCell::default(),
            disabled: Cell::new(false),
            closed: Cell::new(false),
        })
    }

    /// Append one frame. Never fails, never blocks.
    pub fn write(self: &Rc<Self>, frame: &Value) {
        let _ = (frame, &self.options, &self.pending, &self.pending_records, &self.timer, &self.disabled, &self.closed);
        todo!()
    }

    /// Write everything buffered. Synchronous by design: it runs off a timer.
    pub fn flush(&self) {
        todo!()
    }

    /// Flush, then ignore every later frame.
    pub fn close(&self) {
        todo!()
    }
}

/// Input of [`prune_raw_log_directory`].
#[derive(Clone, Copy, Default)]
pub struct PruneRawLogInput<'a> {
    /// `<rootDir>/threads`: the parent of every per-thread directory.
    pub threads_root: &'a str,
    /// Threads with an open writer: their LIVE file is never unlinked.
    pub live_thread_ids: Option<&'a IndexSet<String>>,
    /// Host updates (spec 2026-11-01 P2.3 R16): threads another host serves: not counted, never pruned (that host may be
    /// appending to them).
    pub skip: Option<&'a dyn Fn(&str) -> bool>,
    /// Default: `rt::time::now_ms`.
    pub now: Option<&'a dyn Fn() -> i64>,
}

/// What [`prune_raw_log_directory`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneRawLogResult {
    /// Files deleted.
    pub deleted: i64,
    /// Bytes the logs still take.
    pub total_bytes: i64,
}

/// §3.1's **total-bytes ceiling across the directory**, on top of the per-file rotation, and the age bound of every rotated
/// file. Deletes oldest-mtime first: every rotated file across every thread, and only then a live `raw.ndjson` whose thread
/// has no open writer in this process. Best-effort: any error stops the sweep rather than failing.
pub fn prune_raw_log_directory(input: PruneRawLogInput<'_>) -> PruneRawLogResult {
    let _ = input;
    todo!()
}
