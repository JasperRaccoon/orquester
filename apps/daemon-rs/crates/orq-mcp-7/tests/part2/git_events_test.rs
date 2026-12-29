//! Port of apps/daemon/src/workflows/triggers/git-events.test.ts
use indexmap::IndexMap;
use orq_config_3::config_pkg::workflows::GitPullRequestAction;
use orq_mcp_7::workflows::triggers::git_events::*;
use orq_mcp_7::workflows::triggers::glob::{matches_any_glob, matches_glob};
use orq_providers_1::providers::types::{PullRequestInfo, PullRequestState, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;
use std::collections::HashSet;

const UPDATED_AT: &str = "2026-09-28T10:00:00.000Z";

fn repo() -> RepoInfo {
    RepoInfo { url: "https://github.com/o/r".into(), name: "o/r".into(), ..Default::default() }
}

fn first(seen: &IndexMap<String, String>) -> SeenCursor<'_> {
    SeenCursor { baselined: false, seen }
}

fn then(seen: &IndexMap<String, String>) -> SeenCursor<'_> {
    SeenCursor { baselined: true, seen }
}

fn pr(number: i64, state: PullRequestState, head_sha: &str) -> PullRequestInfo {
    PullRequestInfo {
        number,
        title: format!("PR {number}"),
        body: String::new(),
        url: format!("https://github.com/o/r/pull/{number}"),
        author: "dev".into(),
        head: format!("feature/{number}"),
        base: "main".into(),
        head_sha: head_sha.into(),
        state,
        updated_at: UPDATED_AT.into(),
    }
}

/// `[payload.pr.number, payload.pr.action]` of each event.
fn numbers(detection: &Detection) -> Vec<(i64, GitPullRequestAction)> {
    detection.events.iter().filter_map(|event| event.payload.pr.as_ref()).map(|pr| (pr.number, pr.action)).collect()
}

/// glob: anchored, `*` stops at `/`, `**` crosses it, `?` is one character
#[test]
fn glob_is_anchored() {
    let hostile = format!("{}b", "*a".repeat(60));
    let long = "a".repeat(1000);
    for (pattern, name, want) in [
        ("main", "main", true),
        ("main", "main/old", false),
        ("release/*", "release/1.0", true),
        ("release/*", "release/1.0/hotfix", false),
        ("release/*", "x/release/1.0", false),
        ("release/**", "release/1.0/hotfix", true),
        ("**", "any/thing", true),
        ("***", "any/thing", true),
        ("release/****/fix*", "release/1.0/hot/fix123", true),
        ("release/*?*", "release/1.0/hotfix", false),
        ("v*", "v1.2.0", true),
        ("v*", "release-v1", false),
        ("v?.?", "v1.2", true),
        ("v?.?", "v1.10", false),
        ("*-rc*", "v2-rc1", true),
        ("", "main", false),
        ("  ", "main", false),
        // A hostile pattern stays linear-ish (a DP, no regex backtracking).
        (&hostile, &long, false),
    ] {
        assert_eq!(matches_glob(pattern, name), want, "{pattern} {name}");
    }
    assert!(matches_any_glob(&["dev", "feature/*"], "feature/x"));
    assert!(!matches_any_glob::<&str>(&[], "main"));
}

/// sameSha compares an abbreviation (Bitbucket Cloud's 12 hex) as a prefix
#[test]
fn same_sha_takes_an_abbreviation() {
    let full = "0123456789abcdef0123456789abcdef01234567";
    assert!(same_sha(full, &full[..12]));
    assert!(same_sha(&full[..12].to_uppercase(), full));
    assert!(!same_sha(full, &format!("f{}", &full[1..])));
    assert!(!same_sha("abc", "abcdef"), "too short to be an abbreviation");
}

