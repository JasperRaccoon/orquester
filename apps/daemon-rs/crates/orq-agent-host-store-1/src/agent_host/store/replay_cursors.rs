//! Port of apps/daemon/src/agent-host/store/replay-cursors.ts
//!
//! Agent host: where each of a thread's newest lines starts in `events.ndjson`, so a reconnect's `GET …/events?after=N` reads the log from
//! line `N + 1` instead of decoding all of it (`ThreadStore::read_tail`).
//!
//! A cache in memory only, filled from `append`'s own positions. Never trusted on its own: the store reads through `read_events_from`, which
//! checks that the line at the offset carries the expected sequence, and falls back to a bounded scan or a snapshot on any doubt.
//!
//! Memory policy (the store never unloads a thread, so the cache must not live as long as it): it keeps the newest replay-cap sequences only,
//! and the store drops a thread's cursors once it has seen no append for [`REPLAY_CURSOR_IDLE_MS`], and on `close`. A fresh host (a restart,
//! a handover) starts with none.
use orq_agent_host_1::agent_host::services::EventPosition;
use orq_api_agent_chat_13::api_pkg::agent_chat::AGENT_CHAT_REPLAY_MAX_EVENTS;

/// How many of a thread's newest sequences the cursors remember: the replay's own row cap (a reconnect further back answers a snapshot).
const REPLAY_CURSOR_CAPACITY: usize = AGENT_CHAT_REPLAY_MAX_EVENTS as usize;

/// Front trims happen in batches of this many, so a full ring does not shift on every append.
const TRIM_SLACK: usize = 256;

/// A thread with no append for this long loses its cursors.
pub const REPLAY_CURSOR_IDLE_MS: i64 = 10 * 60_000;

/// One thread's newest line offsets.
#[derive(Clone, Debug)]
pub struct ReplayCursorRing {
    /// Byte offsets of consecutive sequences, starting at `first_seq`.
    offsets: Vec<i64>,
    first_seq: i64,
    /// When the last position was noted (epoch ms): what the idle drop reads.
    pub last_noted_at_ms: i64,
}

impl ReplayCursorRing {
    /// An empty ring, noted at `now_ms`.
    pub fn new(now_ms: i64) -> Self {
        Self { offsets: Vec::new(), first_seq: 0, last_noted_at_ms: now_ms }
    }
    /// Remember where each appended line starts. A gap in the sequences starts over from it.
    pub fn note(&mut self, positions: &[EventPosition], now_ms: i64) {
        for position in positions {
            if self.offsets.is_empty() || position.seq != self.first_seq + self.offsets.len() as i64 {
                self.offsets.clear();
                self.first_seq = position.seq;
            }
            self.offsets.push(position.byte_offset);
        }
        let excess = self.offsets.len().saturating_sub(REPLAY_CURSOR_CAPACITY);
        if excess >= TRIM_SLACK {
            self.offsets.drain(..excess);
            self.first_seq += excess as i64;
        }
        self.last_noted_at_ms = now_ms;
    }
    /// The byte offset of `seq`'s line, or `None` when it does not (or no longer) hold it.
    pub fn offset_of(&self, seq: i64) -> Option<i64> {
        let index = usize::try_from(seq.checked_sub(self.first_seq)?).ok()?;
        let offset = *self.offsets.get(index)?;
        // Beyond the newest `capacity` (a trim not due yet) it is not offered either.
        (self.offsets.len() - index <= REPLAY_CURSOR_CAPACITY).then_some(offset)
    }
    /// Forget every position: the log was rewritten under them.
    pub fn clear(&mut self) {
        self.offsets.clear();
        self.first_seq = 0;
    }
}
