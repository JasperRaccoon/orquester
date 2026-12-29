//! Port of apps/daemon/src/devices/action-log.test.ts.
use super::*;

const NOW: &str = "2026-10-27T10:00:00.000Z";

/// the action log keeps the last N rows per lease, stamped, summaries on one short line
#[test]
fn the_log_keeps_the_last_rows_per_lease() {
    let now = rt::date::parse_ms(NOW).unwrap();
    let log = DeviceActionLog::new(DeviceActionLogOptions { now: Some(Rc::new(move || now)) });
    for i in 0..202 {
        let row = DeviceActionDraft::new(DeviceActor::Agent, DeviceActionKind::Tap, format!("Tap\n{i}"), true);
        log.append("l1", DeviceActionDraft { point: Some(DevicePoint { x: f64::from(i), y: f64::from(i) }), ..row });
    }
    let row = DeviceActionDraft::new(DeviceActor::User, DeviceActionKind::Type, "😀".repeat(250), false);
    log.append("l2", DeviceActionDraft { error: Some("nope".into()), ..row });
    let kept = log.list("l1");
    assert_eq!(kept.len(), 200);
    let ends = [&kept[0], &kept[199]].map(|row| (row.summary.as_str(), row.point.map(|point| point.x)));
    assert_eq!(ends, [("Tap 2", Some(2.0)), ("Tap 201", Some(201.0))]);
    assert_eq!(kept.iter().map(|row| &row.id).collect::<std::collections::HashSet<_>>().len(), 200);
    let rows = log.list("l2");
    let row = &rows[0];
    assert_eq!(row.lease_id, "l2");
    assert_eq!(row.at, NOW);
    assert_eq!(row.summary, format!("{}…", "😀".repeat(99)));
    log.forget("l1");
    assert_eq!(log.list("l1"), []);
    // A copy: callers cannot change the log.
    log.list("l2").pop();
    assert_eq!(log.list("l2").len(), 1);
}
