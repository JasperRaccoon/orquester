//! Port of apps/daemon/src/ansi-activity.test.ts
use super::*;
use std::cell::RefCell;

/// "BellScanner counts BEL in ground state"
#[test]
fn counts_bel_in_ground_state() {
    let mut scanner = BellScanner::new();
    assert_eq!(scanner.feed("ready\x07"), 1);
    assert_eq!(scanner.feed("more\x07again\x07"), 2);
}

/// "BellScanner ignores OSC terminator BEL and counts a later ground BEL"
#[test]
fn ignores_the_osc_terminator_bel() {
    assert_eq!(BellScanner::new().feed("a\x1b]0;title\x07b\x07"), 1);
}

/// "BellScanner ignores OSC content terminated by ST and counts trailing ground BEL"
#[test]
fn ignores_osc_content_terminated_by_st() {
    assert_eq!(BellScanner::new().feed("\x1b]2;title\x1b\\\x07"), 1);
}

/// "BellScanner recognizes C1 ST after C1 string introducers"
#[test]
fn recognizes_c1_st_after_c1_introducers() {
    assert_eq!(BellScanner::new().feed("\u{9d}0;title\u{9c}\x07"), 1);
}

/// "BellScanner recovers after BEL terminates DCS, SOS, PM, and APC strings"
#[test]
fn recovers_after_bel_terminates_a_string() {
    for introducer in ["P", "X", "^", "_"] {
        let mut scanner = BellScanner::new();
        assert_eq!(scanner.feed(&format!("\x1b{introducer}hidden\x07")), 0, "{introducer}");
        assert_eq!(scanner.feed("\x07"), 1, "{introducer}");
    }
}

/// "BellScanner returns to ground after CSI final byte so the following BEL counts"
#[test]
fn returns_to_ground_after_a_csi_final_byte() {
    assert_eq!(BellScanner::new().feed("\x1b[31m\x07"), 1);
}

/// "BellScanner keeps escape and string state across chunk boundaries"
#[test]
fn keeps_state_across_chunks() {
    let mut scanner = BellScanner::new();
    assert_eq!(scanner.feed("\x1b]0;ti"), 0);
    assert_eq!(scanner.feed("tle\x07"), 0);
    assert_eq!(scanner.feed("\x07"), 1);

    let mut st_scanner = BellScanner::new();
    assert_eq!(st_scanner.feed("\x1bPpayload\x07\x1b"), 0);
    assert_eq!(st_scanner.feed("\\\x07"), 1);
}

/// "BellScanner reports the last OSC 0/2 title of each chunk"
#[test]
fn reports_the_last_title_of_each_chunk() {
    let mut scanner = BellScanner::new();
    scanner.feed("\x1b]0;first\x07 text \x1b]2;second\x1b\\");
    assert_eq!(scanner.chunk_title(), Some("second"));

    // A chunk with no title clears the per-chunk report.
    scanner.feed("plain output");
    assert_eq!(scanner.chunk_title(), None);

    // Non-title OSCs (here OSC 8, hyperlinks) are not titles.
    scanner.feed("\x1b]8;;https://example.com\x07");
    assert_eq!(scanner.chunk_title(), None);

    // An empty title is a title ("" is what a shell sets to clear it).
    scanner.feed("\x1b]2;\x07");
    assert_eq!(scanner.chunk_title(), Some(""));
}

/// "BellScanner reports a chunk-split title once, in the terminating chunk"
#[test]
fn reports_a_split_title_in_the_terminating_chunk() {
    let mut scanner = BellScanner::new();
    assert_eq!(scanner.feed("\x1b]0;split ti"), 0);
    assert_eq!(scanner.chunk_title(), None);
    assert_eq!(scanner.feed("tle\x07"), 0);
    assert_eq!(scanner.chunk_title(), Some("split title"));
}

