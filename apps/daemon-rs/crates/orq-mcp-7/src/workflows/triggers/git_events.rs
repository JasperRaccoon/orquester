//! Port of apps/daemon/src/workflows/triggers/git-events.ts
//!
//! Automated workflows, git trigger event detection, pure: one trigger's cursor + one poll's answer in, the cursor's next `seen`
//! map and the events to fire out. The poller (`git_poller.rs`) owns timers, persistence and the host; nothing here does I/O.
//!
//! `seen` shapes (all in the one string→string map the cursor schema allows):
//!   push     `refs/heads/<b>` → sha; `@default` → the default branch it was recorded for (branches: [])
//!   tag      `refs/tags/<t>`  → the tag's own object sha (a moved tag is ignored, not re-fired)
//!   release  `release:<id>`   → tag; `hidden:<id>` → tag, a draft or an unwanted pre-release;
//!                              `@published` → the newest publication date ever seen
//!   PR       `pr:<n>`         → `<state>:<headSha>` (older builds append `:<times reopened>`);
//!                              `@high` → the highest PR number ever seen
//!   push, PR `@moves`         → how many moves were detected (absent = 0); outlives a re-baseline
//!
//! Dedup keys name the TRANSITION and its number among the trigger's moves, so a legitimate return to an earlier state (a rollback `B..A`, then
//! `A..B` once more, a PR closed again after a reopen) is a new key, while the same answer judged again from the same cursor is the same key:
//!   push `push:<ref>:<previousSha>..<sha>@<move>` (`..<sha>` for a new branch)
//!   PR   `pr:<n>:opened:<headSha>`, else `pr:<n>:<action>:<prevHeadSha>..<headSha>@<move>`
//! Keys of another shape (older builds) stay in the ring and simply never match; the committed `seen` map is what prevents a re-fire after a
//! crash.
//!
//! TS gives each `detect_…` its `Extract<GitTriggerEvent, …>`; here each takes that variant's fields, as a `match` on the event binds them.
use super::glob::{matches_any_glob, matches_glob};
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{GitTriggerEventKind, GitTriggerPayload, GitTriggerPullRequest, GitTriggerRelease, GitTriggerRepo};
use orq_config_3::config_pkg::workflows::{GitPullRequestAction, GitTriggerCursor, GitTriggerEvent};
use orq_providers_1::providers::types::{PullRequestInfo, PullRequestState, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;
use rt::intl::{CollatorOptions, locale_compare_with};
use rt::{json, num, sort, str16};
use serde_json::json;
use std::borrow::Cow;
use std::cmp::Ordering;

/// At most this many runs per trigger per poll; the rest are recorded as skipped (never a burst).
pub const MAX_FIRES_PER_POLL: usize = 10;
/// The fired-key dedup ring, per trigger.
const FIRED_RING_SIZE: usize = 1000;
/// PR states remembered per trigger (most recently changed kept).
const MAX_SEEN_PULL_REQUESTS: usize = 2000;

const DEFAULT_KEY: &str = "@default";
const HIGH_KEY: &str = "@high";
const MOVES_KEY: &str = "@moves";
const PUBLISHED_KEY: &str = "@published";

/// One event to fire.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedEvent {
    /// The dedup key (`push:<ref>:<prev>..<sha>@<move>`, `tag:<name>:<sha>`, `release:<id>`, `pr:<n>:<action>:<prev>..<headSha>@<move>`).
    pub key: String,
    pub payload: GitTriggerPayload,
    pub text: String,
}

/// The cursor's next `seen`, and what to fire.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detection {
    pub seen: IndexMap<String, String>,
    pub events: Vec<DetectedEvent>,
}

/// The repository as the payloads name it: `{ url, name }`.
pub type RepoInfo = GitTriggerRepo;

/// What a detection reads of the trigger's cursor (TS `{ baselined, seen }`).
#[derive(Clone, Copy, Debug)]
pub struct SeenCursor<'a> {
    pub baselined: bool,
    pub seen: &'a IndexMap<String, String>,
}

impl<'a> From<&'a GitTriggerCursor> for SeenCursor<'a> {
    fn from(cursor: &'a GitTriggerCursor) -> Self {
        Self { baselined: cursor.baselined, seen: &cursor.seen }
    }
}

/// The number kept under `key`, 0 when there is none.
fn number_in(seen: &IndexMap<String, String>, key: &str) -> f64 {
    seen.get(key).map(|value| num::number(value)).filter(|value| value.is_finite()).unwrap_or(0.0)
}

