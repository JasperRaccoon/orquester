//! Port of apps/daemon/src/mcp/usage-view.test.ts
use super::{UsageViewOptions, UsageWindowView, usage_view};
use orq_api_5::api_pkg::{AgentAccount, UsageResponse};
use rt::date;
use serde_json::json;

fn windows(windows: &[UsageWindowView]) -> Vec<(&str, i64, Option<&str>)> {
    windows.iter().map(|w| (w.id.as_str(), w.percent_used, w.resets_at.as_deref())).collect()
}

/// "usageView preserves scoped percentages, reset instants, freshness and account auth state"
#[test]
fn usage_view_preserves_percentages_resets_freshness_and_auth_state() {
    let res: UsageResponse = serde_json::from_value(json!({ "agents": [
        {
            "id": "claude", "available": true, "stale": false, "plan": "Max 20x", "session": { "percent": 7 }, "weekly": { "percent": 2 }, "asOf": "2026-09-22T11:37:00.000Z",
            "accounts": [{
                "id": "acc-1", "label": "jasperclaude", "available": true, "stale": false, "plan": "Max 20x",
                "session": { "percent": 7, "resetsAt": "2026-09-22T16:44:00.000Z" }, "weekly": { "percent": 2, "resetsAt": "2026-09-24T21:14:00.000Z" },
                "scopedWindows": [{ "label": "Fable", "percent": 3, "resetsAt": "2026-09-24T21:14:00.000Z" }], "asOf": "2026-09-22T11:37:00.000Z"
            }],
            "system": { "id": "system", "label": "System", "available": true, "stale": true, "session": null, "weekly": null },
            "aggregate": { "strategy": "worst-account", "accountCount": 1, "staleAccountCount": 0 }
        },
        {
            "id": "grok", "available": true, "stale": false, "session": null, "weekly": { "percent": 0, "resetsAt": "2026-09-26T13:35:00.000Z" }, "plan": "SuperGrok",
            "asOf": "2026-09-22T11:59:00.000Z"
        }
    ] }))
    .unwrap();
    let accounts: Vec<AgentAccount> = serde_json::from_value(json!([
        { "id": "acc-1", "agent": "claude", "label": "jasperclaude", "email": "j@x.io", "plan": "max", "needsReauth": true, "createdAt": "", "importedAt": "" }
    ]))
    .unwrap();
    let now = date::parse_ms("2026-09-22T12:00:00.000Z").unwrap();
    let v = usage_view(&res, &accounts, now, UsageViewOptions::default());
    let (claude, grok) = (&v.agents[0], &v.agents[1]);
    assert_eq!((claude.age_minutes, claude.plan.as_deref()), (Some(23), Some("Max 20x")));
    let acc = &claude.accounts[0];
    assert_eq!((acc.label.as_str(), acc.needs_reauth, acc.email.as_deref()), ("jasperclaude", Some(true), Some("j@x.io")));
    assert_eq!(
        windows(&acc.windows),
        [
            ("session", 7, Some("2026-09-22T16:44:00.000Z")),
            ("weekly", 2, Some("2026-09-24T21:14:00.000Z")),
            ("scoped:Fable", 3, Some("2026-09-24T21:14:00.000Z")),
        ]
    );
    assert_eq!(rt::json::to_value(&claude.system), json!({ "id": "system", "label": "System", "available": true, "stale": true, "windows": [] }));
    assert_eq!(rt::json::to_value(&claude.aggregate), json!({ "strategy": "worst-account", "accountCount": 1, "staleAccountCount": 0 }));
    assert_eq!(claude.windows, None);
    assert_eq!(grok.accounts, []);
    assert_eq!(windows(grok.windows.as_deref().unwrap()), [("weekly", 0, Some("2026-09-26T13:35:00.000Z"))]);
}
