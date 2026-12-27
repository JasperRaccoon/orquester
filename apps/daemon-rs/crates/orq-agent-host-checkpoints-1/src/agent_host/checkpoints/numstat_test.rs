//! Port of apps/daemon/src/agent-host/checkpoints/numstat.test.ts
use super::*;

fn file(path: &str, additions: i64, deletions: i64) -> CheckpointFile {
    CheckpointFile { path: path.to_owned(), additions, deletions, origin: rt::Origin::new() }
}

/// a rename spends two extra records on the source and the destination
#[test]
fn a_rename_spends_two_extra_records() {
    let numstat = "1\t1\t\0old/name.ts\0new/name.ts\x005\t0\tother.ts\0";
    assert_eq!(parse_turn_diff_files_from_numstat(numstat), [file("new/name.ts", 1, 1), file("other.ts", 5, 0)]);
}

/// a binary file reports zero counts rather than being dropped
#[test]
fn a_binary_file_reports_zero_counts() {
    assert_eq!(parse_turn_diff_files_from_numstat("-\t-\tassets/logo.png\0"), [file("assets/logo.png", 0, 0)]);
}

/// empty and malformed output yields no files
#[test]
fn empty_and_malformed_output_yields_no_files() {
    assert_eq!(parse_turn_diff_files_from_numstat(""), []);
    assert_eq!(parse_turn_diff_files_from_numstat("not a record\0"), []);
}

/// a path containing a newline survives, because records are NUL-delimited
#[test]
fn a_path_with_a_newline_survives() {
    assert_eq!(parse_turn_diff_files_from_numstat("1\t0\tweird\nname.txt\0"), [file("weird\nname.txt", 1, 0)]);
}
