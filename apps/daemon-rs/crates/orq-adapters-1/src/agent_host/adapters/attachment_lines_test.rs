//! Port of apps/daemon/src/agent-host/adapters/attachment-lines.test.ts
use super::*;

fn line(name: &str, path: &str) -> AttachmentPathLine {
    AttachmentPathLine { name: name.to_owned(), path: path.to_owned() }
}

/// appends an `Attached files:` block as a suffix, one `- name: path` line per attachment
#[test]
fn appends_the_block_as_a_suffix() {
    assert_eq!(
        append_attachment_path_lines("look at these", &[line("q3.xlsx", "/a/t1-1-xlsx.xlsx"), line("notes.txt", "/a/t1-2-txt.txt")], None),
        "look at these\n\nAttached files:\n- q3.xlsx: /a/t1-1-xlsx.xlsx\n- notes.txt: /a/t1-2-txt.txt"
    );
}

/// is the block alone when the text is empty, so an attachment-only turn still says something
#[test]
fn is_the_block_alone_when_the_text_is_empty() {
    assert_eq!(append_attachment_path_lines("", &[line("q3.xlsx", "/a/x.xlsx")], None), "Attached files:\n- q3.xlsx: /a/x.xlsx");
}

/// skips a path the text already names (the composer put it there, §7.4) and returns the text by identity when nothing is left
#[test]
fn skips_a_path_the_text_already_names() {
    let text = "see /a/x.xlsx please";
    assert_eq!(append_attachment_path_lines(text, &[line("x.xlsx", "/a/x.xlsx")], None), text);
    assert_eq!(
        append_attachment_path_lines(text, &[line("x.xlsx", "/a/x.xlsx"), line("y.csv", "/a/y.csv")], None),
        "see /a/x.xlsx please\n\nAttached files:\n- y.csv: /a/y.csv"
    );
    assert_eq!(append_attachment_path_lines(text, &[], None), text);
}

/// collapses a run of control characters in a name to one space, so a name cannot forge a line of the turn
#[test]
fn collapses_control_characters_in_a_name() {
    assert_eq!(append_attachment_path_lines("", &[line("bad\nname.txt", "/a/b.txt")], None), "Attached files:\n- bad name.txt: /a/b.txt");
    assert_eq!(append_attachment_path_lines("", &[line("a\r\n\u{7f}b.txt", "/a/c.txt")], None), "Attached files:\n- a b.txt: /a/c.txt");
}

/// flattens C1 controls and Unicode line separators too, trims, caps a name at 255 and never leaves it empty
#[test]
fn flattens_trims_and_caps_a_name() {
    assert_eq!(
        append_attachment_path_lines("", &[line(" a\u{85}b\u{2028}c\u{2029}d.txt ", "/a/d.txt")], None),
        "Attached files:\n- a b c d.txt: /a/d.txt"
    );
    let long = format!("{}.txt", "x".repeat(300));
    assert_eq!(append_attachment_path_lines("", &[line(&long, "/a/l.txt")], None), format!("Attached files:\n- {}: /a/l.txt", "x".repeat(255)));
    // A cap never splits a surrogate pair.
    let emoji = "\u{1F600}".repeat(300);
    assert_eq!(attached_file_line(&emoji, Some("/p"))["Attached file: ".len()..].chars().count(), 255 + " (/p)".len());
    assert_eq!(append_attachment_path_lines("", &[line("\0\n\t", "/a/e")], None), "Attached files:\n- attachment: /a/e");
}

/// names an answer's file on one line, with its path or as not available (§6.2)
#[test]
fn names_an_answers_file_on_one_line() {
    assert_eq!(attached_file_line("notes.md", Some("/a/notes.md")), "Attached file: notes.md (/a/notes.md)");
    assert_eq!(attached_file_line("a\u{85}b\u{2028}c", None), "Attached file: a b c (not available)");
}

/// reads `namedIn` for a path already named, and still appends to `text` (§4.6.8)
#[test]
fn reads_named_in_for_a_path_already_named() {
    // A skill dispatch: the block rides the leading prose, the path the user typed sits in the command block.
    let lines = [line("x.xlsx", "/a/x.xlsx")];
    assert_eq!(append_attachment_path_lines("please", &lines, Some("please $review /a/x.xlsx")), "please");
    assert_eq!(append_attachment_path_lines("please", &lines, Some("please $review")), "please\n\nAttached files:\n- x.xlsx: /a/x.xlsx");
}