/// What a re-baseline keeps of `seen`: the move count, or new moves would repeat keys of the ring.
pub fn rebaselined_seen(seen: &IndexMap<String, String>) -> IndexMap<String, String> {
    seen.get_key_value(MOVES_KEY).map(|(key, moves)| (key.clone(), moves.clone())).into_iter().collect()
}

fn short(sha: &str) -> Cow<'_, str> {
    str16::slice(sha, 0, 7)
}

fn version_compare(a: &str, b: &str) -> Ordering {
    locale_compare_with(a, b, "en", CollatorOptions { numeric: true, sensitivity: "base" }).then_with(|| str16::compare(a, b))
}

/// Equal shas, where one may be an abbreviation (Bitbucket Cloud lists 12 hex).
pub fn same_sha(a: &str, b: &str) -> bool {
    let (x, y) = (a.to_lowercase(), b.to_lowercase());
    if x == y {
        return true;
    }
    let n = str16::len(&x).min(str16::len(&y));
    n >= 7 && str16::slice(&x, 0, n as i64) == str16::slice(&y, 0, n as i64)
}

/// The texts trimmed, without the blank ones.
fn trimmed<S: AsRef<str>>(values: &[S]) -> impl Iterator<Item = &str> {
    values.iter().map(|value| str16::trim(value.as_ref())).filter(|value| !value.is_empty())
}

/// Trimmed, each once, sorted.
fn sorted<S: AsRef<str>>(values: &[S]) -> Vec<&str> {
    let mut values: Vec<&str> = trimmed(values).collect::<IndexSet<_>>().into_iter().collect();
    sort::sort(&mut values);
    values
}

/// A stable fingerprint of the event filter: a change re-baselines the trigger.
pub fn event_key_of(event: &GitTriggerEvent) -> String {
    json::stringify(&match event {
        GitTriggerEvent::Push { branches, .. } => json!({ "kind": "push", "branches": sorted(branches) }),
        GitTriggerEvent::Tag { pattern, .. } => json!({ "kind": "tag", "pattern": pattern.as_deref().map_or("", str16::trim) }),
        GitTriggerEvent::Release { include_prereleases, .. } => json!({ "kind": "release", "includePrereleases": include_prereleases }),
        GitTriggerEvent::PullRequest { actions, base_branches, .. } => {
            let actions: Vec<&str> = actions.iter().map(|action| action.as_str()).collect();
            json!({ "kind": "pull_request", "actions": sorted(&actions), "baseBranches": sorted(base_branches.as_deref().unwrap_or_default()) })
        }
        GitTriggerEvent::Other(event) => event.clone(),
    })
}

