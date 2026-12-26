//! Port of apps/daemon/src/agent-host/checkpoints/numstat.ts
//!
//! `git diff --numstat -z` → the turn's changed-file list (spec §5.4).
//!
//! Ported from T3 Code (MIT): apps/server/src/checkpointing/Diffs.ts
use orq_api_agent_chat_13::api_pkg::agent_chat::CheckpointFile;
use rt::{num, sort, str16};

/// Reads git's NUL-delimited numstat output without decoding display paths; sorted by path.
///
/// `-z` makes every record `<adds>\t<dels>\t<path>\0`, except a rename or copy, which writes an empty path and then two more records: the
/// source and the destination. A binary file reports `-` for both counts, which is recorded as zero rather than dropped: the file still
/// changed.
pub fn parse_turn_diff_files_from_numstat(numstat: &str) -> Vec<CheckpointFile> {
    let records: Vec<&str> = numstat.split('\0').collect();
    let mut files = vec![];
    let mut index = 0;
    while let Some(record) = records.get(index) {
        index += 1;
        let Some(counts) = rt::re!(r"^(\d+|-)\t(\d+|-)\t").exec(record) else { continue };
        let mut path = counts.after();
        if path.is_empty() {
            // Renames and copies use two more records: the source and the destination. The destination is what the turn produced.
            path = records.get(index + 1).copied().unwrap_or_default();
            index += 2;
        }
        if path.is_empty() {
            continue;
        }
        let count = |group: usize| if counts.str(group) == "-" { 0 } else { num::number(counts.str(group)) as i64 };
        files.push(CheckpointFile { path: path.to_owned(), additions: count(1), deletions: count(2), origin: rt::Origin::new() });
    }
    sort::sort_by(&mut files, |left, right| str16::compare(&left.path, &right.path));
    files
}

#[cfg(test)]
#[path = "numstat_test.rs"]
mod numstat_test;