/// "BellScanner counts OSC 9 / OSC 777 notifications as bells"
#[test]
fn counts_osc_notifications_as_bells() {
    let mut scanner = BellScanner::new();
    // The notification's own terminating BEL is consumed by the string state, so the sequence itself has to ring.
    assert_eq!(scanner.feed("\x1b]9;build finished\x07"), 1);
    assert_eq!(scanner.feed("\x1b]777;notify;title;body\x07"), 1);
    // ST-terminated is the same notification.
    assert_eq!(scanner.feed("\x1b]9;done\x1b\\"), 1);
    // Titles and other OSCs stay silent.
    assert_eq!(scanner.feed("\x1b]0;title\x07"), 0);
    assert_eq!(scanner.chunk_title(), Some("title"));
    assert_eq!(scanner.feed("\x1b]2;title\x1b\\"), 0);
    assert_eq!(scanner.feed("\x1b]8;;https://example.com\x07"), 0);
    // A notification split across chunks rings once, in the terminating chunk.
    assert_eq!(scanner.feed("\x1b]9;half"), 0);
    assert_eq!(scanner.feed(" done\x07"), 1);
}

/// A snapshot with its times in ms.
fn activity(state: SessionActivityState, attention: Option<SessionAttention>, last_output_at: Option<i64>, needs_attention_at: Option<i64>) -> SessionActivity {
    SessionActivity { state, attention, last_output_at: last_output_at.map(rt::date::iso), needs_attention_at: Some(needs_attention_at.map(rt::date::iso)) }
}
fn attention_at(tracker: &ActivityTracker) -> Option<String> {
    tracker.snapshot().needs_attention_at.flatten()
}
/// Trackers that log `<cause>:<state>/<attention>` for every change.
#[derive(Clone, Default)]
struct Changes(Rc<RefCell<Vec<String>>>);
impl Changes {
    fn tracker(&self) -> Rc<ActivityTracker> {
        let log = self.0.clone();
        ActivityTracker::new(Some(Rc::new(move |_, activity, cause| {
            let attention = activity.attention.map_or("null", SessionAttention::as_str);
            log.borrow_mut().push(format!("{}:{}/{attention}", cause.as_str(), activity.state.as_str()));
        })))
    }
}

use SessionActivityState::{Idle, Waiting, Working};
use SessionAttention::{Bell, Finished, NeedsInput};

/// "ActivityTracker: output → working, bell sets attention, input clears it"
#[rt::test]
async fn output_works_bell_sets_attention_input_clears_it() {
    let tracker = ActivityTracker::new(None);
    assert_eq!(tracker.snapshot(), activity(Idle, None, None, None));
    tracker.note_output("hello", Some(10));
    assert_eq!(tracker.snapshot(), activity(Working, None, Some(10), None));
    tracker.note_output("\x07", Some(20));
    assert_eq!(tracker.snapshot(), activity(Working, Some(Bell), Some(20), Some(20)));
    tracker.note_output("ordinary", Some(30));
    assert_eq!(tracker.snapshot(), activity(Working, Some(Bell), Some(30), Some(20)));
    tracker.note_input(Some(40));
    assert_eq!(tracker.snapshot(), activity(Working, None, Some(30), None));
    tracker.dispose();
}

/// "ActivityTracker: needsAttentionAt tracks structural attention too"
#[rt::test]
async fn needs_attention_at_tracks_structural_attention() {
    let tracker = ActivityTracker::new(None);
    tracker.apply_hook_event(HookEventClass::Waiting, Some(100));
    assert_eq!(tracker.snapshot().attention, Some(NeedsInput));
    assert_eq!(attention_at(&tracker), Some(rt::date::iso(100)));

    // A repeat of the same class must not re-stamp the timestamp.
    tracker.apply_hook_event(HookEventClass::Waiting, Some(200));
    assert_eq!(attention_at(&tracker), Some(rt::date::iso(100)));

    tracker.apply_hook_event(HookEventClass::Done, Some(300));
    assert_eq!(tracker.snapshot().attention, Some(Finished));
    assert_eq!(attention_at(&tracker), Some(rt::date::iso(300)));

    tracker.apply_hook_event(HookEventClass::Working, Some(400));
    assert_eq!(tracker.snapshot().attention, None);
    assert_eq!(attention_at(&tracker), None);
    tracker.dispose();
}

