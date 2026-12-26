//! Not in the TS tests: what a newer build, a person or an imported file left in an entry's frontmatter. The expected texts are what
//! `entry-file.ts` answers.
use super::{parse_entry_file, serialize_entry_file};

const ID: &str = "ke_abcdefgh2345";

fn file(front: &str) -> String {
    format!("---\nid: {ID}\ntitle: \"T: x\"\nsavedAt: 2026-10-23T10:00:00.000Z\ncontentHash: {}\n{front}---\nb", "ab".repeat(32))
}
/// The entry with `front` among its frontmatter, read and written again.
fn rewritten(front: &str) -> String {
    let parsed = parse_entry_file(&file(front), ID).unwrap();
    serialize_entry_file(&parsed.meta, &parsed.extra, &parsed.body).unwrap()
}
fn written(first: &str, saved_from: &str, last: &str) -> String {
    format!(
        "---\n{first}id: {ID}\ntitle: \"T: x\"\nkind: note\nauthor: null\nhandle: null\nurl: null\npostedAt: null\nsavedAt: 2026-10-23T10:00:00.000Z\n\
         updatedAt: 2026-10-23T10:00:00.000Z\nsavedFrom:\n{saved_from}collections: []\ncontentHash: {}\nlinkState: pending\n{last}---\nb",
        "ab".repeat(32)
    )
}

#[test]
fn unknown_frontmatter_is_written_back_as_a_js_object_holds_it() {
    let numbers = rewritten("zeta: 1\n10: ten\n2: two\nnan: .nan\nneg: -0\nbig: 123456789012345678901\nhex: 0x1F\nf: 1.0\n");
    let last = "zeta: 1\nnan: .nan\nneg: -0\nbig: 123456789012345680000\nhex: 31\nf: 1\n";
    assert_eq!(numbers, written("\"2\": two\n\"10\": ten\n", "  by: user\n", last));
    assert_eq!(rewritten("x: &a [1]\ny: *a\n"), written("", "  by: user\n", "x: &a1\n  - 1\ny: *a1\n"));
    // `front["__proto__"] = …` writes nothing; a spread keeps it.
    assert_eq!(rewritten("__proto__:\n  a: 1\nz: 2\n"), written("", "  by: user\n", "z: 2\n"));
    let saved_from = rewritten("savedFrom:\n  9: x\n  by: flow\n  __proto__: 4\n");
    assert_eq!(saved_from, written("", "  \"9\": x\n  by: flow\n  __proto__: 4\n", ""));
    assert_eq!(rewritten("savedFrom: sess\n"), written("", "  by: agent\n  sessionId: sess\n", ""), "the older form, a bare session id");
}

#[test]
fn a_frontmatter_that_does_not_read_says_which_field_and_one_nested_without_end_is_refused() {
    let refused = |front: &str| parse_entry_file(&file(front), ID).unwrap_err().message().to_string();
    assert_eq!(refused("savedFrom: {by: agent, sessionId: ''}\n"), "frontmatter savedFrom.sessionId: String must contain at least 1 character(s)");
    assert_eq!(refused("savedFrom: 5\n"), "frontmatter savedFrom: Invalid input");
    assert_eq!(refused("updatedAt: bad\n"), "frontmatter updatedAt: Invalid datetime");
    assert_eq!(refused("title: again\n"), "frontmatter is not valid YAML (Map keys must be unique)");
    // An imported file can hold this: it must not take the daemon's stack.
    let deep = format!("x: {}{}\n", "[".repeat(100_000), "]".repeat(100_000));
    assert_eq!(refused(&deep), "frontmatter is not valid YAML (Maximum call stack size exceeded)");
}
