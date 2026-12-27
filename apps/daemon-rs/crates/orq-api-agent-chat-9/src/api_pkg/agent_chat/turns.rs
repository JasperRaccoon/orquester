//! Port of packages/api/src/agent-chat/turns.ts
//!
//! Turn order (spec §5.5).
//!
//! A thread's turns are numbered by their POSITION among the turns that actually started: the fold's `turns` in order,
//! skipping the rows that never got a provider turn id. That ordinal, not the checkpoint list, is the `turn_count` every
//! rewind speaks in: `target_turn_count` is the number of turns kept, and a turn's own checkpoint is keyed by its ordinal
//! (§5.4).
//!
//! Both the host (the `/revert` command, the checkpoint numbering) and the client (the "rewind to here" affordance) derive it
//! from here, so the two can never disagree on which turn a number names. The checkpoint list is sparse exactly where a rewind
//! matters most: a non-git project captures nothing, a failed capture skips a turn, and a thread resumed from the provider's
//! own transcript has no checkpoint for any of its history.

use orq_api_agent_chat_4::api_pkg::agent_chat::thread::Turn;
use std::collections::HashSet;
use std::ops::Deref;

/// A turn the provider minted an id for: a borrowed view of the row, whose other fields are reached by deref
/// (`started.state`). `turn` is the row itself, for its identity (`std::ptr::eq`) or an owned copy (`started.turn.clone()`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StartedTurn<'a> {
    /// The row's `turn_id`, which a started turn always has. Shadows [`Turn::turn_id`].
    pub turn_id: &'a str,
    pub turn: &'a Turn,
}

impl Deref for StartedTurn<'_> {
    type Target = Turn;
    fn deref(&self) -> &Turn {
        self.turn
    }
}

/// The turns that got a provider turn id, in start order, one row per id: the first.
///
/// A duplicate id (a replayed `turn-start-requested` for a turn the fold already holds) counts once, or the ordinal of every
/// later turn would be off by one on both sides.
pub fn started_turns(turns: &[Turn]) -> Vec<StartedTurn<'_>> {
    let mut seen = HashSet::new();
    turns
        .iter()
        .filter_map(|turn| {
            let turn_id = turn.turn_id.as_deref()?;
            seen.insert(turn_id).then_some(StartedTurn { turn_id, turn })
        })
        .collect()
}

/// 1-based position of `turn_id` among the started turns, or `None` when it is not one.
pub fn turn_ordinal(turns: &[Turn], turn_id: &str) -> Option<i64> {
    started_turns(turns).iter().position(|turn| turn.turn_id == turn_id).map(|index| index as i64 + 1)
}

#[cfg(test)]
#[path = "turns_test.rs"]
mod turns_test;
