//! Port of apps/daemon/src/terminal-history.test.ts
use super::*;

/// The visible text of the chunks, and what stays pending.
fn sanitize(chunks: &[&str]) -> (String, String) {
    let (mut text, mut pending) = (String::new(), String::new());
    for chunk in chunks {
        let result = sanitize_terminal_replay_chunk(&pending, chunk);
        text += &result.visible_text;
        pending = result.pending_control_sequence;
    }
    (text, pending)
}
fn sanitized(visible_text: &str, pending_control_sequence: &str) -> SanitizedReplayChunk {
    SanitizedReplayChunk { visible_text: visible_text.to_owned(), pending_control_sequence: pending_control_sequence.to_owned() }
}

// TerminalOutputRing.

/// "keeps everything below the cap, in order"
#[test]
fn keeps_everything_below_the_cap_in_order() {
    let mut ring = TerminalOutputRing::with_max_chars(1024);
    let lines: Vec<_> = (0..10).map(|i| format!("line {i}\r\n")).collect();
    lines.iter().for_each(|line| ring.append(line));
    assert_eq!(ring.value(), lines.concat());
    assert_eq!(ring.length(), ring.value().len());
}

/// "retains at most the cap and only ever drops from the front"
#[test]
fn retains_at_most_the_cap_and_only_drops_from_the_front() {
    let mut ring = TerminalOutputRing::with_max_chars(4096);
    let mut all = String::new();
    for i in 0..5000 {
        let chunk = format!("row {i} {}\n", "x".repeat(i % 37));
        all += &chunk;
        ring.append(&chunk);
        assert!(ring.length() <= 4096);
    }
    let value = ring.value();
    assert!(all.ends_with(&value), "the ring is a suffix of the output");
    // The cut landed on a line start, not mid-line.
    assert!(rt::re!(r"^row \d+ ").test(&value));
}

/// "large single appends are trimmed to the cap"
#[test]
fn large_single_appends_are_trimmed_to_the_cap() {
    let mut ring = TerminalOutputRing::with_max_chars(100);
    ring.append(&"a".repeat(10_000));
    assert_eq!(ring.value(), "a".repeat(100));
    ring.append(&"b".repeat(30));
    assert_eq!(ring.value(), "a".repeat(70) + &"b".repeat(30));
}

/// "never starts with a lone low surrogate"
#[test]
fn never_splits_a_surrogate_pair() {
    let mut ring = TerminalOutputRing::with_max_chars(9);
    // Ten astral characters (20 code units), no line or sequence starts.
    ring.append(&"😀".repeat(10));
    let value = ring.value();
    assert!(rt::str16::len(&value) <= 9);
    assert_eq!(value, "😀".repeat(4));
}

/// "trimming does not start the replay inside an escape sequence"
#[test]
fn trimming_does_not_start_inside_an_escape_sequence() {
    let mut ring = TerminalOutputRing::with_max_chars(64);
    // Without a nearby boundary search the cut would land mid-sequence.
    ring.append(&("p".repeat(40) + &"\x1b[38;5;196mred\x1b[0m".repeat(4)));
    let value = ring.value();
    assert!(value.starts_with('\x1b'), "{value:?}");
}

/// "strips queries split across appends and keeps the rest"
#[test]
fn strips_queries_split_across_appends() {
    let mut ring = TerminalOutputRing::new();
    ring.append("before\x1b[");
    ring.append("6nafter");
    assert_eq!(ring.value(), "beforeafter");
}

/// "an unterminated huge OSC is stored rather than held forever"
#[test]
fn an_unterminated_huge_osc_is_stored() {
    let mut ring = TerminalOutputRing::new();
    ring.append(&format!("\x1b]1337;File=:{}", "A".repeat(20 * 1024)));
    assert!(ring.value().starts_with("\x1b]1337;File=:"));
    ring.append("tail\x07done");
    assert!(ring.value().ends_with("tail\x07done"));
}

