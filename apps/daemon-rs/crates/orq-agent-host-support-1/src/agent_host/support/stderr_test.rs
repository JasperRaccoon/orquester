//! Port of apps/daemon/src/agent-host/support/stderr.test.ts
use super::*;

fn classify(line: &str) -> ClassifiedStderrLine {
    classify_stderr_line(line, &ClassifyOptions::default())
}
fn class(line: &str) -> StderrLineClass {
    classify(line).class
}
fn redact(value: &str) -> String {
    redact_stderr(value, RedactOptions::default())
}
fn redact_homes(value: &str, homes: &[&str]) -> String {
    let home_dirs: Vec<String> = homes.iter().map(|home| (*home).to_owned()).collect();
    redact_stderr(value, RedactOptions { home_dirs: &home_dirs, ..Default::default() })
}
fn texts(lines: Vec<ClassifiedStderrLine>) -> Vec<String> {
    lines.into_iter().map(|line| line.text).collect()
}

/// "stripAnsi removes colour, cursor and OSC sequences"
#[test]
fn strip_ansi_removes_colour_cursor_and_osc_sequences() {
    assert_eq!(classify("\u{1b}[31mred\u{1b}[0m").text, "red");
    assert_eq!(classify("\u{1b}[2K\u{1b}[1Gline").text, "line");
    assert_eq!(classify("\u{1b}]0;title\u{7}body").text, "body");
    assert_eq!(classify("plain").text, "plain");
}

/// "redaction collapses home paths, longest first"
#[test]
fn redaction_collapses_home_paths_longest_first() {
    let out = redact_homes("read /var/lib/orq/home/agent-accounts/x/home/creds", &["/var/lib/orq/home", "/var/lib/orq/home/agent-accounts/x/home"]);
    assert_eq!(out, "read ~/creds");
}

/// "redaction collapses a percent-encoded home too, in either hex case"
#[test]
fn redaction_collapses_a_percent_encoded_home_in_either_hex_case() {
    // Grok keys its session dirs by the URL-encoded cwd, and its task snapshots name files there.
    let out = redact_homes("tail /var/lib/orq/.grok/sessions/%2Fvar%2Flib%2Forq%2Fwork/a.log and %2fvar%2flib%2forq%2fwork", &["/var/lib/orq"]);
    assert_eq!(out, "tail ~/.grok/sessions/~%2Fwork/a.log and ~%2fwork");
    // A dir that encodes to itself adds no second pass, and regex characters in a home are literal.
    assert_eq!(redact_homes("x %2Fa.b%2Fc", &["/a.b"]), "x ~%2Fc");
    assert_eq!(redact_homes("x %2FaXb%2Fc", &["/a.b"]), "x %2FaXb%2Fc");
}

