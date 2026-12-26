//! Port of apps/daemon/src/agent-host/store/raw-log.test.ts
//!
//! `raw.ndjson`: the transient-frame drop list, redaction, the record caps, rotation and degrade-to-no-op.
use super::*;
use rt::fs::FileTime;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

const MIB: i64 = 1024 * 1024;

struct Fixture {
    dir: TempDir,
    file: String,
    log: Rc<RawFrameLog>,
}

/// A log on `raw.ndjson` in a temp dir of its own.
fn fixture() -> Fixture {
    fixture_with(&[])
}
fn fixture_with(home_dirs: &[&str]) -> Fixture {
    let dir = temp_dir("orq-raw-log-");
    let file = dir.join("raw.ndjson");
    let home_dirs = home_dirs.iter().map(|home| (*home).to_owned()).collect();
    let log = RawFrameLog::new(RawLogOptions { file_path: file.clone(), home_dirs, now: None });
    Fixture { dir, file, log }
}

fn read_lines(file: &str) -> Vec<Value> {
    fs::read_file_to_string(file).unwrap().split('\n').filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap()).collect()
}

fn sized_file(file: &str, bytes: i64) {
    fs::write_file(file, "").unwrap();
    fs::truncate(file, bytes).unwrap();
}

/// "high-rate delta frames are dropped, not written"
#[rt::test]
async fn high_rate_delta_frames_are_dropped() {
    let Fixture { log, file, .. } = &fixture();
    log.write(&json!({ "type": "content_block_delta" }));
    log.write(&json!({ "method": "session/update" }));
    log.write(&json!({ "messageType": "task.progress" }));
    // The runtime envelope nests the provider frame under `raw`.
    log.write(&json!({ "type": "envelope", "raw": { "method": "message.part.delta" } }));
    log.write(&json!({ "type": "turn/completed" }));
    log.close();
    assert_eq!(read_lines(file), [json!({ "type": "turn/completed" })]);
}

/// "an MCP env map is redacted key-wise — a token shape never matches it"
#[rt::test]
async fn an_mcp_env_map_is_redacted_key_wise() {
    let Fixture { log, file, .. } = &fixture();
    log.write(&json!({
        "method": "_x.ai/mcp/servers_updated",
        "servers": [{ "name": "centur", "env": { "CENTUR_API_KEY": "plain-text-not-token-shaped", "HOME": "/home/orquester" } }]
    }));
    log.close();
    assert_eq!(read_lines(file)[0]["servers"][0]["env"], json!({ "CENTUR_API_KEY": "[redacted]", "HOME": "[redacted]" }));
}

/// "credential-shaped keys and text are both scrubbed"
#[rt::test]
async fn credential_shaped_keys_and_text_are_both_scrubbed() {
    let Fixture { log, file, .. } = &fixture_with(&["/var/lib/orquester"]);
    log.write(&json!({
        "type": "auth",
        "apiKey": "whatever",
        "nested": { "access_token": "x", "note": "Authorization: Bearer abc.def-ghi" },
        "cwd": "/var/lib/orquester/workspaces/p"
    }));
    log.close();
    let written = &read_lines(file)[0];
    assert_eq!(written["apiKey"], "[redacted]");
    assert_eq!(written["nested"]["access_token"], "[redacted]");
    assert_eq!(written["nested"]["note"], "Authorization: [redacted]");
    assert_eq!(written["cwd"], "~/workspaces/p");
}

