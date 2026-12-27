//! What the fixtures of `normalize.replay.test.ts` (orq-adapter-opencode-4) do not reach, each answer checked against state.ts in Node.
use super::*;

/// OpenCode keeps the last 30 000 UTF-16 units of a long output, so the window can open with half an emoji.
#[test]
fn a_window_that_opens_inside_an_emoji_repeats_nothing() {
    for (mark, window, chunk) in [
        // The mark holds the emoji whole where the window has its second half.
        ("$ run\n\u{1f600} built one\n", "...\n\n\u{fffd} built one\nbuilt two\n", "built two\n"),
        // The longest repeat does not follow an emoji; a shorter one does.
        ("a\u{1f600}a", "...\n\n\u{fffd}a\u{1f600}a!", "\u{1f600}a!"),
        ("\u{1f600}xyx", "...\n\n\u{fffd}xyxyx", "yx"),
        // A real U+FFFD in the output overlaps as any other character.
        ("lots of \u{fffd} bytes", "...\n\n\u{fffd} bytes more", " more"),
        // Nothing of the mark is left: new whole, its head marking the gap.
        ("one", "...\n\n\u{fffd} two", "...\n\n\u{fffd} two"),
    ] {
        assert_eq!(advance_output_mark(mark, window), AdvancedOutputMark { mark: window.to_owned(), chunk: chunk.to_owned() }, "{window:?}");
    }
}

/// A completion cut again: only what follows the stream's last 512 units is new, an emoji cut in two by them included.
#[test]
fn a_cut_final_output_goes_on_after_the_last_anchor() {
    let tail = format!("\u{1f600}{}", "x".repeat(511));
    let saved = "...output truncated...\n\nFull output saved to: /tmp/out\n\n";
    let remainder = |shown: &str, cut: &str| final_output_remainder(shown, &format!("{saved}{cut}"));
    let pointer = "\n\nFull output saved to: /tmp/out";
    assert_eq!(remainder(&format!("head {tail}"), &format!("{tail} and the end")), format!(" and the end{pointer}"));
    // Another character's second half before the same text is another place.
    let other = tail.replace('\u{1f600}', "\u{1f601}");
    assert_eq!(remainder(&format!("head {tail}"), &format!("{other} and the end")), pointer);
    // Too short to anchor on.
    assert_eq!(remainder("ok\n", "ok\nmore"), pointer);
}

#[test]
fn a_token_count_no_sum_can_hold_stops_nothing() {
    let tokens: OpenCodeTokens = serde_json::from_str(r#"{"input":1e300,"output":1e300,"reasoning":5,"cache":{"read":7}}"#).unwrap();
    assert_eq!(step_total_tokens(&tokens), i64::MAX);
    let mut usage = make_turn_token_usage_accumulator();
    assert!(accumulate_step_usage(&mut usage, &OpenCodeStepUsage { id: "a".into(), tokens }, Some(f64::NAN)));
    assert!(accumulate_step_usage(&mut usage, &OpenCodeStepUsage { id: "b".into(), tokens }, Some(0.5)));
    assert!(!accumulate_step_usage(&mut usage, &OpenCodeStepUsage { id: "b".into(), tokens }, Some(0.5)));
    assert_eq!((usage.input_tokens, usage.cached_input_tokens, usage.reasoning_tokens, usage.cost_usd), (i64::MAX, 14, 10, 0.5));
}
