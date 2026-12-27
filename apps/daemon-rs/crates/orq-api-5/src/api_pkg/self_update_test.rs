//! Port of packages/api/src/self-update.test.ts
use super::*;
use serde_json::json;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// parseSelfUpdateRun reads the updater's status record and keeps only valid fields
#[test]
fn reads_the_updaters_status_record_and_keeps_only_valid_fields() {
    let read = |record: Value| rt::json::to_value(&parse_self_update_run(&record).unwrap());
    assert_eq!(
        read(json!({ "state": "reverted", "from": SHA, "startedAt": "s", "finishedAt": "f", "exitCode": 3, "extra": 1 })),
        json!({ "state": "reverted", "from": SHA, "startedAt": "s", "finishedAt": "f", "exitCode": 3 })
    );
    assert_eq!(
        read(json!({ "state": "running", "from": "", "startedAt": "s", "exitCode": "3" })),
        json!({ "state": "running", "from": null, "startedAt": "s" })
    );
    let waiting = |state: &str| read(json!({ "state": state, "startedAt": "s", "waitingForBuild": true }));
    assert_eq!(waiting("running"), json!({ "state": "running", "from": null, "startedAt": "s", "waitingForBuild": true }));
    assert_eq!(waiting("failed"), json!({ "state": "failed", "from": null, "startedAt": "s" }));
}

/// parseSelfUpdateRun rejects what is not a run
#[test]
fn rejects_what_is_not_a_run() {
    for value in
        [json!(null), json!("running"), json!([]), json!({}), json!({ "state": "exploded", "startedAt": "s" }), json!({ "state": "running" })]
    {
        assert_eq!(parse_self_update_run(&value), None, "{value}");
    }
}