/// "clear empties it"
#[test]
fn clear_empties_it() {
    let mut ring = TerminalOutputRing::new();
    ring.append("abc");
    ring.clear();
    assert_eq!(ring.value(), "");
    assert_eq!(ring.length(), 0);
    ring.append("d");
    assert_eq!(ring.value(), "d");
}

// sanitizeTerminalReplayChunk.

/// "passes plain text through untouched"
#[test]
fn passes_plain_text_through() {
    assert_eq!(sanitize_terminal_replay_chunk("", "hello\r\n"), sanitized("hello\r\n", ""));
}

/// "strips the ..." (one TS test per row)
#[test]
fn strips_query_traffic() {
    for (name, sequence) in [
        ("primary DA query", "\x1b[c"),
        ("primary DA query with 0", "\x1b[0c"),
        ("primary DA reply", "\x1b[?1;2c"),
        ("secondary DA query", "\x1b[>c"),
        ("secondary DA reply", "\x1b[>0;276;0c"),
        ("tertiary DA query", "\x1b[=c"),
        ("tertiary DA reply", "\x1bP!|00000000\x1b\\"),
        ("DSR status query", "\x1b[5n"),
        ("CPR query", "\x1b[6n"),
        ("CPR reply", "\x1b[12;40R"),
        ("DECRQM query", "\x1b[?2026$p"),
        ("DECRPM reply", "\x1b[?2026;2$y"),
        ("XTVERSION query", "\x1b[>q"),
        ("kitty keyboard query", "\x1b[?u"),
        ("DECRQSS query", "\x1bP$qm\x1b\\"),
        ("XTGETTCAP query", "\x1bP+q544e\x1b\\"),
        ("OSC 10 query (BEL)", "\x1b]10;?\x07"),
        ("OSC 11 query (ST)", "\x1b]11;?\x1b\\"),
        ("OSC 11 reply", "\x1b]11;rgb:0a0a/0a0a/0a0a\x1b\\"),
        ("OSC 12 query", "\x1b]12;?\x07"),
        ("OSC 4 palette query", "\x1b]4;1;?\x07"),
        ("OSC 4 multi query", "\x1b]4;0;?;15;?\x07"),
        ("OSC 52 clipboard read", "\x1b]52;c;?\x07"),
        ("8-bit CSI CPR query", "\u{9b}6n"),
        ("8-bit OSC query", "\u{9d}11;?\u{9c}"),
    ] {
        assert_eq!(sanitize(&[&format!("a{sequence}b")]).0, "ab", "{name}");
    }
}

/// "keeps ..." (one TS test per row)
#[test]
fn keeps_everything_that_draws() {
    for (name, sequence) in [
        ("SGR", "\x1b[1;31m"),
        ("cursor move", "\x1b[12;40H"),
        ("alt screen", "\x1b[?1049h"),
        ("DECSTR", "\x1b[!p"),
        ("DECSCUSR", "\x1b[2 q"),
        ("restore cursor", "\x1b[u"),
        ("title", "\x1b]0;my title\x07"),
        ("hyperlink", "\x1b]8;;https://example.com\x1b\\"),
        ("palette set", "\x1b]4;1;rgb:ff/00/00\x07"),
        ("charset", "\x1b(B"),
        ("save cursor", "\x1b7"),
    ] {
        let text = format!("a{sequence}b");
        assert_eq!(sanitize(&[&text]).0, text, "{name}");
    }
}

/// "holds a sequence split across chunks until it completes"
#[test]
fn holds_a_split_sequence_until_it_completes() {
    let first = sanitize_terminal_replay_chunk("", "x\x1b]11;");
    assert_eq!(first, sanitized("x", "\x1b]11;"));
    assert_eq!(sanitize_terminal_replay_chunk(&first.pending_control_sequence, "?\x07y"), sanitized("y", ""));
}

/// "a lone trailing ESC is pending, not dropped"
#[test]
fn a_lone_trailing_esc_is_pending() {
    assert_eq!(sanitize(&["ab", "\x1b"]), ("ab".to_owned(), "\x1b".to_owned()));
    assert_eq!(sanitize(&["ab", "\x1b", "[1mc"]), ("ab\x1b[1mc".to_owned(), String::new()));
}
