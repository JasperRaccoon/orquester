//! Port of apps/daemon/src/agent-host/ingestion/text-boundary.test.ts
//! `split_buffered_text` (§5.6 "a flush never splits a code block").
use super::split_buffered_text;

/// a fence indented past a list marker still opens and closes
#[test]
fn a_fence_indented_past_a_list_marker_opens_and_closes() {
    let split = split_buffered_text("- item\n  ```\n  code\n  ```\nafter");
    assert!(!split.open_fence);
    assert!(split.ready.ends_with("  ```\n"));
}

/// a closing fence with an info string does not close the block
#[test]
fn a_closing_fence_with_an_info_string_does_not_close() {
    let split = split_buffered_text("```\ncode\n```ts\nmore\n");
    assert!(split.open_fence);
}

/// a tight list breaks on each item start, including the partial last line
#[test]
fn a_tight_list_breaks_on_each_item_start() {
    let split = split_buffered_text("intro\n- one\n- two");
    assert_eq!(split.ready, "intro\n- one\n");
    assert_eq!(split.rest, "- two");
}

/// a no-break space is paragraph content, not a blank line
#[test]
fn a_no_break_space_is_not_a_blank_line() {
    let split = split_buffered_text("one\n\u{a0}\ntwo\n");
    assert_eq!(split.ready, "");
    assert_eq!(split.rest, "one\n\u{a0}\ntwo\n");
}
