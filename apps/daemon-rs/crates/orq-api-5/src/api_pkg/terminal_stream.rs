//! Port of packages/api/src/terminal-stream.ts
//!
//! The multiplexed terminal stream (`/ws`): one WebSocket carries every terminal's output, input and resizes as JSON text frames,
//! keyed by session id.
//!
//! A server frame of a type the client does not know is ignored, and so is an unknown field, so new frames and fields stay compatible
//! with older clients.

use serde::{Deserialize, Serialize};

/// Lines of history a terminal keeps: the client's xterm scrollback and the tmux `history-limit` the daemon sets for its
/// panes. One number, so a replay fills exactly what the client can hold. Each line costs every (re)connect a `capture-pane`
/// and its bytes on the wire (about 100 bytes a coloured line).
pub const TERMINAL_SCROLLBACK_LINES: i64 = 5000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TerminalStreamClientFrame {
    Sub {
        id: String,
    },
    Unsub {
        id: String,
    },
    Input {
        id: String,
        data: String,
    },
    Resize {
        id: String,
        #[serde(with = "rt::serde_ext::int")]
        cols: i64,
        #[serde(with = "rt::serde_ext::int")]
        rows: i64,
    },
    Ping,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum TerminalStreamServerFrame {
    /// Output. `replay` marks a snapshot of the session (its scrollback), sent after `sub` and after `reset`; anything else is live
    /// output. A client should not let its terminal answer queries found in a replay. On the wire `true` or absent.
    Out {
        id: String,
        data: String,
        #[serde(default, skip_serializing_if = "rt::serde_ext::is_false")]
        replay: bool,
    },
    /// Clear the terminal: the next `out` for this id is a fresh snapshot. Sent when the daemon resyncs a client, after output it
    /// could not deliver (backpressure) or after the client's first resize.
    Reset {
        id: String,
    },
    End {
        id: String,
    },
    Pong,
}
