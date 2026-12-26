//! Port of apps/daemon/src/workflows/triggers/git-events.ts
//!
//! Automated workflows, git trigger event detection (spec §6.2), pure: one trigger's cursor + one poll's answer in, the cursor's next `seen`
//! map and the events to fire out. The poller (`git_poller.rs`) owns timers, persistence and the host; nothing here does I/O.
//!
//! `seen` shapes (all in the one string→string map the cursor schema allows):
//!   push     `refs/heads/<b>` → sha; `@default` → the default branch it was recorded for (branches: [])
//!   tag      `refs/tags/<t>`  → the tag's own object sha (a moved tag is ignored, not re-fired)
//!   release  `release:<id>`   → tag
//!   PR       `pr:<n>`         → `<state>:<headSha>[:<cycle>]` (cycle = times reopened, absent = 0);
//!                              `@high` → the highest PR number ever seen
//!
//! Dedup keys name the TRANSITION, not just the destination, so a legitimate return to an earlier state (a force-push rollback `B..A` after
//! `A..B`, a PR closed again after a reopen) is a new key:
//!   push `push:<ref>:<previousSha>..<sha>` (`..<sha>` for a new branch)
//!   PR   `pr:<n>:opened:<headSha>`, else `pr:<n>:<action>:<prevHeadSha>..<headSha>[#<cycle>]`
//! Keys written by older builds (`push:<ref>:<sha>`, `pr:<n>:<action>:<headSha>`) stay in the ring and simply never match again; the committed
//! `seen` map is what prevents a re-fire after a crash.
//!
//! TS gives each `detect_…` its `Extract<GitTriggerEvent, …>`; here each takes that variant's fields, as a `match` on the event binds them.
use indexmap::IndexMap;
use orq_api_5::api_pkg::{GitTriggerPayload, GitTriggerRepo};
use orq_config_3::config_pkg::workflows::{GitPullRequestAction, GitTriggerCursor, GitTriggerEvent};
use orq_providers_1::providers::types::{PullRequestInfo, ReleaseInfo};
use orq_root_3::workflows::git_remote::LsRemoteResult;

/// At most this many runs per trigger per poll; the rest are recorded as skipped (never a burst).
pub const MAX_FIRES_PER_POLL: usize = 10;
/// The fired-key dedup ring, per trigger.
const FIRED_RING_SIZE: usize = 1000;
/// PR states remembered per trigger (most recently changed kept).
const MAX_SEEN_PULL_REQUESTS: usize = 2000;

const DEFAULT_KEY: &str = "@default";
const HIGH_KEY: &str = "@high";

/// One event to fire.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedEvent {
    /// The dedup key (`push:<ref>:<prev>..<sha>`, `tag:<name>:<sha>`, `release:<id>`, `pr:<n>:<action>:<prev>..<headSha>`).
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

/// Equal shas, where one may be an abbreviation (Bitbucket Cloud lists 12 hex).
pub fn same_sha(a: &str, b: &str) -> bool {
    todo!()
}

/// A stable fingerprint of the event filter: a change re-baselines the trigger.
pub fn event_key_of(event: &GitTriggerEvent) -> String {
    todo!()
}

/// Push: one event per matching branch whose head moved since the last poll (several pushes in between are ONE event, `previousSha..sha`); a
/// new matching branch fires with no `previousSha`; a deleted branch is forgotten. `branches: []` watches the default branch; when it changes
/// the new branch is recorded silently. `None` when nothing can be decided (the default branch unknown).
pub fn detect_push(branches: &[String], cursor: SeenCursor<'_>, refs: &LsRemoteResult, default_branch: Option<&str>, repo: &RepoInfo) -> Option<Detection> {
    todo!()
}

/// Tag: one event per NEW matching tag (sorted as versions); moved and deleted tags fire nothing.
pub fn detect_tags(pattern: Option<&str>, cursor: SeenCursor<'_>, refs: &LsRemoteResult, repo: &RepoInfo) -> Detection {
    todo!()
}

/// Release (GitHub): one event per release not seen before: drafts never, pre-releases only when asked for. A release is judged when it first
/// becomes visible (a draft published, a pre-release promoted). `sha` is empty: the listing names the tag, not its commit.
pub fn detect_releases(include_prereleases: bool, cursor: SeenCursor<'_>, items: &[ReleaseInfo], repo: &RepoInfo) -> Detection {
    todo!()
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
    todo!()
}

/// Appends `keys` to the ring, newest last, keeping the newest `FIRED_RING_SIZE`.
pub fn push_fired(ring: &[String], keys: &[String]) -> Vec<String> {
    todo!()
}
