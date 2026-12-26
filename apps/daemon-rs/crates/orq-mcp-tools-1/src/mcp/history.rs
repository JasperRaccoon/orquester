//! Port of apps/daemon/src/mcp/history.ts
use orq_api_agent_chat_13::api_pkg::agent_chat::ThreadSnapshotPayload;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use orq_mcp_3::mcp::transcript::TranscriptRange;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// The most pages of older history one read_transcript call reads. A page is a block of the log of at most 400 activities (the
/// host's HISTORY_PAGE_ACTIVITIES), so one call reaches some 2 000 activities below the retained window before it says what it
/// could not read.
const HISTORY_PAGES_PER_READ: usize = 5;

rt::string_enum! {
    /// [`HistoryUnavailable::reason`].
    pub enum HistoryUnavailableReason {
        /// The host has no usable thread index, its index has not caught up with this thread yet, or a page read failed.
        Unavailable = "unavailable",
        /// [`HISTORY_PAGES_PER_READ`] ran out.
        Limit = "limit",
    }
}

/// The turns of a read's range that could not be read whole, first and last, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryUnavailable {
    pub turns: (i64, i64),
    pub reason: HistoryUnavailableReason,
}

/// [`read_older_history`]'s answer.
#[derive(Clone, Debug, PartialEq)]
pub struct OlderHistory<'a> {
    /// The snapshot with the pages read merged under its window; the snapshot itself (borrowed) when none was.
    pub snapshot: Cow<'a, ThreadSnapshotPayload>,
    pub unavailable: Option<HistoryUnavailable>,
}

/// [`read_older_history`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadOlderHistoryOptions<'a> {
    /// The subagent a drill-in reads.
    pub agent_id: Option<&'a str>,
}

/// The snapshot read_transcript builds the turns of `range` from: the retained window, plus the pages of older history the range
/// needs, read from the host's thread index through the daemon's own history route. It pages only when the range reaches the
/// window's oldest turn (which may be partial) and the index holds older rows. The first page ends where turn `end + 1` begins when
/// the range ends before the window's oldest turn (turn records are never evicted, so the snapshot names it), else at the window's
/// boundary; each next page ends where the one before began (its `before_cursor`), until turn `start` is whole, the thread's start
/// is reached, or [`HISTORY_PAGES_PER_READ`] pages were read.
///
/// Never fails: a page read that fails for any reason ends the walk, and the turns left unread are reported beside the rows that
/// were read. An EMPTY page with a null cursor is such a failed read (what a host answers where it could not plan a block or read
/// one back whole), except as the first page below turn `end + 1`. The host plans a block from the activities below its end, and its
/// own cursors and the window's boundary each have one below them; turn `end + 1`'s start, the one cursor minted here, may have none
/// (the replayed first turns of a resumed conversation can be pure chat), so there an empty page is the thread's start reached.
///
/// Reported the same way: the turns no index can read (a host without a usable one, or one whose index has not caught up with this
/// thread) and, in the parent view, any turn of the range still without a row once the walk is done, unless it stopped at the page
/// limit. A host that predates `history` is read as it always was: the window alone. A drill-in's (`agent_id`) rows keep windows of
/// their own, so where no index can read them it names its own span, whatever the parent's rows say; the turns a walk left unread
/// start, as that span does, at the turn it was launched in; and it has no net, because a subagent has no row in the turns it did not
/// run in, so "no row" says nothing there.
pub async fn read_older_history<'a>(
    api: &dyn DaemonApi,
    session_id: &str,
    snap: &'a ThreadSnapshotPayload,
    range: TranscriptRange,
    opts: ReadOlderHistoryOptions<'_>,
) -> OlderHistory<'a> {
    todo!()
}

/// The sentence read_transcript's hint opens with when turns of its range could not be read whole (`tools/messages.rs`); `end` is the
/// range's last turn. Past the page limit, the call that reads the turns left always ends before this one's end, so following the
/// hints never asks for the same range twice. When the walk never got out of turn `end`, that turn alone is more than one call reads
/// (asking for it again would read the same pages), so the hint says its latest rows are what there is, and names the call for the
/// turns before it.
pub fn unavailable_hint(unavailable: &HistoryUnavailable, end: i64) -> String {
    let HistoryUnavailable { turns: (from, to), reason } = *unavailable;
    let which = if from == to { format!("Turn {from}") } else { format!("Turns {from}–{to}") };
    if reason == HistoryUnavailableReason::Unavailable {
        return format!("{which} could not be read whole: older turns are unavailable on this host right now. Try again later.");
    }
    if to < end {
        let them = if from == to { "it" } else { "them" };
        return format!(
            "{which} could not be read whole: one call reads at most {HISTORY_PAGES_PER_READ} pages of older history. Read {them} with beforeTurn: {}, turns: {}.",
            to + 1,
            to - from + 1
        );
    }
    let large = format!("Turn {to} is larger than one call reads ({HISTORY_PAGES_PER_READ} pages of older history): its latest rows are returned.");
    if from == to {
        return large;
    }
    let before = if to - from == 1 { format!("turn {from}") } else { format!("turns {from}–{}", to - 1) };
    format!("{large} Read {before} with beforeTurn: {to}, turns: {}.", to - from)
}
