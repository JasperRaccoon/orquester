//! Port of apps/daemon/src/agent-host/adapters/claude/goal-transcript.test.ts
//!
//! Reading `goal_status` rows out of the CLI's own transcript (goals §6.1.4-5): where the file is, incremental offsets that never re-read a
//! row, the set point, the restore scan, and every way a read can come up empty without failing the session.
//!
//! Real files in a temp dir; the rows are shaped like the live ones (a `goal_status` attachment between ordinary conversation rows).
use super::{ClaudeGoalTranscript, ClaudeGoalTranscriptLast, ClaudeGoalTranscriptOptions};
use orq_adapter_claude_2::agent_host::adapters::claude::goal::ClaudeGoalStatusRow;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::{crypto, fs, path};
use serde_json::json;
use std::rc::Rc;

const SESSION: &str = "08f59265-4b3e-4a3f-9864-7f582e330b2e";

fn reader(config_dir: String, cwd: &str) -> Rc<ClaudeGoalTranscript> {
    Rc::new(ClaudeGoalTranscript::new(ClaudeGoalTranscriptOptions { config_dir, cwd: cwd.into() }))
}

/// Every row the transcript gained, read the way the session reads it: one committed chunk per `read_new`, again while it says there is `more`.
async fn read_all(transcript: &ClaudeGoalTranscript, session_id: &str) -> Option<Vec<ClaudeGoalStatusRow>> {
    let mut rows = Vec::new();
    for calls in 0..10_000 {
        let Some(chunk) = transcript.read_new(session_id).await.unwrap() else {
            return (calls > 0).then_some(rows);
        };
        rows.extend(chunk.rows);
        if !chunk.more {
            return Some(rows);
        }
    }
    panic!("readNew never caught up");
}

async fn mets(transcript: &ClaudeGoalTranscript, session_id: &str) -> Vec<bool> {
    read_all(transcript, session_id).await.unwrap().iter().map(|row| row.met).collect()
}
async fn conditions(transcript: &ClaudeGoalTranscript) -> Vec<String> {
    read_all(transcript, SESSION).await.unwrap().into_iter().map(|row| row.condition).collect()
}
fn reasons(rows: impl IntoIterator<Item = ClaudeGoalStatusRow>) -> Vec<String> {
    rows.into_iter().map(|row| row.reason.unwrap_or_default()).collect()
}
fn checks(count: usize) -> Vec<String> {
    (0..count).map(|index| format!("check {index}")).collect()
}

fn line(row: Value) -> String {
    json::stringify(&row) + "\n"
}

fn goal_row(attachment: Value) -> String {
    let mut goal = json::Map::from_iter([("type".to_owned(), "goal_status".into())]);
    json::spread(&mut goal, &attachment);
    line(json!({
        "type": "attachment",
        "uuid": format!("u-{}", crypto::random_uuid()),
        "parentUuid": null,
        "sessionId": SESSION,
        "attachment": goal
    }))
}

fn user_row(text: &str) -> String {
    line(json!({
        "type": "user",
        "uuid": format!("u-{}", crypto::random_uuid()),
        "sessionId": SESSION,
        "message": { "role": "user", "content": text }
    }))
}

fn status(met: bool, sentinel: bool, condition: &str) -> ClaudeGoalStatusRow {
    ClaudeGoalStatusRow { met, sentinel, condition: condition.into(), ..Default::default() }
}

// --- locating the file ---

/// finds a transcript under the exact dir, and nothing that is not there
#[rt::test]
async fn finds_a_transcript_under_the_exact_dir() {
    let root = temp_dir("orq-claude-goal-locate-");
    root.write(&format!("exact/projects/-work-project/{SESSION}.jsonl"), goal_row(json!({ "met": true, "condition": "ship it" })));
    let transcript = reader(root.join("exact"), "/work/project");
    assert_eq!(conditions(&transcript).await, ["ship it"]);
    assert_eq!(read_all(&transcript, "other").await, None);
    assert_eq!(read_all(&reader(root.join("none"), "/x"), SESSION).await, None);
}

/// finds a long project path's dir by its prefix (its hash is the CLI's own)
#[rt::test]
async fn finds_a_long_project_paths_dir_by_its_prefix() {
    let root = temp_dir("orq-claude-goal-locate-");
    let cwd = format!("/work/{}project", "deep/".repeat(60));
    let name = format!("-work-{}project", "deep-".repeat(60));
    assert!(name.len() > 200, "a name past the SDK's limit");
    let file = format!("long/projects/{}-1x2y3z/{SESSION}.jsonl", &name[..200]);
    root.write(&file, goal_row(json!({ "met": true, "condition": "long path" })));
    assert_eq!(conditions(&reader(root.join("long"), &cwd)).await, ["long path"]);
}