/// "camelCase credential keys are scrubbed too: Codex's chatgptAuthTokens login and refresh frames"
#[rt::test]
async fn camel_case_credential_keys_are_scrubbed_too() {
    let Fixture { log, file, .. } = &fixture();
    // The shapes the Codex box session sends (`account/login/start`) and answers (`account/chatgptAuthTokens/refresh`); a JWT
    // matches no textual token rule.
    let jwt = "eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjE4MDAwMDAwMDB9.c2lnbmF0dXJlLXNlY3JldA";
    log.write(&json!({
        "direction": "send",
        "frame": {
            "id": 3,
            "method": "account/login/start",
            "params": { "type": "chatgptAuthTokens", "accessToken": jwt, "chatgptAccountId": "ws-1", "chatgptPlanType": null }
        }
    }));
    log.write(&json!({
        "direction": "send",
        "frame": { "id": 1000, "result": { "accessToken": jwt, "chatgptAccountId": "ws-1", "chatgptPlanType": "pro" } }
    }));
    log.write(&json!({
        "direction": "recv",
        "frame": {
            "method": "x/other",
            "params": {
                "idToken": jwt,
                "refresh_token": jwt,
                "chatgptAccessToken": jwt,
                "rejectedAccessToken": jwt,
                "X-Api-Key": jwt,
                "APIKey": jwt,
                "clientSecret": jwt,
                "credentials": { "user": "u", "pass": jwt },
                // Usage counts are not credentials, whatever their key says.
                "usage": { "input_tokens": 812, "outputTokens": 40 },
                "tokens": { "input": 5, "output": 7 },
                "maxTokens": 4096,
                "tokenUsage": { "total": 3 },
                "tokenizer": "o200k",
                "headers": { "X-Custom": jwt }
            }
        }
    }));
    log.close();
    assert!(!fs::read_file_to_string(file).unwrap().contains(jwt), "no access token reaches the file");
    let lines = read_lines(file);
    let (login, refresh, other) = (&lines[0]["frame"], &lines[1]["frame"], &lines[2]["frame"]);
    assert_eq!(
        login["params"],
        json!({ "type": "chatgptAuthTokens", "accessToken": "[redacted]", "chatgptAccountId": "ws-1", "chatgptPlanType": null })
    );
    assert_eq!(refresh["result"], json!({ "accessToken": "[redacted]", "chatgptAccountId": "ws-1", "chatgptPlanType": "pro" }));
    let params = &other["params"];
    for key in ["idToken", "refresh_token", "chatgptAccessToken", "rejectedAccessToken", "X-Api-Key", "APIKey", "clientSecret"] {
        assert_eq!(params[key], "[redacted]", "{key}");
    }
    assert_eq!(params["credentials"], json!({ "user": "[redacted]", "pass": "[redacted]" }));
    assert_eq!(params["usage"], json!({ "input_tokens": 812, "outputTokens": 40 }));
    assert_eq!(params["tokens"], json!({ "input": 5, "output": 7 }));
    assert_eq!(params["maxTokens"], 4096);
    assert_eq!(params["tokenUsage"], json!({ "total": 3 }));
    assert_eq!(params["tokenizer"], "o200k");
    assert_eq!(params["headers"], json!({ "X-Custom": "[redacted]" }));
}

/// "a long string is capped per record"
#[rt::test]
async fn a_long_string_is_capped_per_record() {
    let Fixture { log, file, .. } = &fixture();
    log.write(&json!({ "type": "result", "text": "x".repeat(65_536 + 500) }));
    log.close();
    let written = read_lines(file);
    let text = written[0]["text"].as_str().unwrap();
    assert!(text.ends_with("…[truncated]"));
    assert!(str16::len(text) < 65_536 + 100);
}

/// "a cyclic frame is bounded by the depth cap, not fatal" (a `Value` cannot be cyclic: here the nesting goes past the cap)
#[rt::test]
async fn an_endlessly_nested_frame_is_bounded_by_the_depth_cap() {
    let Fixture { log, file, .. } = &fixture();
    let nested = (0..100).fold(json!({ "type": "loop" }), |inner, _| json!({ "type": "loop", "self": inner }));
    log.write(&nested);
    log.write(&json!({ "type": "fine" }));
    log.close();
    let lines = read_lines(file);
    assert_eq!(lines.len(), 2, "the nesting ends at the depth cap and still writes");
    let written = json::stringify(&lines[0]);
    assert!(written.contains("[depth]") && written.len() < 10_000, "deep input stays bounded");
    assert_eq!(lines[1], json!({ "type": "fine" }));
}

/// Not in the TS file: the field budget.
#[rt::test]
async fn a_frame_of_too_many_fields_is_cut() {
    let Fixture { log, file, .. } = &fixture();
    log.write(&json!({ "type": "wide", "list": vec![1; 2000], "after": 1 }));
    log.close();
    let written = &read_lines(file)[0];
    let list = written["list"].as_array().unwrap();
    assert_eq!((list.len(), list.last()), (1023, Some(&json!("[fields]"))));
    assert_eq!((written.get("after"), written.get("[fields]")), (None, Some(&json!(true))));
}

