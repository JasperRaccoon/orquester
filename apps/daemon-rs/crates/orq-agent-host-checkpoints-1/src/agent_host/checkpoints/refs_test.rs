//! Port of apps/daemon/src/agent-host/checkpoints/refs.test.ts
use super::*;

/// a checkpoint ref is the thread's base64url namespace plus its turn
#[test]
fn a_ref_is_the_namespace_plus_its_turn() {
    assert_eq!(checkpoint_ref_for_thread_turn("thread-1", 7).unwrap(), "refs/orquester/checkpoints/dGhyZWFkLTE/turn/7");
}

/// the namespace stays inside git's safe ref alphabet for an awkward thread id
#[test]
fn the_namespace_stays_in_the_safe_alphabet() {
    let thread_id = "a b/../~^:?*[\\{@}.lock";
    let namespace = checkpoint_ref_namespace(thread_id).unwrap();
    let encoded = namespace.strip_prefix("refs/orquester/checkpoints/").unwrap();
    assert!(rt::re!("^[A-Za-z0-9_-]+$").test(encoded), "{encoded}");
    assert_eq!(base64::decode(encoded), thread_id.as_bytes());
}

/// an empty thread id or a bad turn count is refused rather than encoded (TS's 1.5 is not an `i64`; a count past the safe integers is the
/// other half of the same guard)
#[test]
fn an_empty_thread_or_bad_count_is_refused() {
    assert_eq!(checkpoint_ref_namespace("").unwrap_err().name(), "TypeError");
    assert_eq!(checkpoint_ref_for_thread_turn("t", -1).unwrap_err().name(), "TypeError");
    assert_eq!(checkpoint_ref_for_thread_turn("t", 9_007_199_254_740_992).unwrap_err().name(), "TypeError");
}

/// turn counts round-trip, and nothing else is read as a checkpoint
#[test]
fn turn_counts_round_trip_and_nothing_else_reads() {
    let read = |tail: &str| turn_count_from_checkpoint_ref("t", tail).unwrap();
    assert_eq!(read("refs/orquester/checkpoints/dA/turn/0"), Some(0));
    assert_eq!(read("refs/orquester/checkpoints/dA/turn/42"), Some(42));
    let namespace = "refs/orquester/checkpoints/dA";
    for tail in ["turn/007", "turn/-1", "turn/1/extra", "other/1"] {
        assert_eq!(read(&format!("{namespace}/{tail}")), None, "{tail}");
    }
    assert_eq!(read("refs/heads/main"), None);
    // Another thread's ref, even one whose encoding starts with ours.
    assert_eq!(read("refs/orquester/checkpoints/dDI/turn/1"), None);
}
