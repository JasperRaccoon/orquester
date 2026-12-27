//! Port of packages/config/src/usage-history.test.ts
use super::*;
use rt::json::{self, Value};
use serde_json::json;

/// A row: its first columns, the sums, then the last ones.
fn row(first: Value, last: Value) -> Value {
    let mut row = first.as_array().unwrap().clone();
    row.extend(json!([1, 2, 3, 1, 5, 1, 2, 0.5, 1]).as_array().unwrap().iter().cloned());
    row.extend(last.as_array().unwrap().iter().cloned());
    row.into()
}
#[track_caller]
fn ledger(read: UsageHistoryFileRead) -> (UsageHistoryFile, bool) {
    match read {
        UsageHistoryFileRead::Ok { file, pruned } => (file, pruned),
        UsageHistoryFileRead::Err { version } => panic!("not a ledger ({version:?})"),
    }
}

/// a ledger row a newer writer added is kept as read, its table entries at the same indexes, and rewritten unchanged
#[test]
fn a_newer_writers_row_is_kept_as_read_and_rewritten_unchanged() {
    let newer_row = row(json!(["transcripts", "claude", "claude-opus-5", "turbo", 100, 1]), json!([[1]]));
    let raw = json!({
        "version": 2,
        "recordedSince": "2026-10-01T00:00:00.000Z",
        "future": { "keep": true },
        "sessions": ["s-current", "s-newer"],
        "cwds": ["/work/a", "/work/newer"],
        "buckets": [
            row(json!(["orquester-chats", "grok", "grok-build", "standard", 101, 0]), json!([[0], "future-column"])),
            newer_row,
            row(json!(["transcripts", "codex", "gpt-5.5", "fast", 102, null]), json!([[]])),
            "not a row",
            ["transcripts", "codex", "truncated"]
        ]
    });
    let (mut file, _) = ledger(parse_usage_history_file(&raw, None));
    let seen: Vec<_> =
        file.rows.iter().map(|r| (r.agent.as_str(), r.hour, r.cwd.as_str(), r.sessions.clone(), r.sums.reported_cost_usd, r.tail.clone())).collect();
    assert_eq!(
        seen,
        [
            ("grok", 101, "/work/a", vec!["s-current".to_string()], 0.5, Some(vec![json!("future-column")])),
            ("codex", 102, "", vec![], 0.5, None),
        ]
    );
    assert_eq!(file.unread_rows, [newer_row.clone()]);

    // The current rows change (one goes, one gains a session); the newer row's indexes still resolve.
    file.rows.truncate(1);
    file.rows[0].sessions = vec!["s-current".into(), "s-new".into()];
    let saved = Value::Object(serialize_usage_history_file(&file));
    assert_eq!(saved["future"], json!({ "keep": true }));
    assert!(json::deep_equal(saved["buckets"].as_array().unwrap().last().unwrap(), &newer_row));
    assert_eq!(saved["sessions"][1], "s-newer");
    assert_eq!(saved["cwds"][1], "/work/newer");
    let (reread, _) = ledger(parse_usage_history_file(&saved, None));
    let sessions: Vec<_> = reread.rows.iter().map(|r| r.sessions.clone()).collect();
    assert_eq!(sessions, [["s-current", "s-new"]]);
}

/// rows past retention are left out; a document of another version or none is not read as a ledger
#[test]
fn rows_past_retention_are_left_out() {
    let raw = json!({
        "version": 2,
        "sessions": [],
        "cwds": [],
        "buckets": [row(json!(["transcripts", "claude", "m", "standard", 5, null]), json!([[]])), ["transcripts", "claude", "m", "turbo", 5]]
    });
    let (file, pruned) = ledger(parse_usage_history_file(&raw, Some(6)));
    assert!(file.rows.is_empty() && file.unread_rows.is_empty() && pruned);
    assert_eq!(parse_usage_history_file(&json!({ "version": 3, "buckets": [] }), None), UsageHistoryFileRead::Err { version: Some(3.0) });
    assert_eq!(parse_usage_history_file(&json!([1]), None), UsageHistoryFileRead::Err { version: None });
}
