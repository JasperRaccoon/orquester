//! Port of apps/daemon/src/agent-host/ingestion/buffer.ts
//!
//! The write-side delta buffer.
//!
//! Assistant, reasoning and plan deltas buffer per message and flush every **250 ms or 8 KB, whichever first**, preferring a paragraph or
//! closed-fence boundary so a flush never splits a code block. Command and file-change output deltas use the same buffer keyed by item id.
//!
//! It is a write reducer, not just a wire one: it sits upstream of `events.ndjson`, so a token-by-token provider becomes a few appended
//! events per second per message. The timer is a real one rather than flush-on-next-delta, so a model that stops mid-paragraph still
//! delivers within one window.
use indexmap::IndexMap;
use orq_agent_host_ingestion_1::agent_host::ingestion::text_boundary::split_buffered_text;
use rt::str16;
use rt::time::{Timer, set_timeout};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// Flush every 250 ms …
const BATCH_INTERVAL_MS: i64 = 250;
/// … or 8 KB, whichever first. Measured in UTF-16 code units, the cheap bound.
const BATCH_MAX_CHARS: usize = 8 * 1024;

/// What a buffer delivers.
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

/// One buffered stream.
struct BufferEntry {
    text: String,
    opened_at: String,
    timer: Option<Timer>,
}
impl BufferEntry {
    fn into_flush(self, key: &str) -> BufferFlush {
        BufferFlush { key: key.to_owned(), text: self.text, opened_at: self.opened_at }
    }
}

#[derive(Default)]
struct Buffers {
    entries: IndexMap<String, BufferEntry>,
    /// Epoch millis of the last delivery per key. Deliberately NOT on the entry: a delivery that empties the buffer disposes the entry, and
    /// losing the stamp with it would make the very next delta unpaced, turning a paragraph-per-token model back into one event per token.
    last_delivered_at_ms: HashMap<String, i64>,
}
impl Buffers {
    fn dispose(&mut self, key: &str) -> Option<BufferEntry> {
        let entry = self.entries.shift_remove(key)?;
        if let Some(timer) = &entry.timer {
            timer.clear();
        }
        Some(entry)
    }
}

struct Shared {
    options: DeltaBufferSetOptions,
    buffers: RefCell<Buffers>,
}

/// A set of independently paced buffers, keyed by message id (or item id for tool output). The state is one shared cell, which a pending
/// timer reaches.
pub struct DeltaBufferSet {
    shared: Rc<Shared>,
}