/// "ActivityTracker: output echoing local input is neither heartbeat nor bell"
#[rt::test]
async fn echoed_input_is_neither_heartbeat_nor_bell() {
    let changes = Changes::default();
    let tracker = changes.tracker();
    tracker.note_input(Some(1_000));
    // Well inside INPUT_ECHO_GRACE_MS (1500): the terminal echoing the keystroke, plus a readline beep.
    tracker.note_output("ls\x07", Some(1_200));
    assert_eq!(tracker.snapshot(), activity(Idle, None, Some(1_200), None));
    assert!(changes.0.borrow().is_empty());

    // Past the grace window the same bytes count for real.
    tracker.note_output("output\x07", Some(3_000));
    assert_eq!(tracker.snapshot(), activity(Working, Some(Bell), Some(3_000), Some(3_000)));
    tracker.dispose();
}

/// "ActivityTracker: typing during a live stream cannot make the session read idle"
#[rt::test(paused)]
async fn typing_during_a_live_stream_cannot_make_it_idle() {
    // The timers run, so a heartbeat that never rearms the idle timer is observable as the session actually falling to idle.
    let tracker = ActivityTracker::new(None);
    // Output every 200ms with a keystroke every 300ms: every chunk lands inside INPUT_ECHO_GRACE_MS of an input, but the session is streaming
    // real work and must keep its heartbeats (the echo window only blocks a wake-up).
    tracker.note_output("streaming", Some(0));
    assert_eq!(tracker.snapshot().state, Working);
    for t in (100..=10_000).step_by(100) {
        rt::time::advance(100).await;
        if t % 200 == 0 {
            tracker.note_output(&format!("chunk {t}"), Some(t));
        }
        if t % 300 == 0 {
            tracker.note_input(Some(t));
        }
        assert_eq!(tracker.snapshot().state, Working, "t={t}");
    }
    assert_eq!(tracker.snapshot().last_output_at, Some(rt::date::iso(10_000)));

    // The stream stops (the user keeps typing): now the session is allowed to go quiet, and typing alone must not resurrect it.
    rt::time::advance(IDLE_MS as u64 + 100).await;
    assert_eq!(tracker.snapshot().state, Idle);
    tracker.note_input(Some(13_150));
    tracker.note_output("echo", Some(13_200));
    assert_eq!(tracker.snapshot().state, Idle, "echo of a keystroke is not work");
    tracker.dispose();
}

/// "ActivityTracker: a bell 400ms after a keystroke still raises attention"
#[rt::test]
async fn a_bell_after_a_keystroke_still_raises_attention() {
    let tracker = ActivityTracker::new(None);
    // Only the terminal's own beep is simultaneous with the echo; an agent ringing to ask a question lands later.
    tracker.note_input(Some(1_000));
    tracker.note_output("\x07", Some(1_400));
    assert_eq!(tracker.snapshot().attention, Some(Bell));
    assert_eq!(attention_at(&tracker), Some(rt::date::iso(1_400)));
    tracker.dispose();
}

/// "ActivityTracker: exit raises finished attention"
#[rt::test]
async fn exit_raises_finished_attention() {
    let changes = Changes::default();
    let tracker = changes.tracker();
    tracker.note_output("working", Some(10));
    tracker.note_exit(Some(50));
    assert_eq!(tracker.snapshot(), activity(Idle, Some(Finished), Some(10), Some(50)));
    assert_eq!(*changes.0.borrow(), ["output:working/null", "exit:idle/finished"]);

    // An agent that already reported "done" via a hook is already at the same state: the exit must not re-stamp or re-emit.
    let hooked = changes.tracker();
    hooked.apply_hook_event(HookEventClass::Done, Some(100));
    hooked.note_exit(Some(200));
    assert_eq!(attention_at(&hooked), Some(rt::date::iso(100)));
    assert_eq!(changes.0.borrow()[2..], ["hook:idle/finished"]);
    tracker.dispose();
    hooked.dispose();
}