/// falls back to the cwd's real path when the CLI resolved a symlink
#[rt::test]
async fn falls_back_to_the_cwds_real_path() {
    let root = temp_dir("orq-claude-goal-locate-");
    let (real_project, linked_project) = (root.join("real-project"), root.join("linked-project"));
    fs::mkdir(&real_project, fs::MkdirOptions::RECURSIVE).await.unwrap();
    fs::symlink(&real_project, &linked_project).await.unwrap();
    let dir = format!("-{}", real_project[1..].replace('/', "-"));
    root.write(&format!("real/projects/{dir}/{SESSION}.jsonl"), goal_row(json!({ "met": true, "condition": "real path" })));
    assert_eq!(conditions(&reader(root.join("real"), &linked_project)).await, ["real path"]);
}

// --- reading goal_status rows ---

struct Fixture {
    root: TempDir,
    transcript: Rc<ClaudeGoalTranscript>,
    file: String,
}

fn fixture(content: impl AsRef<[u8]>) -> Fixture {
    let root = temp_dir("orq-claude-goal-read-");
    let file = root.write(&format!("projects/-work-project/{SESSION}.jsonl"), content);
    Fixture { transcript: reader(root.path().to_owned(), "/work/project"), file, root }
}

/// reads only rows it has not read before
#[rt::test]
async fn reads_only_rows_it_has_not_read_before() {
    let f = fixture(user_row("/goal ship it") + &goal_row(json!({ "met": false, "sentinel": true, "condition": "ship it" })));
    assert_eq!(read_all(&f.transcript, SESSION).await, Some(vec![status(false, true, "ship it")]));
    assert_eq!(read_all(&f.transcript, SESSION).await, Some(vec![]), "nothing new, nothing returned");

    let met = json!({ "met": true, "condition": "ship it", "reason": "done", "iterations": 2, "durationMs": 60_000, "tokens": 900 });
    fs::append_file(&f.file, user_row("more work") + &goal_row(met)).await.unwrap();
    let expected = ClaudeGoalStatusRow {
        reason: Some("done".into()),
        iterations: Some(2.0),
        duration_ms: Some(60_000.0),
        tokens: Some(900.0),
        ..status(true, false, "ship it")
    };
    assert_eq!(read_all(&f.transcript, SESSION).await, Some(vec![expected]));
}

/// leaves a line still being written for the next read
#[rt::test]
async fn leaves_a_line_still_being_written_for_the_next_read() {
    let complete = goal_row(json!({ "met": false, "sentinel": true, "condition": "a" }));
    let partial = goal_row(json!({ "met": true, "condition": "a" }));
    let f = fixture(complete + &partial[..20]);
    assert_eq!(read_all(&f.transcript, SESSION).await.unwrap().len(), 1);
    fs::append_file(&f.file, &partial[20..]).await.unwrap();
    assert_eq!(mets(&f.transcript, SESSION).await, [true], "the torn row is read once, whole, when it is finished");
}

/// walks the file in bounded reads, rows split across reads included
#[rt::test]
async fn walks_the_file_in_bounded_reads() {
    let mut content = String::new();
    for index in 0..9 {
        content += &user_row(&format!("turn {index} {}", "x".repeat(100_000 + index * 7)));
        content += &user_row(&"x".repeat(180_000));
        content += &goal_row(json!({ "met": false, "condition": "a", "reason": format!("check {index}") }));
    }
    // Real 1 MiB reads split the literal transcript across several chunks.
    let f = fixture(content);
    assert_eq!(reasons(read_all(&f.transcript, SESSION).await.unwrap()), checks(9));
}

/// skips a line longer than one whole read — a goal row never is
#[rt::test]
async fn skips_a_line_longer_than_one_whole_read() {
    let huge = user_row(&format!("\"goal_status\" {}", "y".repeat(2 * 1024 * 1024)));
    let met = goal_row(json!({ "met": true, "condition": "a" }));
    let not_met = goal_row(json!({ "met": false, "condition": "a" }));
    let f = fixture([huge.as_str(), &met, &huge, &not_met].concat());
    assert_eq!(mets(&f.transcript, SESSION).await, [true, false]);
}

