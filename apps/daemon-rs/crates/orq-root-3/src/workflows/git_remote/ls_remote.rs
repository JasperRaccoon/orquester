//! Port of apps/daemon/src/workflows/git-remote/ls-remote.ts
//!
//! `git ls-remote --symref` output, parsed (spec §6.2: branches and tags are polled with ls-remote: any provider, no REST quota).
use super::clone_ref::is_full_sha;
use indexmap::IndexMap;
use rt::str16;
use serde::{Deserialize, Serialize};

/// One tag of [`LsRemoteResult::tags`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsRemoteTag {
    /// The tag's own object: for an annotated tag the tag object, else the commit.
    pub sha: String,
    /// The commit it resolves to: the peeled `^{}` sha for an annotated tag, else `sha`.
    pub commit: String,
}

/// A remote's branches and tags as `git ls-remote` reports them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LsRemoteResult {
    /// Branch name (without `refs/heads/`) → the commit it points at.
    pub heads: IndexMap<String, String>,
    /// Tag name (without `refs/tags/`) → what it names.
    pub tags: IndexMap<String, LsRemoteTag>,
    /// The branch the remote's HEAD names (`ref: refs/heads/<b>\tHEAD`), when it was asked for.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_branch: Option<String>,
}

/// `Object.fromEntries`: names that spell an array index come first, by number.
fn from_entries<T>(mut entries: IndexMap<String, T>) -> IndexMap<String, T> {
    let index = |name: &str| name.parse::<u32>().ok().filter(|n| *n < u32::MAX && n.to_string() == name);
    entries.sort_by(|a, _, b, _| match (index(a), index(b)) {
        (Some(a), Some(b)) => a.cmp(&b),
        (a, b) => b.is_some().cmp(&a.is_some()),
    });
    entries
}

/// Parse `git ls-remote [--symref]` stdout. Lines are `<sha>\t<ref>` plus, with `--symref`, `ref: <target>\t<name>`. Only `HEAD`,
/// `refs/heads/*` and `refs/tags/*` are read (a GitHub remote also advertises `refs/pull/*`); a malformed line is skipped, never an
/// error. An annotated tag's `^{}` line may come before or after its own line.
pub fn parse_ls_remote(stdout: &str) -> LsRemoteResult {
    let mut heads = IndexMap::new();
    let mut tag_objects: IndexMap<String, String> = IndexMap::new();
    let mut peeled: IndexMap<String, String> = IndexMap::new();
    let mut default_branch = None;

    for raw_line in stdout.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let Some((left, r#ref)) = line.split_once('\t') else { continue };
        let (left, r#ref) = (str16::trim(left), str16::trim(r#ref));
        if let Some(target) = left.strip_prefix("ref: ") {
            let branch = str16::trim(target).strip_prefix("refs/heads/").filter(|branch| !branch.is_empty());
            if let (true, Some(branch)) = (r#ref == "HEAD", branch) {
                default_branch = Some(branch.to_owned());
            }
            continue;
        }
        if !is_full_sha(left) {
            continue;
        }
        let sha = left.to_lowercase();
        if let Some(name) = r#ref.strip_prefix("refs/heads/") {
            if !name.is_empty() {
                heads.insert(name.to_owned(), sha);
            }
        } else if let Some(rest) = r#ref.strip_prefix("refs/tags/") {
            if let Some(name) = rest.strip_suffix("^{}") {
                if !name.is_empty() {
                    peeled.insert(name.to_owned(), sha);
                }
            } else if !rest.is_empty() {
                tag_objects.insert(rest.to_owned(), sha);
            }
        }
    }

    let tags = tag_objects
        .into_iter()
        .map(|(name, sha)| {
            let commit = peeled.get(&name).unwrap_or(&sha).clone();
            (name, LsRemoteTag { sha, commit })
        })
        .collect();
    LsRemoteResult { heads: from_entries(heads), tags: from_entries(tags), default_branch }
}

#[cfg(test)]
#[path = "ls_remote_test.rs"]
mod ls_remote_test;