/// "ActivityTracker: a title streak makes only title changes count as heartbeats"
#[rt::test]
async fn a_title_streak_makes_only_title_changes_heartbeats() {
    let tracker = ActivityTracker::new(None);
    // Two title changes inside TITLE_STREAK_WINDOW_MS (3000): title-driven.
    tracker.note_output("\x1b]0;spin -\x07", Some(0));
    tracker.note_output("\x1b]0;spin \\\x07", Some(500));
    // Park the session at idle without waiting out the timer.
    tracker.apply_hook_event(HookEventClass::Done, Some(600));
    assert_eq!(tracker.snapshot().state, Idle);

    // Raw repaint bytes are no longer a heartbeat for a title-driven session.
    tracker.note_output("\x1b[2K\r frame ", Some(700));
    assert_eq!(tracker.snapshot().state, Idle);

    // A title CHANGE still is.
    tracker.note_output("\x1b]0;spin |\x07", Some(800));
    assert_eq!(tracker.snapshot().state, Working);
    tracker.dispose();
}

/// "ActivityTracker: a one-off retitle does not make a session title-driven"
#[rt::test]
async fn a_one_off_retitle_does_not_make_it_title_driven() {
    let tracker = ActivityTracker::new(None);
    // A single shell-prompt retitle (streak 1) leaves raw bytes as heartbeats...
    tracker.note_output("\x1b]0;~/project\x07", Some(0));
    tracker.apply_hook_event(HookEventClass::Done, Some(100));
    tracker.note_output("plain bytes", Some(200));
    assert_eq!(tracker.snapshot().state, Working);

    // ...and so does a streak whose last title change has aged out of the window.
    tracker.note_output("\x1b]0;a\x07", Some(300));
    tracker.note_output("\x1b]0;b\x07", Some(400)); // title-driven since t=300
    tracker.apply_hook_event(HookEventClass::Done, Some(500));
    tracker.note_output("plain bytes", Some(4_000)); // 3600ms later: streak expired
    assert_eq!(tracker.snapshot().state, Working);
    tracker.dispose();
}

/// "ActivityTracker: structural hooks outrank byte-stream heuristics"
#[rt::test]
async fn structural_hooks_outrank_byte_stream_heuristics() {
    let changes = Changes::default();
    let tracker = changes.tracker();
    tracker.note_output("hello", Some(10)); // idle -> working
    tracker.apply_hook_event(HookEventClass::Waiting, None); // -> waiting/needs-input
    tracker.note_output("repaint", Some(20)); // must stay waiting; emits nothing
    tracker.note_input(None); // -> working, attention cleared
    tracker.apply_hook_event(HookEventClass::Done, None); // -> idle/finished
    tracker.dispose();
    assert_eq!(*changes.0.borrow(), ["output:working/null", "hook:waiting/needs-input", "input:working/null", "hook:idle/finished"]);
}

/// "ActivityTracker: a bell never downgrades a structural attention"
#[rt::test]
async fn a_bell_never_downgrades_a_structural_attention() {
    let tracker = ActivityTracker::new(None);
    tracker.apply_hook_event(HookEventClass::Waiting, None); // waiting/needs-input
    tracker.note_output("\x07", Some(5)); // bell arrives at the prompt
    assert_eq!(tracker.snapshot().state, Waiting);
    assert_eq!(tracker.snapshot().attention, Some(NeedsInput)); // not the bell
    tracker.dispose();
}
