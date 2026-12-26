//! The summary's wire shape where it is not the derived one.
use super::*;
use serde_json::json;

#[test]
fn the_latest_turns_usage_is_written_inside_latest_turn() {
    let read = json!({
        "latestTurn": { "turnId": "t1", "state": "completed", "startedAt": null, "completedAt": null },
        "usageLimit": null,
    });
    let mut summary: AgentHostThreadSummary = serde_json::from_value(read).unwrap();
    let without = json!({
        "latestTurn": { "turnId": "t1", "state": "completed", "startedAt": null, "completedAt": null },
        "pendingRequests": [],
        "usageLimit": null,
    });
    assert_eq!(serde_json::to_value(&summary).unwrap(), without);

    let usage: TurnTokenUsage = serde_json::from_value(json!({ "usageScope": "main_agent", "usageStatus": "complete", "hasSubagents": false, "inputTokens": 3 })).unwrap();
    let mut with = without;
    with["latestTurn"]["tokenUsage"] = serde_json::to_value(&usage).unwrap();
    summary.latest_turn_token_usage = Some(usage);
    assert_eq!(serde_json::to_value(&summary).unwrap(), with);
}
