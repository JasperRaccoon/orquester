//! Port of apps/daemon/src/storage/export-parser.test.ts
use super::super::tree::{ScanNode, ScanNodeRef, SmallerEntries};
use super::*;

// gdu v5.39.0's export (`--output-attrs name,asize,dsize,ino`) of a small tree: a hard link pair, an unreadable dir, a fifo and a symlink
// without dsize, names that need every kind of escape (control char, quote, newline, a surrogate pair) and raw UTF-8. The root's dsize
// carries its own 4096-byte block on top of its children.
const EXPORT: &str = r#"[1,2,{"progname":"gdu","progver":"v5.39.0","timestamp":1794589601},
[{"name":"/vol","asize":2100519,"dsize":2134016},
{"name":"\u0001ctl","asize":2,"dsize":4096},
{"name":"fifo"},
{"name":"link","asize":4},
[{"name":"sp ace","asize":1,"dsize":8192},
{"name":"q\"uo\nte \ud83d\ude00 é\/\\","asize":1,"dsize":4096}],
[{"name":"noread","asize":512,"dsize":4096,"read_error":true}
],
[{"name":"a","asize":100000,"dsize":110592},
{"name":"big","asize":100000,"dsize":102400,"ino":15759022,"hlnkc":true},
[{"name":"b","asize":0,"dsize":4096},
{"name":"hl","asize":100000,"dsize":102400,"ino":15759022,"hlnkc":true}]],
{"name":"huge","asize":2000000,"dsize":2002944}]]
"#;

async fn parse_in(text: &str, min_keep_bytes: i64, chunk_size: usize) -> Result<ParsedScan> {
    let chunks: Vec<Vec<u8>> = text.as_bytes().chunks(chunk_size).map(<[u8]>::to_vec).collect();
    parse_gdu_export(Readable::from_chunks(chunks), PruneOptions { min_keep_bytes, ..PruneOptions::default() }).await
}
async fn parse(text: &str, min_keep_bytes: i64) -> Result<ParsedScan> {
    parse_in(text, min_keep_bytes, text.len()).await
}

fn child(node: &ScanNodeRef, name: &str) -> ScanNodeRef {
    let node = node.borrow();
    let found = node.children.iter().flatten().find(|entry| entry.borrow().name == name).cloned();
    found.unwrap_or_else(|| panic!("{name} kept under {}", node.name))
}
fn totals(node: &ScanNodeRef) -> (i64, i64, i64) {
    let node = node.borrow();
    (node.size, node.apparent, node.items)
}

/// totals come from the children, hard links count once, and small entries fold into their directory's smaller
#[rt::test]
async fn totals_come_from_the_children_and_small_entries_fold() {
    let scan = parse(EXPORT, 100_000).await.unwrap();
    assert_eq!(scan.scanner_version.as_deref(), Some("v5.39.0"));
    assert_eq!(scan.unreadable_dirs, 1);
    let root = scan.root;
    assert_eq!(totals(&root), (2134016, 2100519, 12));
    // Biggest first; the tiny unreadable dir is kept so the map can flag it.
    let kept: Vec<_> = root.borrow().children.iter().flatten().map(|entry| (entry.borrow().name.clone(), entry.borrow().size)).collect();
    assert_eq!(kept, [("huge".to_owned(), 2002944), ("a".to_owned(), 110592), ("noread".to_owned(), 4096)]);
    assert!(child(&root, "noread").borrow().unreadable);
    // ctl + fifo + link + "sp ace" (a dir of 2 items): everything under 100 kB.
    assert_eq!(root.borrow().smaller, Some(SmallerEntries { size: 4096 + 8192, apparent: 2 + 4 + 1, items: 5 }));
    let a = child(&root, "a");
    assert_eq!(totals(&a), (110592, 100000, 4));
    // The second link of the inode adds an entry but no bytes.
    assert_eq!(a.borrow().smaller, Some(SmallerEntries { size: 4096, apparent: 0, items: 2 }));
    let big = ScanNode { name: "big".to_owned(), size: 102400, apparent: 100000, items: 1, ..ScanNode::default() };
    assert_eq!(*child(&a, "big").borrow(), big);
}

