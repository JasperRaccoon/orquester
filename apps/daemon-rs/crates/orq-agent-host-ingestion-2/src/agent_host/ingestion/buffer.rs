//! Port of apps/daemon/src/agent-host/ingestion/buffer.ts
//!
//! The write-side delta buffer (spec §5.6).
//!
//! Assistant, reasoning and plan deltas buffer per message and flush every **250 ms or 8 KB, whichever first**, preferring a paragraph or
//! closed-fence boundary so a flush never splits a code block. Command and file-change output deltas use the same buffer keyed by item id.
//!
//! It is a write reducer, not just a wire one: it sits upstream of `events.ndjson`, so a token-by-token provider becomes a few appended
//! events per second per message. The timer is a real one rather than flush-on-next-delta, so a model that stops mid-paragraph still
//! delivers within one window.
use std::rc::Rc;

/// §5.6: flush every 250 ms …
const BATCH_INTERVAL_MS: i64 = 250;
/// … or 8 KB, whichever first. Measured in UTF-16 code units, the cheap bound.
const BATCH_MAX_CHARS: usize = 8 * 1024;

/// What a buffer's timer delivers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BufferFlush {
    pub key: String,
    pub text: String,
    /// The stamp of the first delta of the block, so "Thought for …" measures the model.
    pub opened_at: String,
}

/// [`DeltaBufferSet::new`]'s options.
#[derive(Clone)]
pub struct DeltaBufferSetOptions {
    /// Epoch millis; the pacing clock, which is not the timers'.
    pub now: Rc<dyn Fn() -> i64>,
    /// Called when the 250 ms window expires, with no borrow of the set held: it may call back into it. `append` returns its flush instead.
    /// Hold the set's owner as a `Weak`.
    pub on_timer_flush: Rc<dyn Fn(BufferFlush)>,
}

/// A set of independently paced buffers, keyed by message id (or item id for tool output). The state is one shared cell, which a pending
/// timer reaches.
pub struct DeltaBufferSet {
    options: DeltaBufferSetOptions,
}

impl DeltaBufferSet {
    /// An empty set.
    pub fn new(options: DeltaBufferSetOptions) -> Self {
        Self { options }
    }
    /// Whether anything is buffered under `key`.
    pub fn has(&self, key: &str) -> bool {
        let _ = key;
        todo!()
    }
    /// Every buffered key, oldest first.
    pub fn keys(&self) -> Vec<String> {
        todo!()
    }
    /// The stamp the buffer's first delta carried, or `fallback`.
    pub fn opened_at(&self, key: &str, fallback: &str) -> String {
        let _ = (key, fallback);
        todo!()
    }
    /// Append a delta. Returns the text to deliver now, or `""` when it stays buffered. Delivers early on a paragraph/fence boundary once the
    /// 250 ms pacing window has passed, and unconditionally once the buffer passes 8 KB.
    pub fn append(&self, key: &str, delta: &str, created_at: &str) -> String {
        let _ = (key, delta, created_at);
        todo!()
    }
    /// Take everything buffered for a key and forget it, its pacing stamp included: the next stream under this key is a new block.
    pub fn take(&self, key: &str) -> String {
        let _ = key;
        todo!()
    }
    /// Drop a key's buffer without delivering it.
    pub fn discard(&self, key: &str) {
        let _ = key;
        todo!()
    }
    /// Every pending timer, cancelled, and every key forgotten, the pacing stamps included, which are otherwise kept for a key that never
    /// gets a `take`/`discard` (Q1 #51).
    pub fn clear(&self) {
        todo!()
    }
}
