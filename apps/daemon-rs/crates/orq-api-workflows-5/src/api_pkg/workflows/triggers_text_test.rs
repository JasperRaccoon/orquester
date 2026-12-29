//! Port of packages/api/src/workflows/triggers-text.test.ts
use orq_api_workflows_2::api_pkg::workflows::types::WorkflowNodeType as T;
use orq_api_workflows_3::api_pkg::workflows::testing::test_node;
use serde_json::{Value, json};

use super::*;

/// repoDisplayName: reads owner/repo from any clone URL
#[test]
fn reads_owner_repo_from_any_clone_url() {
    for (url, name) in [
        ("https://github.com/a/b.git", "a/b"),
        ("https://github.com/a/b/", "a/b"),
        ("git@ssh.bitbucket.org:team/repo.git", "team/repo"),
        ("ssh://git@host:7999/proj/repo.git", "proj/repo"),
        ("https://git.example.com/scm/PROJ/repo.git", "PROJ/repo"),
        ("repo", "repo"),
    ] {
        assert_eq!(repo_display_name(url), name);
    }
}

/// names a repository as the git poller does: no user in the scp form, subgroups, browse suffixes
#[test]
fn names_a_repository_as_the_git_poller_does() {
    for (url, name) in [
        ("github.com:o/r.git", "o/r"),
        ("https://gitlab.com/group/sub/repo.git", "group/sub/repo"),
        ("git@gitlab.com:group/sub/repo.git", "group/sub/repo"),
        ("https://github.com/o/r/tree/main?tab=readme", "o/r"),
        ("ssh://me@git.example.com/srv/app/.git", "srv/app"),
        ("https://bb.example.com/ctx/projects/PRJ/repos/api/browse", "PRJ/api"),
        ("https://bb.example.com/users/ann/repos/api", "~ann/api"),
    ] {
        assert_eq!(repo_display_name(url), name);
    }
}

/// keeps the original case, a folder named scm on a cloud host, and a text that is no URL
#[test]
fn keeps_case_scm_folders_and_plain_text() {
    for (url, name) in [
        ("git@github.com:AppsStats/Apps-Stats.git", "AppsStats/Apps-Stats"),
        ("https://bb.corp.example/bitbucket/scm/PRJ/api.git", "PRJ/api"),
        ("https://bb.corp.example/projects/PRJ/repos/api.git/browse", "PRJ/api"),
        ("https://gitlab.com/scm/acme/app.git", "scm/acme/app"),
        ("ssh://git@altssh.gitlab.com:443/scm/acme/app.git", "scm/acme/app"),
        ("  not a url  ", "not a url"),
    ] {
        assert_eq!(repo_display_name(url), name);
    }
}

const NOW: &str = "2026-09-28T12:00:00.000Z";

/// Not in the TS suite: the time today, the weekday within six days, the date otherwise; an unknown zone falls back to the runtime's.
#[test]
fn formats_the_next_run_in_the_workflows_zone() {
    let now = Some(Date::parse(NOW));
    for (at, zone, text) in [
        ("2026-09-28T14:45:00Z", "Europe/Madrid", Some("16:45")),
        ("2026-09-28T00:05:00Z", "UTC", Some("00:05")),
        ("2026-09-28T23:30:00Z", "Europe/Madrid", Some("Tue 01:30")),
        ("2026-10-04T11:59:59Z", "UTC", Some("Sun 11:59")),
        ("2026-10-04T12:00:00Z", "UTC", Some("Oct 4 12:00")),
        ("2026-09-20T12:00:00Z", "UTC", Some("Sep 20 12:00")),
        ("2026-10-03", "America/New_York", Some("Fri 20:00")),
        ("soon", "UTC", None),
    ] {
        assert_eq!(format_next_run(at, Some(zone), now).as_deref(), text, "{at} {zone}");
    }
    let at = "2026-09-29T02:00:00Z";
    assert_eq!(format_next_run(at, Some("Mars/Olympus"), now), format_next_run(at, None, now));
}

/// Not in the TS suite: each trigger in words.
#[test]
fn a_trigger_in_words() {
    let project = json!({ "kind": "project" });
    let url = json!({ "kind": "url", "url": "https://github.com/o/r.git" });
    for (event, repo, name, text) in [
        (json!({ "kind": "push", "branches": [] }), &project, None, "Push to the default branch · this project"),
        (json!({ "kind": "push", "branches": ["a", "b*"] }), &project, Some(" p "), "Push to a, b* · p"),
        (json!({ "kind": "tag" }), &project, Some("  "), "New tag · this project"),
        (json!({ "kind": "tag", "pattern": " v* " }), &url, Some("p"), "New tag v* · o/r"),
        (json!({ "kind": "tag", "pattern": "  " }), &url, None, "New tag · o/r"),
        (json!({ "kind": "release", "includePrereleases": true }), &url, None, "Release (incl. pre-releases) · o/r"),
        (json!({ "kind": "release" , "includePrereleases": false }), &url, None, "Release · o/r"),
        (
            json!({ "kind": "pull_request", "actions": ["opened", "merged"], "baseBranches": ["main", "x"] }),
            &url,
            None,
            "PR opened, merged → main, x · o/r",
        ),
        (json!({ "kind": "pull_request", "actions": ["closed"], "baseBranches": [] }), &url, None, "PR closed · o/r"),
    ] {
        let node = test_node("g", T::TriggerGit, json!({ "event": event, "repo": repo }), Value::Null);
        let opts = TriggerSummaryOptions { project_name: name.map(str::to_owned), ..Default::default() };
        assert_eq!(trigger_summary_text(&node, &opts), text);
    }
    let daily = json!({ "preset": { "kind": "daily", "time": "02:00" }, "cron": "0 2 * * *" });
    let daily = test_node("s", T::TriggerSchedule, daily, Value::Null);
    let next = |at: &str| {
        let (next_run_at, time_zone) = (Some(at.to_owned()), Some("UTC".to_owned()));
        TriggerSummaryOptions { next_run_at, time_zone, now: Some(Date::parse(NOW)), ..Default::default() }
    };
    assert_eq!(trigger_summary_text(&daily, &next("2026-09-29T02:00:00Z")), "Daily at 02:00 · next Tue 02:00");
    assert_eq!(trigger_summary_text(&daily, &next("")), "Daily at 02:00");
    assert_eq!(trigger_summary_text(&test_node("m", T::TriggerManual, Value::Null, Value::Null), &next("")), "Run manually");
    assert_eq!(trigger_summary_text(&test_node("c", T::Code, Value::Null, Value::Null), &next("")), "");
}