/// pushFired keeps the newest 1000
#[test]
fn push_fired_keeps_the_newest() {
    let texts = |texts: &[&str]| texts.iter().map(|&text| text.to_owned()).collect::<Vec<_>>();
    assert_eq!(push_fired(&[], &[]), texts(&[]));
    assert_eq!(push_fired(&texts(&["a"]), &texts(&["b"])), texts(&["a", "b"]));
    let ring = push_fired(&(0..999).map(|i| format!("k{i}")).collect::<Vec<_>>(), &texts(&["a", "b"]));
    assert_eq!(ring.len(), 1000);
    assert_eq!((ring[0].as_str(), ring[999].as_str()), ("k1", "b"));
}

/// pull requests: an old PR scrolling into the page is recorded silently; one opened and merged between polls yields both
#[test]
fn an_old_pull_request_is_silent_and_a_settled_new_one_yields_both() {
    use GitPullRequestAction::{Merged, Opened};
    let actions = [Opened, Merged];
    let none = IndexMap::new();
    let base = detect_pull_requests(&actions, None, first(&none), &[pr(10, PullRequestState::Open, &"a".repeat(40))], &repo());
    assert!(base.events.is_empty());
    let page = [pr(11, PullRequestState::Merged, &"b".repeat(40)), pr(3, PullRequestState::Merged, &"c".repeat(40))];
    let next = detect_pull_requests(&actions, None, then(&base.seen), &page, &repo());
    assert_eq!(numbers(&next), [(11, Opened), (11, Merged)]);
}

/// pull requests: a lower-numbered new PR walked after a higher one still opens (the mark is the page's base)
#[test]
fn a_lower_numbered_new_pull_request_still_opens() {
    use GitPullRequestAction::Opened;
    let none = IndexMap::new();
    let base = detect_pull_requests(&[Opened], None, first(&none), &[pr(10, PullRequestState::Open, &"a".repeat(40))], &repo());
    // Newest-updated first on the wire: #11 was updated after #12 was opened, so #12 is walked first.
    let page = [pr(11, PullRequestState::Open, &"b".repeat(40)), pr(12, PullRequestState::Open, &"c".repeat(40))];
    let next = detect_pull_requests(&[Opened], None, then(&base.seen), &page, &repo());
    assert_eq!(numbers(&next), [(12, Opened), (11, Opened)]);
}

/// pull requests: dedup keys name the transition — a force-push rollback and a second close after a reopen fire
#[test]
fn pull_request_keys_name_the_transition() {
    use GitPullRequestAction::{Closed, Updated};
    let actions = [Updated, Closed];
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let (a, b) = (a.as_str(), b.as_str());
    let of = |events: Vec<DetectedEvent>| events.into_iter().filter_map(|event| event.payload.pr).map(|pr| (pr.action, pr.head_sha)).collect::<Vec<_>>();
    let none = IndexMap::new();
    let mut seen = detect_pull_requests(&actions, None, first(&none), &[pr(5, PullRequestState::Open, a)], &repo()).seen;
    let mut fired = HashSet::new();
    let mut step = |state: PullRequestState, sha: &str| {
        let detection = detect_pull_requests(&actions, None, then(&seen), &[pr(5, state, sha)], &repo());
        seen = detection.seen;
        of(detection.events.into_iter().filter(|event| fired.insert(event.key.clone())).collect())
    };
    assert_eq!(step(PullRequestState::Open, b), [(Updated, b.to_owned())]);
    assert_eq!(step(PullRequestState::Open, a), [(Updated, a.to_owned())], "the rollback is an update too");
    assert_eq!(step(PullRequestState::Open, b), [(Updated, b.to_owned())], "the same move a second time");
    assert_eq!(step(PullRequestState::Open, a), [(Updated, a.to_owned())]);
    assert_eq!(step(PullRequestState::Closed, a), [(Closed, a.to_owned())]);
    assert_eq!(step(PullRequestState::Open, a), [], "a reopen is no configured action");
    assert_eq!(step(PullRequestState::Closed, a), [(Closed, a.to_owned())], "closed again after the reopen");
    // A value of an older build (with its count of reopens) still parses.
    let old = IndexMap::from([("pr:5".to_owned(), format!("open:{a}:1")), ("@high".to_owned(), "5".to_owned())]);
    let legacy = detect_pull_requests(&actions, None, then(&old), &[pr(5, PullRequestState::Open, b)], &repo());
    assert_eq!(of(legacy.events), [(Updated, b.to_owned())]);
}

