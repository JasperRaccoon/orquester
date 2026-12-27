//! Not in the TS suite: any expiry a broker may answer is tracked, however far away.
use super::*;

#[rt::test]
async fn an_expiry_out_of_range_reads_as_long_gone_or_far_away() {
    let tracker = BoxTokenTracker::new(Rc::new(|| 1_800_000_000_000));
    assert_eq!(tracker.ms_until_stale("t1"), None);
    tracker.note("t1", Some(i64::MIN));
    assert!(tracker.stale("t1"));
    assert!(tracker.remaining_ms("t1").unwrap() < 0);
    tracker.note("t1", Some(i64::MAX));
    assert!(!tracker.stale("t1"));
    tracker.note("t1", None);
    assert_eq!(tracker.remaining_ms("t1"), None);
}