/// A payload with only what every event has.
fn payload(event: GitTriggerEventKind, repo: &RepoInfo, r#ref: String, sha: &str) -> GitTriggerPayload {
    let sha = sha.to_owned();
    GitTriggerPayload { event, repo: repo.clone(), r#ref, sha, ..Default::default() }
}

/// Push: one event per matching branch whose head moved since the last poll (several pushes in between are ONE event, `previousSha..sha`); a
/// new matching branch fires with no `previousSha`; a deleted branch is forgotten. `branches: []` watches the default branch; when it changes
/// the new branch is recorded silently. `None` when nothing can be decided (the default branch unknown).
pub fn detect_push(branches: &[String], cursor: SeenCursor<'_>, refs: &LsRemoteResult, default_branch: Option<&str>, repo: &RepoInfo) -> Option<Detection> {
    let patterns: Vec<&str> = trimmed(branches).collect();
    let mut seen = rebaselined_seen(cursor.seen);
    let mut moves = number_in(&seen, MOVES_KEY);
    let mut baselined = cursor.baselined;
    let mut names: Vec<&str>;
    if patterns.is_empty() {
        let default_branch = default_branch?;
        if cursor.seen.get(DEFAULT_KEY).is_none_or(|recorded| recorded != default_branch) {
            baselined = false;
        }
        seen.insert(DEFAULT_KEY.to_owned(), default_branch.to_owned());
        names = if refs.heads.contains_key(default_branch) { vec![default_branch] } else { vec![] };
    } else {
        names = refs.heads.keys().map(String::as_str).filter(|name| matches_any_glob(&patterns, name)).collect();
    }
    sort::sort(&mut names);
    let mut events = Vec::new();
    for branch in names {
        let Some(sha) = refs.heads.get(branch) else { continue };
        let r#ref = format!("refs/heads/{branch}");
        let previous = cursor.seen.get(&r#ref);
        seen.insert(r#ref.clone(), sha.clone());
        if !baselined || previous == Some(sha) {
            continue;
        }
        moves += 1.0;
        events.push(DetectedEvent {
            key: format!("push:{ref}:{}..{sha}@{}", previous.map_or("", String::as_str), num::to_string(moves)),
            payload: GitTriggerPayload {
                previous_sha: previous.cloned(),
                branch: Some(branch.to_owned()),
                ..payload(GitTriggerEventKind::Push, repo, r#ref, sha)
            },
            text: format!("Push to {branch} ({})", short(sha)),
        });
    }
    if moves > 0.0 {
        seen.insert(MOVES_KEY.to_owned(), num::to_string(moves));
    }
    Some(Detection { seen, events })
}

/// Tag: one event per NEW matching tag (sorted as versions); moved and deleted tags fire nothing.
pub fn detect_tags(pattern: Option<&str>, cursor: SeenCursor<'_>, refs: &LsRemoteResult, repo: &RepoInfo) -> Detection {
    let pattern = pattern.map_or("", str16::trim);
    let mut seen = IndexMap::new();
    let mut fresh = Vec::new();
    for (name, tag) in &refs.tags {
        if !pattern.is_empty() && !matches_glob(pattern, name) {
            continue;
        }
        let r#ref = format!("refs/tags/{name}");
        if cursor.baselined && !cursor.seen.contains_key(&r#ref) {
            fresh.push((name, &tag.commit));
        }
        seen.insert(r#ref, tag.sha.clone());
    }
    sort::sort_by(&mut fresh, |(a, _), (b, _)| version_compare(a, b));
    let event = |(name, commit): (&String, &String)| DetectedEvent {
        key: format!("tag:{name}:{commit}"),
        payload: GitTriggerPayload { tag: Some(name.clone()), ..payload(GitTriggerEventKind::Tag, repo, format!("refs/tags/{name}"), commit) },
        text: format!("Tag {name}"),
    };
    Detection { seen, events: fresh.into_iter().map(event).collect() }
}

/// Release (GitHub): one event per release not seen before: drafts never, pre-releases only when asked for. A release is judged when it first
/// becomes visible (a draft published, a pre-release promoted). An unseen one published before the newest ever seen is an old one that a
/// deletion brought back into the page: recorded silently. `sha` is empty: the listing names the tag, not its commit.
pub fn detect_releases(include_prereleases: bool, cursor: SeenCursor<'_>, items: &[ReleaseInfo], repo: &RepoInfo) -> Detection {
    let mut seen = IndexMap::new();
    let mut events = Vec::new();
    // A cursor of an older build has no date: the seen releases still in the page give it.
    let newest = cursor.seen.get(PUBLISHED_KEY).map(String::as_str).unwrap_or_else(|| {
        let known = items.iter().filter(|release| cursor.seen.contains_key(&format!("release:{}", release.id)));
        known.filter_map(|release| release.published_at.as_deref()).max().unwrap_or_default()
    });
    let mut published = newest;
    // The page is newest first; fire oldest first.
    for release in items.iter().rev() {
        let key = format!("release:{}", release.id);
        let hidden_key = format!("hidden:{}", release.id);
        let published_at = release.published_at.as_deref();
        published = published.max(published_at.unwrap_or_default());
        if release.draft || (release.prerelease && !include_prereleases) {
            seen.insert(hidden_key, release.tag.clone());
            continue;
        }
        seen.insert(key.clone(), release.tag.clone());
        if !cursor.baselined || cursor.seen.contains_key(&key) {
            continue;
        }
        if !cursor.seen.contains_key(&hidden_key) && published_at.is_some_and(|at| at < newest) {
            continue;
        }
        let ReleaseInfo { id, name, tag, body, url, prerelease, .. } = release.clone();
        events.push(DetectedEvent {
            key,
            text: format!("Release {}", if name.is_empty() { &tag } else { &name }),
            payload: GitTriggerPayload {
                tag: Some(tag.clone()),
                release: Some(GitTriggerRelease { id, name, tag: tag.clone(), body, url, prerelease, extra: Default::default() }),
                ..payload(GitTriggerEventKind::Release, repo, format!("refs/tags/{tag}"), "")
            },
        });
    }
    if !published.is_empty() {
        seen.insert(PUBLISHED_KEY.to_owned(), published.to_owned());
    }
    Detection { seen, events }
}

fn one_line(text: &str, max: usize) -> String {
    let flat = rt::re!(r"\s+", "g").replace(text, " ");
    let flat = str16::trim(&flat);
    if str16::len(flat) > max { format!("{}…", str16::slice(flat, 0, max as i64 - 1)) } else { flat.to_owned() }
}

/// Pull requests: `opened` = a PR number above the highest ever seen; `updated` = an open PR's head sha changed; `merged` / `closed` = an open
/// PR's state moved. A PR opened and settled between two polls yields both. An unseen PR at or below the high-water mark is an old one that
/// scrolled into the page: recorded silently. The `base_branches` globs filter on the target branch.
pub fn detect_pull_requests(
    actions: &[GitPullRequestAction],
    base_branches: Option<&[String]>,
    cursor: SeenCursor<'_>,
    items: &[PullRequestInfo],
    repo: &RepoInfo,
) -> Detection {
    use GitPullRequestAction as Action;
    let mut seen = cursor.seen.clone();
    let base_high = number_in(&seen, HIGH_KEY);
    let mut moves = number_in(&seen, MOVES_KEY);
    // "Opened" is judged against the mark as it stood BEFORE this page: raising it while walking would hide a lower-numbered new PR
    // walked after a higher-numbered one.
    let mut high = base_high;
    let bases: Vec<&str> = trimmed(base_branches.unwrap_or_default()).collect();
    let mut events = Vec::new();
    // Newest-updated first on the wire; walk oldest first so events come in the order they happened.
    for pr in items.iter().rev() {
        let (number, state, head_sha) = (pr.number, pr.state, &pr.head_sha);
        let key = format!("pr:{number}");
        let mut found: Vec<Action> = Vec::new();
        let mut prev_sha = "";
        // Taken out and inserted again below, so that the map's order is least-recently-changed first (eviction below).
        let previous = seen.shift_remove(&key);
        if let Some(previous) = &previous {
            let mut parts = previous.split(':');
            let was_open = parts.next() == Some("open");
            prev_sha = parts.next().unwrap_or("");
            if cursor.baselined && was_open {
                match state {
                    PullRequestState::Open if !same_sha(prev_sha, head_sha) => found.push(Action::Updated),
                    PullRequestState::Open => {}
                    PullRequestState::Merged => found.push(Action::Merged),
                    PullRequestState::Closed => found.push(Action::Closed),
                }
            }
        } else if cursor.baselined && number as f64 > base_high {
            found.push(Action::Opened);
            match state {
                PullRequestState::Open => {}
                PullRequestState::Merged => found.push(Action::Merged),
                PullRequestState::Closed => found.push(Action::Closed),
            }
        }
        seen.insert(key, format!("{state}:{head_sha}"));
        high = high.max(number as f64);
        if !bases.is_empty() && !matches_any_glob(&bases, &pr.base) {
            continue;
        }
        for action in found.into_iter().filter(|action| actions.contains(action)) {
            let key = if action == Action::Opened {
                format!("pr:{number}:opened:{head_sha}")
            } else {
                moves += 1.0;
                format!("pr:{number}:{action}:{prev_sha}..{head_sha}@{}", num::to_string(moves))
            };
            events.push(DetectedEvent {
                key,
                payload: GitTriggerPayload {
                    branch: Some(pr.head.clone()),
                    pr: Some(GitTriggerPullRequest {
                        number,
                        title: pr.title.clone(),
                        body: pr.body.clone(),
                        url: pr.url.clone(),
                        author: pr.author.clone(),
                        head: pr.head.clone(),
                        base: pr.base.clone(),
                        action,
                        head_sha: head_sha.clone(),
                        extra: Default::default(),
                    }),
                    ..payload(GitTriggerEventKind::PullRequest, repo, format!("refs/heads/{}", pr.head), head_sha)
                },
                text: format!("PR #{number} {action} · {}", one_line(&pr.title, 80)),
            });
        }
    }
    seen.insert(HIGH_KEY.to_owned(), num::to_string(high));
    if moves > 0.0 {
        seen.insert(MOVES_KEY.to_owned(), num::to_string(moves));
    }
    let known = seen.keys().filter(|key| key.starts_with("pr:")).count();
    let mut evicted = known.saturating_sub(MAX_SEEN_PULL_REQUESTS);
    seen.retain(|key, _| {
        let evict = evicted > 0 && key.starts_with("pr:");
        evicted -= usize::from(evict);
        !evict
    });
    Detection { seen, events }
}

/// Appends `keys` to the ring, newest last, keeping the newest `FIRED_RING_SIZE`.
pub fn push_fired(ring: &[String], keys: &[String]) -> Vec<String> {
    let dropped = (ring.len() + keys.len()).saturating_sub(FIRED_RING_SIZE);
    ring.iter().chain(keys).skip(dropped).cloned().collect()
}