/// push: a force-push rollback (A..B then B..A) is a new dedup key, not a repeat of the first push to A
#[test]
fn a_push_rollback_is_a_new_key() {
    let branches = ["main".to_owned()];
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let refs = |sha: &str| LsRemoteResult { heads: IndexMap::from([("main".to_owned(), sha.to_owned())]), ..Default::default() };
    let none = IndexMap::new();
    let base = detect_push(&branches, first(&none), &refs(&a), None, &repo()).unwrap();
    let to_b = detect_push(&branches, then(&base.seen), &refs(&b), None, &repo()).unwrap();
    let back = detect_push(&branches, then(&to_b.seen), &refs(&a), None, &repo()).unwrap();
    let shas = |detection: &Detection| {
        detection.events.iter().map(|event| (event.payload.previous_sha.clone(), event.payload.sha.clone())).collect::<Vec<_>>()
    };
    assert_eq!(shas(&to_b), [(Some(a.clone()), b.clone())]);
    assert_eq!(shas(&back), [(Some(b), a.clone())]);
    assert_ne!(to_b.events[0].key, back.events[0].key);
    // A pre-upgrade ring key for A never matches the rollback's key.
    assert_ne!(back.events[0].key, format!("push:refs/heads/main:{a}"));
}

/// push: a branch deleted and recreated at the same commit has a new dedup key each time
#[test]
fn a_recreated_branch_is_a_new_key() {
    let branches = ["*".to_owned()];
    let there = IndexMap::from([("x".to_owned(), "a".repeat(40))]);
    let refs = |heads: &IndexMap<String, String>| LsRemoteResult { heads: heads.clone(), ..Default::default() };
    let none = IndexMap::new();
    let mut seen = detect_push(&branches, first(&none), &refs(&none), None, &repo()).unwrap().seen;
    let mut keys = Vec::new();
    for heads in [&there, &none, &there] {
        let detection = detect_push(&branches, then(&seen), &refs(heads), None, &repo()).unwrap();
        seen = detection.seen;
        keys.extend(detection.events.into_iter().map(|event| event.key));
    }
    assert_eq!(keys.len(), 2);
    assert_ne!(keys[0], keys[1]);
}

/// releases: an old one a deletion brings back into the page is recorded silently; a promoted pre-release still fires
#[test]
fn an_old_release_is_silent_and_a_promoted_one_fires() {
    let release = |day: i64| ReleaseInfo {
        id: day.to_string(),
        name: format!("Release {day}"),
        tag: format!("v{day}"),
        body: String::new(),
        url: format!("https://github.com/o/r/releases/{day}"),
        prerelease: false,
        draft: false,
        published_at: Some(format!("2026-09-0{day}T10:00:00Z")),
    };
    let pre = |day: i64| ReleaseInfo { prerelease: true, ..release(day) };
    let none = IndexMap::new();
    let mut seen = detect_releases(false, first(&none), &[release(5), release(4), pre(3)], &repo()).seen;
    let mut step = |items: &[ReleaseInfo]| {
        let detection = detect_releases(false, then(&seen), items, &repo());
        seen = detection.seen;
        detection.events.into_iter().filter_map(|event| event.payload.release).map(|release| release.id).collect::<Vec<_>>()
    };
    assert_eq!(step(&[release(4), pre(3), release(2)]), Vec::<String>::new());
    assert_eq!(step(&[release(4), release(3), release(2)]), ["3"]);
    assert_eq!(step(&[release(6), release(4), release(3)]), ["6"]);
    // The cursor of an older build holds no publication date.
    let old = IndexMap::from([5, 4].map(|day| (format!("release:{day}"), format!("v{day}"))));
    let events = detect_releases(false, then(&old), &[release(6), release(4), release(2)], &repo()).events;
    assert_eq!(events.into_iter().map(|event| event.key).collect::<Vec<_>>(), ["release:6"]);
}