/// ignores rows that only mention goal_status
#[rt::test]
async fn ignores_rows_that_only_mention_goal_status() {
    let f = fixture(
        user_row(r#"a tool result quoting {"type":"goal_status"}"#)
            + &line(json!({ "type": "assistant", "attachment": { "type": "goal_status", "met": true, "condition": "a" } }))
            + "not json at all \"goal_status\"\n",
    );
    assert_eq!(read_all(&f.transcript, SESSION).await, Some(vec![]));
}

/// starts a goal set in this session at its set point, never at an older row
#[rt::test]
async fn starts_a_goal_set_in_this_session_at_its_set_point() {
    let set = json!({ "met": false, "sentinel": true, "condition": "a" });
    let f = fixture(goal_row(set.clone()) + &goal_row(json!({ "met": true, "sentinel": true, "condition": "a" })));
    assert!(f.transcript.mark_set_point(SESSION).await.unwrap());
    fs::append_file(&f.file, goal_row(set)).await.unwrap();
    let rows: Vec<_> = read_all(&f.transcript, SESSION).await.unwrap().iter().map(|row| (row.met, row.sentinel)).collect();
    assert_eq!(rows, [(false, true)], "the clear of the goal's previous run is behind the set point");
}

/// finds the LAST goal_status row and leaves the position at the end
#[rt::test]
async fn finds_the_last_goal_status_row_and_leaves_the_position_at_the_end() {
    let f = fixture(
        goal_row(json!({ "met": false, "sentinel": true, "condition": "first" }))
            + &goal_row(json!({ "met": true, "condition": "first", "iterations": 1 }))
            + &user_row("later")
            + &goal_row(json!({ "met": false, "sentinel": true, "condition": "second" }))
            + &user_row("even later"),
    );
    let last = f.transcript.read_last(SESSION).await.unwrap();
    assert_eq!(last, Some(ClaudeGoalTranscriptLast { row: Some(status(false, true, "second")) }));
    assert_eq!(read_all(&f.transcript, SESSION).await, Some(vec![]), "the scan consumed the file");
    fs::append_file(&f.file, goal_row(json!({ "met": true, "condition": "second" }))).await.unwrap();
    assert_eq!(conditions(&f.transcript).await, ["second"]);
}

/// anchors an unplaced position at the tail, never before an older run's rows
#[rt::test]
async fn anchors_an_unplaced_position_at_the_tail() {
    let f = fixture(
        goal_row(json!({ "met": false, "sentinel": true, "condition": "a" })) + &goal_row(json!({ "met": true, "condition": "a" })),
    );
    assert!(f.transcript.anchor_at_tail(SESSION).await.unwrap());
    fs::append_file(&f.file, goal_row(json!({ "met": false, "condition": "a", "reason": "new run" }))).await.unwrap();
    let rows = reasons(read_all(&f.transcript, SESSION).await.unwrap());
    assert_eq!(rows, ["new run"], "the old run's met row stays behind the anchor");
}

/// keeps a position the resume scan placed: rows written after the scan are read
#[rt::test]
async fn keeps_a_position_the_resume_scan_placed() {
    let f = fixture(goal_row(json!({ "met": false, "sentinel": true, "condition": "a" })));
    f.transcript.read_last(SESSION).await.unwrap();
    fs::append_file(&f.file, goal_row(json!({ "met": true, "condition": "a" }))).await.unwrap();
    assert!(f.transcript.anchor_at_tail(SESSION).await.unwrap());
    assert_eq!(mets(&f.transcript, SESSION).await, [true], "the row that landed between the scan and the anchor is not skipped");
}

/// reports a transcript with no goal rows as such
#[rt::test]
async fn reports_a_transcript_with_no_goal_rows_as_such() {
    let f = fixture(user_row("hello") + &user_row("bye"));
    assert_eq!(f.transcript.read_last(SESSION).await.unwrap(), Some(ClaudeGoalTranscriptLast { row: None }));
}

/// answers undefined, never throws, for a transcript that does not exist
#[rt::test]
async fn answers_none_for_a_transcript_that_does_not_exist() {
    let root = temp_dir("orq-claude-goal-read-");
    let transcript = reader(root.join("missing"), "/work/project");
    assert_eq!(read_all(&transcript, SESSION).await, None);
    assert_eq!(transcript.read_last(SESSION).await.unwrap(), None);
    assert!(!transcript.mark_set_point(SESSION).await.unwrap());
}

/// follows a new session id to its own file, from its start
#[rt::test]
async fn follows_a_new_session_id_to_its_own_file() {
    let f = fixture(goal_row(json!({ "met": false, "sentinel": true, "condition": "a" })));
    read_all(&f.transcript, SESSION).await;
    let forked = path::join(&[&path::dirname(&f.file), "forked-session.jsonl"]);
    fs::write_file(&forked, goal_row(json!({ "met": true, "condition": "a" }))).await.unwrap();
    assert_eq!(mets(&f.transcript, "forked-session").await, [true]);
    assert!(forked.starts_with(f.root.path()));
}

/// starts over when the file shrank under it
#[rt::test]
async fn starts_over_when_the_file_shrank_under_it() {
    let f = fixture(user_row(&"x".repeat(400)) + &goal_row(json!({ "met": false, "sentinel": true, "condition": "a" })));
    read_all(&f.transcript, SESSION).await;
    fs::write_file(&f.file, goal_row(json!({ "met": true, "condition": "a" }))).await.unwrap();
    assert_eq!(mets(&f.transcript, SESSION).await, [true]);
}

/// a chunk that is abandoned loses nothing an earlier chunk committed
#[rt::test]
async fn an_abandoned_chunk_loses_nothing_an_earlier_chunk_committed() {
    let mut content = String::new();
    for index in 0..14 {
        content += &user_row(&"x".repeat(180_000));
        content += &goal_row(json!({ "met": false, "condition": "a", "reason": format!("check {index}") }));
    }
    let f = fixture(content);
    let first = f.transcript.read_new(SESSION).await.unwrap().unwrap();
    assert!(first.more, "a first chunk, committed");
    let transcript = f.transcript.clone();
    let stuck = rt::spawn(async move { transcript.read_new(SESSION).await });
    f.transcript.abandon_pending();
    stuck.await.unwrap();
    let again = read_all(&f.transcript, SESSION).await.unwrap_or_default();
    let all = reasons(first.rows.into_iter().chain(again));
    assert_eq!(all, checks(14), "the abandoned chunk is read again without losing or duplicating rows");
}