/// "the file rotates past 10 MiB and keeps at most 10 generations"
#[rt::test]
async fn the_file_rotates_past_10_mib_and_keeps_at_most_10_generations() {
    let Fixture { log, file, dir } = &fixture();
    // Existing bytes may be from a previous host; rotation is bounded even on reopen.
    fs::write_file(file, "old").unwrap();
    fs::truncate(file, 10 * MIB).unwrap();
    for generation in 1..=9 {
        fs::write_file(&format!("{file}.{generation}"), format!("generation {generation}")).unwrap();
    }
    log.write(&json!({ "type": "turn/completed" }));
    log.close();
    assert_eq!(read_lines(file), [json!({ "type": "turn/completed" })]);
    assert_eq!(fs::stat(&format!("{file}.1")).unwrap().size, 10 * MIB);
    assert_eq!(fs::read_file_to_string(&format!("{file}.9")).unwrap(), "generation 8");
    assert_eq!(fs::readdir(dir).unwrap().len(), 10);
}

/// Not in the TS file: the age bound a rotation applies to the thread's own rungs.
#[rt::test]
async fn a_rotation_drops_the_rungs_past_the_age_bound() {
    let dir = temp_dir("orq-raw-log-");
    let file = dir.join("raw.ndjson");
    sized_file(&file, 10 * MIB);
    let day = 24 * 60 * 60 * 1000;
    for (generation, age) in [(1, 13 * day), (2, 15 * day)] {
        let rung = dir.write(&format!("raw.ndjson.{generation}"), "old");
        let when = FileTime::date(rt::time::now_ms() - age);
        fs::utimes(&rung, when, when).unwrap();
    }
    let log = RawFrameLog::new(RawLogOptions { file_path: file.clone(), now: Some(Rc::new(rt::time::now_ms)), ..Default::default() });
    log.write(&json!({ "type": "turn/completed" }));
    log.close();
    let mut left = fs::readdir(&dir).unwrap();
    left.sort();
    assert_eq!(left, ["raw.ndjson", "raw.ndjson.1", "raw.ndjson.2"], "the 15-day-old one, now .3, is gone");
    assert_eq!(fs::stat(&file).unwrap().mode & 0o777, 0o600);
}

/// "a writer that cannot open its file degrades to a no-op"
#[rt::test]
async fn a_writer_that_cannot_open_its_file_degrades_to_a_no_op() {
    let Fixture { log, file, .. } = &fixture();
    // A directory where the file should be: every write fails.
    fs::mkdir(file, MkdirOptions::new()).unwrap();
    log.write(&json!({ "type": "turn/completed" }));
    log.flush();
    log.write(&json!({ "type": "later" }));
    log.flush();
    // And it stays quiet rather than failing on every later frame, even once the file could be written.
    fs::rmdir(file).unwrap();
    log.write(&json!({ "type": "turn/completed" }));
    log.close();
    assert!(!fs::exists(file));
}

/// "the buffer thresholds flush without waiting for the timer"
#[rt::test]
async fn the_byte_threshold_flushes_without_waiting_for_the_timer() {
    let Fixture { log, file, .. } = &fixture();
    // Each record is capped at 64 K chars, so the byte threshold needs ~17 of them, well under the record threshold.
    let big = json!({ "type": "payload", "blob": "z".repeat(65_536 * 2) });
    log.write(&big);
    assert!(!fs::exists(file), "one record is still buffered");
    for _ in 0..20 {
        log.write(&big);
    }
    assert!(fs::stat(file).unwrap().size > 0, "past 1 MiB the buffer flushes itself");
    log.close();
}

/// "the record threshold flushes on its own too"
#[rt::test]
async fn the_record_threshold_flushes_on_its_own_too() {
    let Fixture { log, file, .. } = &fixture();
    for i in 0..512 {
        log.write(&json!({ "type": "turn/completed", "i": i }));
    }
    assert_eq!(read_lines(file).len(), 512);
    log.close();
}

/// Not in the TS file: the batch window.
#[rt::test(paused)]
async fn a_buffered_frame_is_written_when_the_batch_window_ends() {
    let Fixture { log, file, .. } = &fixture();
    log.write(&json!({ "type": "one" }));
    rt::time::advance(999).await;
    assert!(!fs::exists(file));
    log.write(&json!({ "type": "two" }));
    rt::time::advance(1).await;
    assert_eq!(read_lines(file).len(), 2);
    log.write(&json!({ "type": "three" }));
    rt::time::advance(1_000).await;
    assert_eq!(read_lines(file).len(), 3, "the next frame opens a window of its own");
}