/// removes a literal persisted trailing attachment block
#[test]
fn removes_a_trailing_block() {
    assert_eq!(
        strip_attachment_path_lines("look at these\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx\n- b c.txt: /a/b c.txt"),
        "look at these"
    );
}

/// keeps a block that is the whole message: a replay has no attachment chips to show instead
#[test]
fn keeps_a_block_that_is_the_whole_message() {
    let alone = "Attached files:\n- q3.xlsx: /a/q3.xlsx";
    assert_eq!(strip_attachment_path_lines(alone), alone);
    // Nothing but whitespace before it is nothing of the user's either.
    let blank = " \n\nAttached files:\n- q3.xlsx: /a/q3.xlsx";
    assert_eq!(strip_attachment_path_lines(blank), blank);
}

/// returns text without a trailing block by identity, including a mid-text mention
#[test]
fn returns_text_without_a_trailing_block() {
    let plain = "see /a/q3.xlsx please";
    assert_eq!(strip_attachment_path_lines(plain), plain);
    let mid = "my own prose\n\nAttached files:\n- a: /x\n\nand then I wrote more";
    assert_eq!(strip_attachment_path_lines(mid), mid);
    assert_eq!(strip_attachment_path_lines(""), "");
}

/// answers in linear time when a block-shaped run fails at its last line
#[test]
fn answers_in_linear_time_when_a_run_fails_at_its_last_line() {
    // Each `- a: b: c` line splits into a name and a path two ways, and a per-line `[^\n]*: [^\n]+` retries every combination of splits before
    // a run that fails at its end gives up: 2^14 of them here. The guard is RELATIVE: the baseline is a run of the same length whose lines split
    // one way only. This thread's CPU time excludes scheduler delays and the other tests.
    let run = |line: &str| format!("hi\n\nAttached files:\n{}\nand then more", [line; 14].join("\n"));
    let (pathological, trivial) = (run("- a: b: c"), run("- abcd: e"));
    let cpu = || std::time::Duration::from(nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).unwrap());
    let time = |text: &str| {
        let start = cpu();
        for _ in 0..2000 {
            assert_eq!(strip_attachment_path_lines(text), text);
        }
        (cpu() - start).as_micros()
    };
    // Compile the pattern first, then use the least CPU consumption of three runs on each.
    let best = |text: &str| {
        time(text);
        time(text).min(time(text)).min(time(text))
    };
    let baseline = best(&trivial).max(1_000);
    let elapsed = best(&pathological);
    assert!(elapsed < baseline * 25, "expected <{}µs CPU (25x the {baseline}µs linear baseline), took {elapsed}µs", baseline * 25);
    // The same lines closing the text are still one block: a name may hold ": ".
    assert_eq!(strip_attachment_path_lines(pathological.strip_suffix("\nand then more").unwrap()), "hi");
}

/// recognises persisted attachment-only blocks
#[test]
fn recognises_attachment_only_blocks() {
    assert!(is_attachment_path_block("Attached files:\n- q3.xlsx: /a/q3.xlsx"));
    assert!(is_attachment_path_block("Attached files:\n- q3.xlsx: /a/q3.xlsx\n- b c.txt: /a/b c.txt"));
    // A name may hold ": ": the same lookahead line form as the strip.
    assert!(is_attachment_path_block("Attached files:\n- a: b: c"));
}

/// is false for anything around the block (leading blank lines, trailing prose) and for empty text
#[test]
fn is_false_for_anything_around_the_block() {
    assert!(!is_attachment_path_block("\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx"));
    assert!(!is_attachment_path_block("Attached files:\n- q3.xlsx: /a/q3.xlsx\n\nand more"));
    assert!(!is_attachment_path_block("hi\n\nAttached files:\n- q3.xlsx: /a/q3.xlsx"));
    assert!(!is_attachment_path_block("Attached files:\n- q3.xlsx: /a/q3.xlsx\n"));
    assert!(!is_attachment_path_block("Attached files:"));
    assert!(!is_attachment_path_block(""));
}