/// "redaction masks auth headers, bearer values and token shapes"
#[test]
fn redaction_masks_auth_headers_bearer_values_and_token_shapes() {
    assert_eq!(redact("Authorization: Bearer abc.def-ghi"), "Authorization: [redacted]");
    assert_eq!(redact("x-api-key=supersecretvalue"), "x-api-key=[redacted]");
    assert_eq!(
        redact(r#"{"authorization":"Digest name=\"u\", nonce=\"n\"","msg":"invalid api key"}"#),
        r#"{"authorization":[redacted],"msg":"invalid api key"}"#
    );
    assert_eq!(redact(r#"{\"x-api-key\": \"0123456789abcdef\"}"#), r#"{\"x-api-key\": [redacted]}"#);
    // No closing quote, or no string: the rest of the line goes.
    assert_eq!(redact(r#"{"authorization":"Basic dXNl"#), r#"{"authorization":[redacted]"#);
    assert_eq!(redact(r#"{"authorization":["Basic dXNl"]}"#), r#"{"authorization":[redacted]"#);
    assert_eq!(redact("used sk-abcdefghijklmnop and ghp_ABCDEFGHIJKLMNOPQR"), "used [redacted] and [redacted]");
    assert_eq!(redact("token xoxb-1234567890ab"), "token [redacted]");
    // A bare prefix in prose is not a credential and must survive.
    assert_eq!(redact("the sk- prefix"), "the sk- prefix");
}

/// Not in the TS file: the two masks its tests leave out.
#[test]
fn redaction_masks_pairing_urls_and_the_literals_the_host_injected() {
    assert_eq!(redact("open https://x.ai/a/pair#code=1 now"), "open [pairing-url] now");
    let literals = ["deadbeef".to_owned(), "deadbeef00".to_owned(), "short".to_owned()];
    assert_eq!(redact_stderr("a deadbeef00 b deadbeef c short", RedactOptions { literals: &literals, ..Default::default() }), "a [redacted] b [redacted] c short");
}

/// "classification: benign snippets and sub-ERROR levels drop"
#[test]
fn classification_benign_snippets_and_sub_error_levels_drop() {
    assert_eq!(class(""), StderrLineClass::Drop);
    assert_eq!(class("WARN state db missing rollout path for thread abc"), StderrLineClass::Drop);
    assert_eq!(class("2026-09-21 INFO started listener"), StderrLineClass::Drop);
    assert_eq!(class("DEBUG handshake ok"), StderrLineClass::Drop);
}

/// "classification: fatal snippets become errors, everything else a warning"
#[test]
fn classification_fatal_snippets_become_errors_everything_else_a_warning() {
    assert_eq!(class("codex: command not found"), StderrLineClass::Error);
    assert_eq!(class("Error: ENOENT no such file or directory"), StderrLineClass::Error);
    assert_eq!(class("You are not logged in"), StderrLineClass::Error);
    assert_eq!(class("something unusual happened"), StderrLineClass::Warning);
    // An ERROR level alongside a logger name is not downgraded.
    assert_eq!(class("2026-09-21 ERROR provider.stream reset"), StderrLineClass::Warning);
}

/// "classification: a leveled log line is never fatal, even when it names a fatal snippet"
#[test]
fn classification_a_leveled_log_line_is_never_fatal() {
    // Codex logs a tool failure it hands back to the model and keeps running the turn.
    let line = "2026-10-01T19:22:14.705304Z ERROR codex_core::tools::router: error=unable to locate image at `/tmp/x.png`: No such file or directory (os error 2)";
    assert_eq!(class(line), StderrLineClass::Warning);
    assert_eq!(class("WARN sandbox: permission denied"), StderrLineClass::Warning);
    assert_eq!(class("DEBUG probe: enoent"), StderrLineClass::Drop);
    // A FATAL/CRITICAL level is the child saying it is going down.
    assert_eq!(class("FATAL codex: not logged in"), StderrLineClass::Error);
}

/// "classification redacts before it classifies, so the text is always safe"
#[test]
fn classification_redacts_before_it_classifies() {
    let line = classify("\u{1b}[31mfatal error: key sk-abcdefghijklmnop\u{1b}[0m");
    assert_eq!(line.class, StderrLineClass::Error);
    assert_eq!(line.text, "fatal error: key [redacted]");
}

/// "capture splits lines with a remainder and flushes the tail"
#[test]
fn capture_splits_lines_with_a_remainder_and_flushes_the_tail() {
    let capture = StderrCapture::default();
    assert_eq!(texts(capture.push("one unusual\ntwo unu")), ["one unusual"]);
    assert_eq!(texts(capture.push("sual\n")), ["two unusual"]);
    assert!(capture.push("trailing").is_empty());
    assert_eq!(texts(capture.flush()), ["trailing"]);
    assert!(capture.flush().is_empty());
}

/// "capture decodes a multi-byte character split across chunks"
#[test]
fn capture_decodes_a_multi_byte_character_split_across_chunks() {
    let capture = StderrCapture::new(ClassifyOptions { home_dirs: vec!["/home/josé".to_owned()], ..Default::default() });
    let bytes = "odd /home/josé/creds\né".as_bytes();
    let split = bytes.iter().position(|byte| *byte == 0xa9).unwrap();
    assert!(capture.push(&bytes[..split]).is_empty());
    assert_eq!(texts(capture.push(&bytes[split..bytes.len() - 1])), ["odd ~/creds"]);
    // The stream ended inside a character.
    assert_eq!(texts(capture.flush()), ["\u{FFFD}"]);
}

/// "capture keeps a redacted, bounded tail"
#[test]
fn capture_keeps_a_redacted_bounded_tail() {
    let capture = StderrCapture::new(ClassifyOptions { home_dirs: vec!["/home/agent".to_owned()], ..Default::default() });
    capture.push("opening /home/agent/creds with sk-abcdefghijklmnop\n");
    assert_eq!(capture.excerpt(), "opening ~/creds with [redacted]\n");
    for i in 0..400 {
        capture.push(format!("padding line number {i}\n"));
    }
    let excerpt = capture.excerpt();
    assert!(excerpt.len() <= 4096, "tail stays inside its budget");
    assert!(excerpt.contains("padding line number 399"), "keeps the newest lines");
}

/// "capture tolerates a single line longer than the whole tail budget"
#[test]
fn capture_tolerates_a_line_longer_than_the_whole_tail_budget() {
    let capture = StderrCapture::default();
    capture.push(format!("{}\n", "x".repeat(5000)));
    let excerpt = capture.excerpt();
    assert!(excerpt.len() <= 4096 && excerpt.ends_with("x\n"));
}
