//! Port of apps/daemon/src/agent-host/support/tail-file.test.ts
//!
//! `FileTail` against a real temp dir. Nothing here waits on a sleep: every read is driven explicitly.
use super::*;
use rt::fs::sync;
use rt::testing::temp_dir;
use serde_json::json;

fn tail(path: &str) -> Rc<FileTail> {
    FileTail::new(FileTailOptions { path: path.to_owned(), ..Default::default() })
}
fn read(text: &str, done: bool) -> FileTailRead {
    FileTailRead { text: text.to_owned(), done }
}

/// "reads only the bytes appended since the previous read"
#[rt::test]
async fn reads_only_the_bytes_appended_since_the_previous_read() {
    let dir = temp_dir("orq-tail-");
    let path = dir.write("append.log", "first\n");
    let tail = tail(&path);

    assert_eq!(tail.read().await, read("first\n", false));
    // Nothing new: an empty read is not an end.
    assert_eq!(tail.read().await, read("", false));

    sync::append_file(&path, "second\n").unwrap();
    assert_eq!(tail.read().await.text, "second\n", "only the appended bytes, never the whole file again");
}

/// "two reads started together (a poll and a drain) are serialised: each byte comes out once, in order"
#[rt::test]
async fn two_reads_started_together_are_serialised() {
    let dir = temp_dir("orq-tail-");
    let path = dir.write("concurrent.log", "line one\n");
    let tail = tail(&path);
    let first = tail.read();
    let second = tail.read();
    assert_eq!(first.await, read("line one\n", false));
    assert_eq!(second.await, read("", false), "the second starts where the first left off");
    sync::append_file(&path, "line two\n").unwrap();
    let all = rt::promise::all_settled([tail.read(), tail.read(), tail.read()]).await;
    assert_eq!(all.iter().map(|part| part.text.as_str()).collect::<String>(), "line two\n");
    assert_eq!(tail.bytes_read(), "line one\nline two\n".len() as i64);
}

/// "a multibyte character split across two reads decodes once, whole"
#[rt::test]
async fn a_multibyte_character_split_across_two_reads_decodes_once() {
    let dir = temp_dir("orq-tail-");
    // "é" is two bytes; a 64 KiB read window puts its first byte at the end of read one and its second at the start of read two.
    let whole = format!("{}ébb", "a".repeat(65535));
    let tail = tail(&dir.write("utf8.log", &whole));

    let mut text = String::new();
    while tail.bytes_read() < whole.len() as i64 {
        let before = tail.bytes_read();
        let part = tail.read().await;
        assert!(tail.bytes_read() > before, "the read makes progress");
        text.push_str(&part.text);
    }
    assert_eq!(text, whole);
}

/// "stops at the per-shell cap with one truncation notice naming the file"
#[rt::test]
async fn stops_at_the_per_shell_cap_with_one_notice_naming_the_file() {
    let dir = temp_dir("orq-tail-");
    let path = dir.write("big.log", "x".repeat(1024 * 1024 + 1));
    let tail = tail(&path);
    let mut text = String::new();
    loop {
        let part = tail.read().await;
        text.push_str(&part.text);
        if part.done {
            break;
        }
        assert_ne!(part.text, "", "the read makes progress");
    }
    assert_eq!(tail.bytes_read(), 1024 * 1024);
    let notice = text.strip_prefix("x".repeat(1024 * 1024).as_str()).unwrap();
    assert_eq!(
        notice,
        format!("\n[orquester] this shell has written more than 1 MiB; the live tail stops here — the full output is at {path}"),
        "the notice names the file so the user can read the rest"
    );

    assert_eq!(tail.read().await, read("", true), "and then nothing, ever again");
}

/// "an unreadable file yields ONE notice carrying the code and the path, then nothing"
#[rt::test]
async fn an_unreadable_file_yields_one_notice_then_nothing() {
    let dir = temp_dir("orq-tail-");
    let path = dir.join("does-not-exist.log");
    let tail = tail(&path);

    assert_eq!(tail.read().await, read(&format!("[orquester] cannot read the shell's output file (ENOENT): {path}"), true));
    assert_eq!(tail.read().await, read("", true));
}

/// "restarts from the beginning when the file is truncated under it"
#[rt::test]
async fn restarts_from_the_beginning_when_the_file_is_truncated() {
    let dir = temp_dir("orq-tail-");
    let path = dir.write("rotated.log", "0123456789");
    let tail = tail(&path);
    assert_eq!(tail.read().await.text, "0123456789");

    sync::write_file(&path, "new").unwrap();
    assert_eq!(tail.read().await.text, "new", "a shorter file is a new file, not a negative read");
}

/// "resolves a leading ~/ against the CLI's own HOME and leaves everything else alone"
#[test]
fn resolves_a_leading_tilde_against_the_clis_own_home() {
    assert_eq!(resolve_tilde_path("~/tmp/a.output", "/homes/acc-1"), "/homes/acc-1/tmp/a.output");
    assert_eq!(resolve_tilde_path("~", "/homes/acc-1"), "/homes/acc-1");
    assert_eq!(resolve_tilde_path("/var/tmp/a.output", "/homes/acc-1"), "/var/tmp/a.output");
    // Another user's home is NOT ours to guess.
    assert_eq!(resolve_tilde_path("~root/x", "/homes/acc-1"), "~root/x");
    assert_eq!(resolve_tilde_path("~/tmp/a", ""), "~/tmp/a", "no home, no rewrite");
}

/// Not in the TS file, which leaves `JsonlFileTail` to the Claude adapter's tests.
#[rt::test]
async fn a_jsonl_tail_waits_for_its_file_and_its_newlines_and_never_follows_a_link() {
    let dir = temp_dir("orq-tail-");
    let path = dir.join("agent.jsonl");
    let tail = JsonlFileTail::new(FileTailOptions { path: path.clone(), ..Default::default() });
    assert_eq!(tail.read().await, JsonlFileTailRead::default(), "not written yet is not an end");

    sync::write_file(&path, "{\"n\":1}\nnot json\n\n{\"n\":").unwrap();
    let (first, same) = (tail.read(), tail.read());
    assert!(first.ptr_eq(&same), "one read at a time");
    assert_eq!(first.await.records, [json!({ "n": 1 })]);
    sync::append_file(&path, "2}\n").unwrap();
    assert_eq!(tail.read().await.records, [json!({ "n": 2 })]);

    sync::write_file(&path, "{\"n\":3}\n").unwrap();
    assert_eq!(tail.read().await.records, [json!({ "n": 3 })], "a replaced file is read from its start");

    let link = dir.join("link.jsonl");
    sync::symlink(&path, &link).unwrap();
    let linked = JsonlFileTail::new(FileTailOptions { path: link, ..Default::default() });
    assert_eq!(linked.read().await, JsonlFileTailRead { records: vec![], done: true });
}
