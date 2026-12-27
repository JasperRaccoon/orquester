//! Port of apps/daemon/src/usage-scoped.test.ts
use orq_api_5::api_pkg::{AgentUsage, ScopedUsageWindow, UsageAccount, UsageWindow};
use orq_root_4::usage_parse::{ClaudeCreds, parse_claude_usage};
use orq_root_4::usage_sources::{ClaudeSourceOptions, create_claude_source};
use orq_root_7::daemon_index::aggregate_worst_account_usage;
use rt::fetch::{Response, fetch_fn, override_fetch};
use rt::testing::temp_dir;
use rt::{date, env};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

const PAST: &str = "2026-08-16T23:59:00Z";
const FUTURE: &str = "2026-08-17T03:00:00Z";
fn now() -> i64 {
    date::parse_ms("2026-08-17T00:00:00Z").unwrap()
}

fn window(percent: f64, resets_at: &str) -> UsageWindow {
    UsageWindow { percent, resets_at: Some(resets_at.to_owned()), ..Default::default() }
}
fn scoped(label: &str, percent: f64, resets_at: &str) -> ScopedUsageWindow {
    ScopedUsageWindow { window: window(percent, resets_at), label: label.to_owned() }
}
fn weekly_percent(usage: &AgentUsage) -> Option<f64> {
    usage.weekly.as_ref().map(|weekly| weekly.percent)
}
/// The label and percent of each scoped window; `None` when the reading has no list.
fn labels(windows: &Option<Vec<ScopedUsageWindow>>) -> Option<Vec<(&str, f64)>> {
    windows.as_ref().map(|windows| windows.iter().map(|w| (w.label.as_str(), w.window.percent)).collect())
}

/// parseClaudeUsage surfaces a model-scoped weekly limit alongside the legacy windows
#[test]
fn a_model_scoped_weekly_limit_is_surfaced_alongside_the_legacy_windows() {
    // The live on-host response shape (2026-08): legacy five_hour/seven_day fields present AND a limits[] array; the model-scoped weekly
    // cap exists ONLY as a limits[] entry, so it must be read even when the legacy fields win the session/weekly slots.
    let live_body = json!({
        "five_hour": { "utilization": 0, "resets_at": null },
        "seven_day": { "utilization": 96, "resets_at": FUTURE },
        "limits": [
            { "kind": "session", "percent": 0, "resets_at": null },
            { "kind": "weekly_all", "percent": 96, "resets_at": FUTURE },
            {
                "kind": "weekly_scoped",
                "percent": 100,
                "resets_at": FUTURE,
                "scope": { "model": { "id": null, "display_name": "Fable" }, "surface": null }
            }
        ]
    });
    let usage = parse_claude_usage(&live_body, &ClaudeCreds::default(), now());
    assert_eq!(weekly_percent(&usage), Some(96.0));
    assert_eq!(labels(&usage.scoped_windows), Some(vec![("Fable", 100.0)]));
    assert_eq!(usage.scoped_windows.unwrap()[0].window.resets_at.as_deref(), Some(FUTURE));
}

/// parseClaudeUsage drops scoped windows that are unlabeled, expired, or garbage
#[test]
fn unlabeled_expired_and_garbage_scoped_windows_are_dropped() {
    let body = json!({
        "seven_day": { "utilization": 10, "resets_at": FUTURE },
        "limits": [
            // no model display name: nothing to label the bar with
            { "kind": "weekly_scoped", "percent": 40, "resets_at": FUTURE, "scope": { "model": { "display_name": "" } } },
            { "kind": "weekly_scoped", "percent": 40, "resets_at": FUTURE, "scope": {} },
            // already reset: not a current reading
            { "kind": "weekly_scoped", "percent": 90, "resets_at": PAST, "scope": { "model": { "display_name": "Fable" } } },
            // the >101 leak-bug value: dropped like the main windows
            { "kind": "weekly_scoped", "percent": 400, "resets_at": FUTURE, "scope": { "model": { "display_name": "Opus" } } }
        ]
    });
    let usage = parse_claude_usage(&body, &ClaudeCreds::default(), now());
    assert_eq!(weekly_percent(&usage), Some(10.0));
    assert_eq!(usage.scoped_windows, None);
}

