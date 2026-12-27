//! failover.test.ts drives the executor and is ported beside it (orq-workflows-agent-3). Here: the state it persists.
use super::*;
use serde_json::json;

/// A block's persisted state is only cast in TS: an odd field costs itself, unknown keys are kept, and a readable state is written back
/// as it was read.
#[test]
fn an_odd_persisted_field_costs_only_itself() {
    let candidate = json!({
        "chainIndex": 1, "agent": "claude", "model": "opus", "options": [{ "id": "effort", "value": "high" }], "accountId": "a1",
        "accountLabel": "one", "family": "claude", "cooldownAccount": "a1", "later": { "x": 1 },
    });
    assert_eq!(json::to_value(&json::from_ref::<AgentCandidate>(&candidate).unwrap()), candidate);
    let memory = json!({
        "tried": { "claude:a1": "2026-09-28T13:00:00.000Z" }, "unusable": ["codex:c1"], "badChains": [2], "extraSkips": [],
        "strikes": { "claude:a1": 2 }, "later": true,
    });
    assert_eq!(json::to_value(&json::from_ref::<FailoverMemory>(&memory).unwrap()), memory);

    let odd = json!({ "agent": "claude", "model": null, "options": [{ "id": "effort", "value": 3 }], "accountId": "a1", "accountLabel": 7 });
    let odd: AgentCandidate = json::from_value(odd).unwrap();
    assert_eq!((odd.agent.as_str(), odd.account_id.as_str(), odd.account_label), ("claude", "a1", None));
    assert_eq!(json::to_value(&odd.options), json!([{ "id": "effort", "value": 3 }]));

    let odd = json!({ "tried": { "claude:a1": 5, "claude:a2": "2026-09-28T13:00:00.000Z" }, "unusable": null, "strikes": { "claude:a1": 1.5, "claude:a2": 2 } });
    let odd: FailoverMemory = json::from_value(odd).unwrap();
    assert_eq!(odd.strikes.as_ref().unwrap()["claude:a2"], 2);
    // As in TS, a key whose instant does not read stays excluded.
    let now = Date::from_ms(date::parse_ms("2026-09-29T00:00:00.000Z").unwrap());
    assert_eq!(excluded_keys(&odd, now).iter().collect::<Vec<_>>(), ["claude:a1"]);
}