impl DeltaBufferSet {
    /// An empty set.
    pub fn new(options: DeltaBufferSetOptions) -> Self {
        Self { shared: Rc::new(Shared { options, buffers: RefCell::default() }) }
    }
    /// Whether anything is buffered under `key`.
    pub fn has(&self, key: &str) -> bool {
        self.shared.buffers.borrow().entries.contains_key(key)
    }
    /// Every buffered key, oldest first.
    pub fn keys(&self) -> Vec<String> {
        self.shared.buffers.borrow().entries.keys().cloned().collect()
    }
    /// Append a delta. Returns what to deliver now, or `None` when it stays buffered. Delivers early on a paragraph/fence boundary once the
    /// 250 ms pacing window has passed, and unconditionally once the buffer passes 8 KB.
    pub fn append(&self, key: &str, delta: &str, created_at: &str) -> Option<BufferFlush> {
        let now_ms = (self.shared.options.now)();
        {
            let mut buffers = self.shared.buffers.borrow_mut();
            let Buffers { entries, last_delivered_at_ms } = &mut *buffers;
            let entry = entries.entry(key.to_owned()).or_insert_with(|| BufferEntry {
                text: String::new(),
                opened_at: created_at.to_owned(),
                timer: None,
            });
            entry.text.push_str(delta);

            let split = split_buffered_text(&entry.text);
            let paced = last_delivered_at_ms.get(key).is_none_or(|last| now_ms - last >= BATCH_INTERVAL_MS);
            if paced && !str16::trim(split.ready).is_empty() && str16::len(split.rest) <= BATCH_MAX_CHARS {
                let (ready, rest) = (split.ready.to_owned(), split.rest.to_owned());
                let flush = BufferFlush { key: key.to_owned(), text: ready, opened_at: entry.opened_at.clone() };
                last_delivered_at_ms.insert(key.to_owned(), now_ms);
                if rest.is_empty() {
                    buffers.dispose(key);
                    return Some(flush);
                }
                entry.text = rest;
                drop(buffers);
                Shared::arm(&self.shared, key);
                return Some(flush);
            }

            if str16::len(&entry.text) > BATCH_MAX_CHARS {
                // Safety valve: the 8 KB bound is memory, so it wins over the fence rule.
                last_delivered_at_ms.insert(key.to_owned(), now_ms);
                return buffers.dispose(key).map(|entry| entry.into_flush(key));
            }
        }
        Shared::arm(&self.shared, key);
        None
    }
    /// Take everything buffered for a key and forget it, its pacing stamp included: the next stream under this key is a new block.
    /// `None` when nothing is buffered.
    pub fn take(&self, key: &str) -> Option<BufferFlush> {
        let mut buffers = self.shared.buffers.borrow_mut();
        let entry = buffers.dispose(key)?;
        buffers.last_delivered_at_ms.remove(key);
        Some(entry.into_flush(key))
    }
    /// [`Self::take`], but blank text stays buffered and answers `None`.
    pub fn take_text(&self, key: &str) -> Option<BufferFlush> {
        let blank = self.shared.buffers.borrow().entries.get(key).is_none_or(|entry| str16::trim(&entry.text).is_empty());
        if blank { None } else { self.take(key) }
    }
    /// Drop a key's buffer without delivering it.
    pub fn discard(&self, key: &str) {
        let mut buffers = self.shared.buffers.borrow_mut();
        buffers.dispose(key);
        buffers.last_delivered_at_ms.remove(key);
    }
    /// Every pending timer, cancelled, and every key forgotten, the pacing stamps included, which are otherwise kept for a key that never
    /// gets a `take`/`discard`.
    pub fn clear(&self) {
        let mut buffers = self.shared.buffers.borrow_mut();
        for (_, entry) in buffers.entries.drain(..) {
            if let Some(timer) = entry.timer {
                timer.clear();
            }
        }
        buffers.last_delivered_at_ms.clear();
    }
}

impl Shared {
    /// Starts the key's window, unless one is running.
    fn arm(self: &Rc<Self>, key: &str) {
        let mut buffers = self.buffers.borrow_mut();
        let Some(entry) = buffers.entries.get_mut(key).filter(|entry| entry.timer.is_none()) else {
            return;
        };
        let (me, key) = (self.clone(), key.to_owned());
        entry.timer = Some(set_timeout(BATCH_INTERVAL_MS, move || me.on_timer(key)));
    }

    fn on_timer(self: &Rc<Self>, key: String) {
        let now_ms = (self.options.now)();
        let mut buffers = self.buffers.borrow_mut();
        let Some(current) = buffers.entries.get_mut(&key) else {
            return;
        };
        current.timer = None;
        let split = split_buffered_text(&current.text);
        let flush = if !str16::trim(split.ready).is_empty() {
            let (ready, rest) = (split.ready.to_owned(), split.rest.to_owned());
            let opened_at = current.opened_at.clone();
            if rest.is_empty() {
                buffers.dispose(&key);
            } else {
                current.text = rest;
            }
            BufferFlush { key, text: ready, opened_at }
        } else if split.open_fence || str16::trim(&current.text).is_empty() {
            // "a flush never splits a code block": hold the block one more window. The 8 KB valve in `append` still bounds the buffer, and
            // the timer is NOT re-armed: a provider that stops mid-fence would otherwise keep a 250 ms timer alive for the life of the host.
            // The next `append` re-arms it, which is the only thing that can change the buffer anyway.
            return;
        } else {
            let Some(entry) = buffers.dispose(&key) else {
                return;
            };
            entry.into_flush(&key)
        };
        buffers.last_delivered_at_ms.insert(flush.key.clone(), now_ms);
        drop(buffers);
        // What was not delivered, if anything, gets its own window.
        self.arm(&flush.key);
        (self.options.on_timer_flush)(flush);
    }
}