/// parseClaudeUsage keeps scoped windows in the limits[]-only shape too
#[test]
fn scoped_windows_are_kept_in_the_limits_only_shape_too() {
    let body = json!({
        "limits": [
            { "kind": "weekly_all", "percent": 49, "resets_at": FUTURE },
            { "kind": "weekly_scoped", "percent": 72, "resets_at": FUTURE, "scope": { "model": { "display_name": "Fable" } } }
        ]
    });
    let usage = parse_claude_usage(&body, &ClaudeCreds::default(), now());
    assert_eq!(weekly_percent(&usage), Some(49.0));
    assert_eq!(labels(&usage.scoped_windows), Some(vec![("Fable", 72.0)]));
}

/// aggregateWorstAccountUsage carries scoped windows on account rows and the system row
#[test]
fn the_aggregate_carries_scoped_windows_on_account_rows_and_the_system_row() {
    let accounts = vec![UsageAccount {
        id: "a1".into(),
        label: Some("one".into()),
        available: true,
        weekly: Some(window(96.0, FUTURE)),
        scoped_windows: Some(vec![scoped("Fable", 100.0, FUTURE)]),
        ..Default::default()
    }];
    let base = AgentUsage {
        id: "claude".into(),
        available: true,
        weekly: Some(window(10.0, FUTURE)),
        // The expired one must not survive onto the system row.
        scoped_windows: Some(vec![scoped("Fable", 55.0, FUTURE), scoped("Opus", 80.0, PAST)]),
        ..Default::default()
    };
    let head = aggregate_worst_account_usage("claude", Some(&base), accounts, now());
    assert_eq!(labels(&head.accounts.unwrap()[0].scoped_windows), Some(vec![("Fable", 100.0)]));
    assert_eq!(head.system.unwrap().scoped_windows, Some(vec![scoped("Fable", 55.0, FUTURE)]));
}

/// stale last-known reading drops scoped windows whose reset has passed
#[rt::test]
async fn a_stale_last_known_reading_drops_scoped_windows_whose_reset_has_passed() {
    const HOUR: i64 = 3_600_000;
    // This thread's view only: nothing to put back.
    env::delete("CLAUDE_CONFIG_DIR");
    let (claude_home, userhome) = (temp_dir("orq-usage-scoped-"), temp_dir("orq-usage-scoped-home-"));
    // Token expires 90m after the first (successful) fetch.
    let creds = json!({ "claudeAiOauth": { "accessToken": "tok", "expiresAt": now() + 90 * 60_000, "subscriptionType": "max" } });
    claude_home.write(".credentials.json", creds.to_string());

    let (clock, fetches) = (Rc::new(Cell::new(now())), Rc::new(Cell::new(0)));
    let count = fetches.clone();
    let _fetch = override_fetch(fetch_fn(move |_, _| {
        count.set(count.get() + 1);
        let body = json!({
            "seven_day": { "utilization": 96, "resets_at": date::iso(now() + 4 * HOUR) },
            "limits": [{
                "kind": "weekly_scoped",
                "percent": 100,
                // The Fable window resets 1h after the fetch.
                "resets_at": date::iso(now() + HOUR),
                "scope": { "model": { "display_name": "Fable" } }
            }]
        });
        let response = Response::from_json(&body, 200);
        async move { response }
    }));
    let at = clock.clone();
    let source = create_claude_source(ClaudeSourceOptions {
        userhome: userhome.path().into(),
        claude_home: Some(claude_home.path().into()),
        now: Rc::new(move || at.get()),
        logger: None,
        state: None,
    });

    let fresh = source.read().await.unwrap().unwrap();
    assert_eq!(fetches.get(), 1);
    assert_eq!(labels(&fresh.scoped_windows), Some(vec![("Fable", 100.0)]));

    // 2h later: token expired (no refetch) and the Fable window has reset, so the served last-known reading must not keep claiming Fable
    // is at 100%.
    clock.set(now() + 2 * HOUR);
    let served = source.read().await.unwrap().unwrap();
    assert_eq!(fetches.get(), 1, "expired token must not refetch");
    assert!(served.stale);
    assert_eq!(weekly_percent(&served), Some(96.0), "still inside its window: kept");
    assert_eq!(served.scoped_windows, None, "the Fable window reset: a dead reading");
}
