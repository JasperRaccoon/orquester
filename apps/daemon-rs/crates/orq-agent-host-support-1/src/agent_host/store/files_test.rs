//! The byte-window readers and the torn-tail rules (no TS test covers this module by itself).
use super::*;
use rt::fs::sync;
use rt::testing::temp_dir;

#[rt::test]
async fn an_atomic_write_replaces_the_file_with_its_mode_and_leaves_no_temp_behind() {
    let dir = temp_dir("orq-files-");
    let file = dir.join("a/b/meta.json");
    atomic_write_file(&file, "one").await.unwrap();
    atomic_write_file(&file, "two").await.unwrap();
    assert_eq!(read_file_or_null(&file).await.unwrap().as_deref(), Some("two"));
    assert_eq!(sync::stat(&file).unwrap().mode & 0o777, 0o600);
    assert_eq!(sync::readdir(&dir.join("a/b")).unwrap(), ["meta.json"]);

    // A rename that fails takes its temp away and reports the failure.
    sync::mkdir(&dir.join("a/b/dir/full"), MkdirOptions::RECURSIVE).unwrap();
    assert!(atomic_write_file(&dir.join("a/b/dir"), "x").await.is_err());
    assert_eq!(sync::readdir(&dir.join("a/b")).unwrap().len(), 2);
}

#[rt::test]
async fn a_missing_file_is_no_error_for_any_reader() {
    let dir = temp_dir("orq-files-");
    let file = dir.join("absent");
    assert_eq!(read_file_or_null(&file).await.unwrap(), None);
    assert_eq!(file_size_or_zero(&file).await.unwrap(), 0);
    assert_eq!(read_file_window(&file, 0, None).await.unwrap(), None);
    assert_eq!(truncate_torn_tail(&file).await.unwrap(), 0);
    assert_eq!(read_last_complete_line(&file).await.unwrap(), None);
    assert_eq!(read_file_or_null(&dir).await.unwrap_err().code(), Some("EISDIR"));
}

#[test]
fn a_torn_fragment_and_empty_lines_are_not_lines() {
    for (text, lines, torn) in [
        ("", vec![], false),
        ("torn", vec![], true),
        ("a\n\nbé\n", vec!["a", "bé"], false),
        ("a\nb\ntorn", vec!["a", "b"], true),
        ("\n", vec![], false),
    ] {
        assert_eq!(split_complete_lines(text), lines, "{text:?}");
        let found = split_complete_line_spans(text.as_bytes());
        assert_eq!(found.spans.iter().map(|span| &text[span.start..span.newline]).collect::<Vec<_>>(), lines, "{text:?}");
        assert_eq!(found.torn, torn, "{text:?}");
    }
}

#[rt::test]
async fn a_window_is_clamped_to_the_file() {
    let dir = temp_dir("orq-files-");
    let file = dir.write("log", "0123456789");
    for (start, end, bytes) in [(0, None, "0123456789"), (4, Some(6), "45"), (8, Some(99), "89"), (6, Some(4), ""), (20, None, "")] {
        let window = read_file_window(&file, start, end).await.unwrap().unwrap();
        assert_eq!((window.bytes.as_slice(), window.size), (bytes.as_bytes(), 10), "{start}..{end:?}");
    }
}

#[rt::test]
async fn only_a_torn_tail_is_cut_however_long_it_is() {
    let dir = temp_dir("orq-files-");
    let long = "x".repeat(200 * 1024);
    for (text, kept) in [
        (String::new(), 0),
        ("a\nb\n".to_owned(), 4),
        ("a\nb\ntorn".to_owned(), 4),
        ("torn".to_owned(), 0),
        (format!("a\n{long}"), 2),
        (long.clone(), 0),
    ] {
        let file = dir.write("log", &text);
        assert_eq!(truncate_torn_tail(&file).await.unwrap(), kept);
        assert_eq!(sync::read_file_to_string(&file).unwrap(), text[..kept as usize]);
    }
}

#[rt::test]
async fn the_last_complete_line_is_whole_even_past_one_window() {
    let dir = temp_dir("orq-files-");
    let long = "x".repeat(100 * 1024);
    for (text, last) in [
        (String::new(), None),
        ("torn".to_owned(), None),
        ("a\nb\ntorn".to_owned(), Some("b")),
        ("only\n".to_owned(), Some("only")),
        (format!("a\n{long}\ntorn"), Some(long.as_str())),
        (format!("{long}\n"), Some(long.as_str())),
    ] {
        assert_eq!(read_last_complete_line(&dir.write("log", &text)).await.unwrap().as_deref(), last);
    }
}