/// a small unreadable directory is kept with the small directories that lead to it
#[rt::test]
async fn a_small_unreadable_directory_is_kept_with_the_ones_that_lead_to_it() {
    let text = concat!(
        r#"[1,2,{},[{"name":"/etc","asize":0,"dsize":8192},"#,
        r#"[{"name":"ssl","asize":0,"dsize":8192},{"name":"cnf","asize":10,"dsize":4096},"#,
        r#"[{"name":"private","asize":0,"dsize":4096,"read_error":true}]]]]"#,
    );
    let scan = parse(text, 1024 * 1024).await.unwrap();
    assert_eq!(scan.unreadable_dirs, 1);
    let ssl = child(&scan.root, "ssl");
    assert!(child(&ssl, "private").borrow().unreadable);
    assert_eq!(ssl.borrow().smaller, Some(SmallerEntries { size: 4096, apparent: 10, items: 1 }));
    assert_eq!(scan.root.borrow().smaller, None);
}

/// names decode every JSON escape and raw UTF-8, whatever the chunk boundaries
#[rt::test]
async fn names_decode_every_escape_whatever_the_chunk_boundaries() {
    let whole = parse(EXPORT, 1).await.unwrap();
    let spaced = child(&whole.root, "sp ace");
    let names: Vec<_> = spaced.borrow().children.iter().flatten().map(|entry| entry.borrow().name.clone()).collect();
    assert_eq!(names, ["q\"uo\nte \u{1F600} é/\\"]);
    child(&whole.root, "\u{1}ctl");
    for chunk_size in [1, 2, 3, 7] {
        assert_eq!(parse_in(EXPORT, 1, chunk_size).await.unwrap(), whole, "chunks of {chunk_size} bytes");
    }
}

/// a deeply nested export parses without recursion and keeps every ancestor of a kept entry
#[rt::test]
async fn a_deeply_nested_export_parses_without_recursion() {
    let depth = 20_000;
    let text = [
        "[1,2,{\"progname\":\"gdu\",\"progver\":\"v5.39.0\"},\n",
        r#"[{"name":"/deep","asize":0,"dsize":4096},"#,
        &r#"[{"name":"d","asize":0,"dsize":4096},"#.repeat(depth),
        r#"{"name":"leaf","asize":5000000,"dsize":5000192}"#,
        &"]".repeat(depth),
        "]]",
    ]
    .concat();
    let scan = parse(&text, 1024 * 1024).await.unwrap();
    let mut node = scan.root.clone();
    let mut levels = 0;
    loop {
        let next = node.borrow().children.as_ref().and_then(|children| children.first().cloned());
        let Some(next) = next else { break };
        node = next;
        levels += 1;
    }
    assert_eq!(levels, depth + 1);
    assert_eq!(node.borrow().name, "leaf");
    assert_eq!(scan.root.borrow().size, 5000192);
    assert_eq!(scan.root.borrow().items, depth as i64 + 2);
}

/// a truncated or malformed export is rejected
#[rt::test]
async fn a_truncated_or_malformed_export_is_rejected() {
    let refused = async |text: &str, reasons: &[&str]| {
        let error = parse(text, 1).await.unwrap_err();
        assert!(reasons.iter().any(|reason| error.message().contains(reason)), "{error}");
    };
    refused(&EXPORT[..EXPORT.len() - 8], &["truncated"]).await;
    refused(&EXPORT.replacen("\"asize\":2,", "\"asize\" 2,", 1), &["Malformed"]).await;
    refused(&EXPORT.replacen("[{\"name\":\"a\"", "[[\"name\"", 1), &["Malformed", "structure"]).await;
    refused(&format!("{EXPORT}]"), &["Malformed"]).await;
}

/// Two sparse files of nearly 8 EiB each: their sum is no `i64`. TS adds numbers and goes on.
#[rt::test]
async fn sizes_that_add_up_past_the_largest_integer_do_not_overflow() {
    let sparse = r#"{"name":"s","asize":9223372036854775807,"dsize":4096}"#;
    let text = format!(r#"[1,2,{{}},[{{"name":"/v","asize":0,"dsize":4096}},{sparse},{sparse},[{{"name":"d","asize":0,"dsize":0}},{sparse}]]]"#);
    for min_keep_bytes in [1, 1024 * 1024] {
        let scan = parse(&text, min_keep_bytes).await.unwrap();
        assert_eq!(totals(&scan.root), (3 * 4096, i64::MAX, 5));
    }
}