// The host-wide ceiling

fn seed_thread_log(root: &TempDir, thread_id: &str, file_name: &str, bytes: i64, age_ms: i64) -> String {
    let file = root.write(&format!("{thread_id}/{file_name}"), "");
    sized_file(&file, bytes);
    if age_ms > 0 {
        let when = FileTime::date(rt::time::now_ms() - age_ms);
        fs::utimes(&file, when, when).unwrap();
    }
    file
}

/// "the ceiling is enforced ACROSS threads, which rotation alone cannot do"
#[test]
fn the_ceiling_is_enforced_across_threads() {
    let root = temp_dir("orq-raw-ceiling-");
    let files: Vec<String> = (0..6)
        // t0 is the OLDEST, so oldest-first eviction takes it before t5.
        .map(|i| seed_thread_log(&root, &format!("t{i}"), "raw.ndjson.1", 128 * MIB, (6 - i) * 60_000))
        .collect();
    let result = prune_raw_log_directory(PruneRawLogInput { threads_root: &root, ..Default::default() });
    assert_eq!(result, PruneRawLogResult { deleted: 2, total_bytes: 512 * MIB });
    assert_eq!(files.iter().map(|file| fs::exists(file)).collect::<Vec<_>>(), [false, false, true, true, true, true]);
}

/// "a live file whose thread has an open writer is never unlinked"
#[test]
fn a_live_file_whose_thread_has_an_open_writer_is_never_unlinked() {
    let root = temp_dir("orq-raw-ceiling-");
    let live = seed_thread_log(&root, "live", "raw.ndjson", 300 * MIB, 600_000);
    let idle = seed_thread_log(&root, "idle", "raw.ndjson", 300 * MIB, 300_000);

    let ids = IndexSet::from(["live".to_owned()]);
    prune_raw_log_directory(PruneRawLogInput { threads_root: &root, live_thread_ids: Some(&ids), ..Default::default() });
    assert!(fs::exists(&live), "a file the host is appending to must survive");
    assert!(!fs::exists(&idle), "an idle thread's live file is fair game");
}

/// "another host's thread is never pruned, by age or by the ceiling (host updates P2.3 R16)"
#[test]
fn another_hosts_thread_is_never_pruned() {
    let root = temp_dir("orq-raw-ceiling-");
    let theirs_live = seed_thread_log(&root, "theirs", "raw.ndjson", 600 * MIB, 600_000);
    let theirs_stale = seed_thread_log(&root, "theirs", "raw.ndjson.3", 100, 30 * 24 * 60 * 60 * 1000);
    let ours = seed_thread_log(&root, "ours", "raw.ndjson", 300 * MIB, 300_000);

    prune_raw_log_directory(PruneRawLogInput { threads_root: &root, skip: Some(&|thread_id| thread_id == "theirs"), ..Default::default() });
    assert!(fs::exists(&theirs_live), "the host that writes it may be appending to it");
    assert!(fs::exists(&theirs_stale));
    assert!(fs::exists(&ours), "its bytes do not count towards this host's ceiling either");
}

/// "a rung past the age bound is removed even when the ceiling is not reached"
#[test]
fn a_rung_past_the_age_bound_is_removed_below_the_ceiling() {
    let root = temp_dir("orq-raw-ceiling-");
    let stale = seed_thread_log(&root, "t1", "raw.ndjson.2", 100, 30 * 24 * 60 * 60 * 1000);
    let fresh = seed_thread_log(&root, "t1", "raw.ndjson.1", 100, 0);
    let result = prune_raw_log_directory(PruneRawLogInput { threads_root: &root, ..Default::default() });
    assert!(!fs::exists(&stale));
    assert!(fs::exists(&fresh));
    assert_eq!(result.deleted, 1);
}

/// "a missing threads root is not an error"
#[test]
fn a_missing_threads_root_is_not_an_error() {
    let root = temp_dir("orq-raw-ceiling-").join("orq-nope-xyz");
    let result = prune_raw_log_directory(PruneRawLogInput { threads_root: &root, ..Default::default() });
    assert_eq!(result, PruneRawLogResult { deleted: 0, total_bytes: 0 });
}
