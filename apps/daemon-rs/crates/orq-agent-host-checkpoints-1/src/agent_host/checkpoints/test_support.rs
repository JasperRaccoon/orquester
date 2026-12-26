//! Port of apps/daemon/src/agent-host/checkpoints/test-support.ts
//!
//! Test-only helpers: real temporary git repositories.
//!
//! The checkpoint service is almost entirely a conversation with `git`, so its tests talk to real repositories rather than to a mocked
//! process runner: a fake would only assert that we still pass the arguments we already wrote. Nothing here is imported by production code.
use rt::{Env, Result};

/// A temporary repository, removed by [`TempRepo::cleanup`].
#[derive(Clone, Debug)]
pub struct TempRepo {
    /// The directory [`TempRepo::cleanup`] removes: the work tree's and the fake home's parent.
    root: String,
    /// The work tree.
    pub dir: String,
    /// What the service is handed: PATH and HOME only. No identity: a capture must supply its own, and must not depend on the user's git
    /// config.
    pub git_env: Env,
}
impl TempRepo {
    /// Run git in the work tree with a full identity (the "user" acting). Its stdout.
    pub async fn git(&self, args: &[&str]) -> Result<String> {
        todo!()
    }
    /// Run git without taking the index lock, for read-only assertions.
    pub async fn git_read_only(&self, args: &[&str]) -> Result<String> {
        todo!()
    }
    /// Run git with a stdin body (`update-ref --stdin`).
    pub async fn git_stdin(&self, stdin: &str, args: &[&str]) -> Result<String> {
        todo!()
    }
    /// Write a file of the work tree, creating its directories.
    pub async fn write(&self, relative_path: &str, contents: &str) -> Result<()> {
        todo!()
    }
    /// Remove the repository and its home.
    pub async fn cleanup(&self) -> Result<()> {
        todo!()
    }
}

/// A new repository with `main` checked out and no commit.
pub async fn create_temp_repo() -> Result<TempRepo> {
    todo!()
}

/// Everything a capture must leave byte-identical.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserGitState {
    pub index_sha: String,
    pub head: String,
    pub branches: String,
    pub stashes: String,
    pub status: String,
    pub head_reflog: String,
}

/// The user's git state right now. Reads the index bytes FIRST: a later `git status` would refresh its stat cache and rewrite it for reasons
/// that have nothing to do with us.
pub async fn snapshot_user_git_state(repo: &TempRepo) -> Result<UserGitState> {
    todo!()
}

/// The paths a checkpoint ref's tree contains, sorted.
pub async fn tree_paths(repo: &TempRepo, r#ref: &str) -> Result<Vec<String>> {
    todo!()
}

/// The refs matching `pattern`, sorted.
pub async fn ref_names(repo: &TempRepo, pattern: &str) -> Result<Vec<String>> {
    todo!()
}
