//! Port of apps/daemon/src/agent-host/checkpoints/numstat.ts
//!
//! `git diff --numstat -z` → the turn's changed-file list (spec §5.4).
//!
//! Ported from T3 Code (MIT): apps/server/src/checkpointing/Diffs.ts
use orq_api_agent_chat_13::api_pkg::agent_chat::CheckpointFile;

/// Reads git's NUL-delimited numstat output without decoding display paths; sorted by path.
///
/// `-z` makes every record `<adds>\t<dels>\t<path>\0`, except a rename or copy, which writes an empty path and then two more records: the
/// source and the destination. A binary file reports `-` for both counts, which is recorded as zero rather than dropped: the file still
/// changed.
pub fn parse_turn_diff_files_from_numstat(numstat: &str) -> Vec<CheckpointFile> {
    todo!()
}
