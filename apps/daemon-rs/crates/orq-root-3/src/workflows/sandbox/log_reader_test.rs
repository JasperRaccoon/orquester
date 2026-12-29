use super::*;
use crate::workflows::sandbox::redact::create_redactor;
use futures::StreamExt;
use rt::testing::{TempDir, temp_dir};
use std::cell::{Cell, RefCell};

fn redactor(secrets: &[(&str, &str)]) -> Rc<dyn SecretRedactor> {
    create_redactor(&secrets.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect())
}
fn log_file(content: impl AsRef<[u8]>) -> (TempDir, String) {
    let dir = temp_dir("orq-log-reader-test-");
    let path = dir.write("log.log", content);
    (dir, path)
}
async fn window(path: &str, offset: i64, max_bytes: i64, redactor: Option<&Rc<dyn SecretRedactor>>, hold_tail: bool) -> LogWindow {
    read_log_window(path, offset, Some(max_bytes), redactor, ReadLogWindowOptions { hold_tail }).await.unwrap()
}
async fn read_all_windows(path: &str, size: i64, redactor: Option<&Rc<dyn SecretRedactor>>) -> Vec<String> {
    let (mut windows, mut offset) = (Vec::new(), 0);
    for _ in 0..10_000 {
        let window = window(path, offset, size, redactor, false).await;
        assert!(window.next_offset > offset || window.eof, "the window at {offset} advances");
        windows.push(window.text);
        offset = window.next_offset;
        if window.eof {
            return windows;
        }
    }
    panic!("too many windows");
}

/// windows of any size cut at character boundaries and join to the whole text
#[rt::test]
async fn windows_cut_at_characters() {
    let text = "héllo wörld — ✓ 🎉 ascii tail\nsecond line ✓✓✓\n";
    let (_dir, path) = log_file(text);
    for size in 1..=12 {
        let windows = read_all_windows(&path, size, None).await;
        assert_eq!(windows.concat(), text, "windows of {size} bytes join to the text");
        assert!(!windows.iter().any(|window| window.contains('\u{fffd}')), "no window of {size} bytes splits a character");
    }
}

/// a secret is never split across windows
#[rt::test]
async fn a_secret_is_never_split() {
    let redactor = redactor(&[("KEY", "sk-live-ÄBC-123"), ("SHORT", "pw12")]);
    let (_dir, path) = log_file("x sk-live-ÄBC-123 y pw12 z sk-live-ÄBC-123pw12 end sk-live-ÄBC-12");
    let expected = "x «secret:KEY» y «secret:SHORT» z «secret:KEY»«secret:SHORT» end sk-live-ÄBC-12";
    for size in 1..=40 {
        let windows = read_all_windows(&path, size, Some(&redactor)).await;
        assert_eq!(windows.concat(), expected, "windows of {size} bytes join to the redacted text");
        let shown = windows.iter().any(|window| window.contains("sk-live-ÄBC-123") || window.contains("pw12"));
        assert!(!shown, "no window of {size} bytes shows a secret");
    }
}

/// an offset inside a secret serves its placeholder, never its tail
#[rt::test]
async fn an_offset_inside_a_secret() {
    let redactor = redactor(&[("KEY", "abcdefghij")]);
    let (_dir, path) = log_file("12345abcdefghij67890");
    let window = window(&path, 9, 100, Some(&redactor), false).await;
    assert_eq!(window.text, "«secret:KEY»67890", "the partial secret became its placeholder");
    assert!(window.eof, "and the window reached the end");
}

/// holdTail keeps back a partial character and a possible secret prefix
#[rt::test]
async fn hold_tail() {
    let redactor = redactor(&[("KEY", "topsecret")]);
    let (_dir, path) = log_file("line topsec");
    let first = window(&path, 0, 1000, Some(&redactor), true).await;
    assert!(!first.text.contains("topsec"), "the possible secret prefix is held");
    assert!(!first.eof, "the held bytes are still to come");
    rt::fs::append_file(&path, "ret done ").await.unwrap();
    let second = window(&path, first.next_offset, 1000, Some(&redactor), false).await;
    assert_eq!(first.text + &second.text, "line «secret:KEY» done ", "completed, it is redacted");

    let (_dir, partial) = log_file([b"ab ", &"✓".as_bytes()[..2]].concat());
    let held = window(&partial, 0, 1000, None, true).await;
    assert_eq!((held.text.as_str(), held.next_offset), ("ab ", 3), "an incomplete trailing character is held for the next read");
}

/// a missing file reads as empty
#[rt::test]
async fn a_missing_file() {
    let dir = temp_dir("orq-log-reader-test-");
    let window = window(&dir.join("nope.log"), 0, 100, None, false).await;
    assert_eq!(window, LogWindow { text: String::new(), next_offset: 0, eof: true, size: 0 });
}

/// followLog yields as the file grows and ends once it is not live and fully read
#[rt::test]
async fn follow_ends_once_read() {
    let (_dir, path) = log_file("");
    let live = Rc::new(Cell::new(true));
    let chunks = Rc::new(RefCell::new(String::new()));
    let is_live = live.clone();
    let options =
        FollowLogOptions { offset: None, is_live: Rc::new(move || is_live.get()), signal: None, redactor: Some(redactor(&[("KEY", "hunter22")])) };
    let mut follow = follow_log(&path, options);
    let (seen, log) = (chunks.clone(), path.clone());
    let reading = rt::spawn(async move {
        while let Some(chunk) = follow.next().await {
            seen.borrow_mut().push_str(&chunk.unwrap());
            // The writer finishes once the reader has seen the first line (the tail of a live file, a possible secret prefix, is held
            // back until more arrives or the file stops growing).
            if live.get() && seen.borrow().contains("line") {
                rt::fs::append_file(&log, " hunt").await.unwrap();
                rt::fs::append_file(&log, "er22 last").await.unwrap();
                live.set(false);
            }
        }
    });
    rt::fs::append_file(&path, "first hun").await.unwrap();
    rt::fs::append_file(&path, "ter22 line\nsecond").await.unwrap();
    reading.await;
    assert_eq!(*chunks.borrow(), "first «secret:KEY» line\nsecond «secret:KEY» last", "everything, redacted, in order");
}

/// an abort ends a live follow
#[rt::test]
async fn an_abort_ends_a_follow() {
    let (_dir, path) = log_file("abc");
    let controller = rt::abort::AbortController::new();
    let options = FollowLogOptions { offset: None, is_live: Rc::new(|| true), signal: Some(controller.signal()), redactor: None };
    let mut follow = follow_log(&path, options);
    let mut chunks = Vec::new();
    while let Some(chunk) = follow.next().await {
        chunks.push(chunk.unwrap());
        controller.abort();
    }
    assert_eq!(chunks, ["abc"], "the follow ended at the abort");
}
