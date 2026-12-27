//! What `JSON.parse` and `JSON.stringify` do for the TypeScript store at any depth; its other behaviour is in `scan_service_test.rs`.
use super::*;

fn file(name: &str, size: i64) -> ScanNodeRef {
    ScanNode { name: name.to_owned(), size, apparent: size, items: 1, ..ScanNode::default() }.into()
}

fn scan(root: ScanNodeRef) -> SavedScan {
    let summary = StorageScanSummary {
        started_at: "2026-11-13T03:00:00.000Z".to_owned(),
        finished_at: "2026-11-13T03:04:00.000Z".to_owned(),
        duration_ms: 240_000,
        trigger: StorageScanTrigger::Schedule,
        scanner_version: "v5.39.0".to_owned(),
        scanned_bytes: 1,
        apparent_bytes: 2,
        items: 3,
        unreadable_dirs: 4,
        used_bytes_at_scan: None,
        unaccounted_bytes: 5,
    };
    SavedScan { volume: "/".to_owned(), summary, root }
}

#[test]
fn a_saved_scan_has_the_typescript_text_and_reads_back() {
    let smaller = Some(SmallerEntries { size: 7, apparent: 8, items: 9 });
    let empty = ScanNode { name: "no".to_owned(), items: 1, dir: true, unreadable: true, children: Some(Vec::new()), ..ScanNode::default() };
    let children = Some(vec![file("a\"b", 5), empty.into()]);
    let saved = scan(ScanNode { name: "/".to_owned(), size: 12, apparent: 13, items: 12, dir: true, children, smaller, ..ScanNode::default() }.into());
    let text = encode_saved_scan(&saved);
    let summary = r#"{"startedAt":"2026-11-13T03:00:00.000Z","finishedAt":"2026-11-13T03:04:00.000Z","durationMs":240000,"trigger":"schedule","scannerVersion":"v5.39.0","scannedBytes":1,"apparentBytes":2,"items":3,"unreadableDirs":4,"usedBytesAtScan":null,"unaccountedBytes":5}"#;
    let root = r#"["/",12,13,12,0,[["a\"b",5,5],["no",0,0,1,1,[]]],[7,8,9]]"#;
    assert_eq!(text, format!(r#"{{"format":"orquester.storage-scan","version":1,"volume":"/","summary":{summary},"root":{root}}}"#));
    assert_eq!(decode_saved_scan(&text), Some(saved));
    let extra = text.replacen("\"version\":1", "\"later\":{\"a\":[1,{}]},\"version\":1", 1);
    assert!(decode_saved_scan(&extra).is_some());
    for (from, to) in [
        ("\"version\":1", "\"version\":2"),
        ("\"volume\":\"/\"", "\"volume\":\"x\""),
        ("\"items\":3", "\"items\":-3"),
        (",\"usedBytesAtScan\":null", ""),
        ("[7,8,9]", "[7,8]"),
        ("[7,8,9]", "[7,8,9],1"),
        ("[\"a\\\"b\",5,5]", "[\"a\\\"b\",5]"),
        ("[\"a\\\"b\",5,5]", "7"),
        (root, "[\"/\",12,13]"),
        (root, "{}"),
        // What `JSON.parse` refuses.
        ("a\\\"b", "a\0b"),
        ("[7,8,9]", "[07,8,9]"),
        ("[7,8,9]", "[7.,8,9]"),
        // The last of two equal keys counts.
        ("\"root\":", "\"summary\":1,\"root\":"),
    ] {
        let edited = text.replacen(from, to, 1);
        assert_ne!(edited, text);
        assert_eq!(decode_saved_scan(&edited), None, "{to}");
    }
}

#[test]
fn a_tree_deeper_than_the_json_reader_goes_is_saved_and_read_back() {
    let mut node = file("leaf", 1);
    for _ in 0..5_000 {
        node = ScanNode { name: "d".to_owned(), size: 1, apparent: 1, items: 1, dir: true, children: Some(vec![node]), ..ScanNode::default() }.into();
    }
    let text = encode_saved_scan(&scan(node));
    let read = decode_saved_scan(&text).unwrap();
    assert_eq!(encode_saved_scan(&read), text);
}
