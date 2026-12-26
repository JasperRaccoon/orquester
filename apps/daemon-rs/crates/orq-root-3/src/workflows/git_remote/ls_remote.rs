//! Port of apps/daemon/src/workflows/git-remote/ls-remote.ts
//!
//! `git ls-remote --symref` output, parsed (spec §6.2: branches and tags are polled with ls-remote: any provider, no REST quota).
use indexmap::IndexMap;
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

/// Parse `git ls-remote [--symref]` stdout. Lines are `<sha>\t<ref>` plus, with `--symref`, `ref: <target>\t<name>`. Only `HEAD`,
/// `refs/heads/*` and `refs/tags/*` are read (a GitHub remote also advertises `refs/pull/*`); a malformed line is skipped, never an
/// error. An annotated tag's `^{}` line may come before or after its own line.
pub fn parse_ls_remote(stdout: &str) -> LsRemoteResult {
    todo!("{}", stdout.len())
}
