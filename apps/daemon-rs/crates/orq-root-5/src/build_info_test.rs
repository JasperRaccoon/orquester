//! Port of apps/daemon/src/build-info.test.ts
use super::*;
use rt::fs::MkdirOptions;
use rt::json::stringify;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn commit(letter: &str) -> String {
    letter.repeat(40)
}

fn repo() -> TempDir {
    let root = temp_dir("orq-build-info-");
    root.write("package.json", stringify(&json!({ "name": "orquester", "version": "1.2.3" })));
    root
}

fn mkdir(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).expect("a directory");
}

fn info(version: Option<&str>, commit: Option<String>) -> BuildInfo {
    BuildInfo { version: version.map(Into::into), commit }
}

/// "finds the workspace root above a nested directory"
#[test]
fn finds_the_workspace_root_above_a_nested_directory() {
    let root = repo();
    let nested = root.join("apps/daemon/src");
    mkdir(&nested);
    root.write("apps/daemon/package.json", stringify(&json!({ "name": "@orquester/daemon" })));
    assert_eq!(find_repo_root(&nested).as_deref(), Some(root.path()));
    assert_eq!(find_repo_root(&rt::os::tmpdir()), None);
}

/// "reads the commit from a branch, packed refs, a detached HEAD and a linked worktree"
#[test]
fn reads_the_commit_from_a_branch_packed_refs_a_detached_head_and_a_worktree() {
    let root = repo();
    mkdir(&root.join(".git/refs/heads"));
    root.write(".git/HEAD", "ref: refs/heads/main\n");
    root.write(".git/refs/heads/main", format!("{}\n", commit("a")));
    assert_eq!(read_git_commit(&root), Some(commit("a")));

    sync::unlink(&root.join(".git/refs/heads/main")).expect("the loose ref");
    root.write(".git/packed-refs", format!("# pack-refs with: peeled fully-peeled sorted\n{} refs/heads/main\n", commit("b")));
    assert_eq!(read_git_commit(&root), Some(commit("b")));

    root.write(".git/HEAD", format!("{}\n", commit("c")));
    assert_eq!(read_git_commit(&root), Some(commit("c")));

    // A worktree: `.git` is a file naming its git dir, whose branches live in the common dir.
    let tree = root.join("wt");
    let worktree_git = root.join(".git/worktrees/wt");
    mkdir(&tree);
    mkdir(&worktree_git);
    root.write("wt/.git", format!("gitdir: {worktree_git}\n"));
    root.write(".git/worktrees/wt/HEAD", "ref: refs/heads/main\n");
    root.write(".git/worktrees/wt/commondir", "../..\n");
    assert_eq!(read_git_commit(&tree), Some(commit("b")));

    root.write(".git/HEAD", "ref: refs/heads/gone\n");
    assert_eq!(read_git_commit(&root), None);

    root.write("outside", format!("{}\n", commit("a")));
    root.write(".git/HEAD", "ref: refs/../../outside\n");
    assert_eq!(read_git_commit(&root), None, "a ref that leads out of the git dir is not read");
}

/// "falls back to the deploy stamp when there is no .git, and to null without either"
#[test]
fn falls_back_to_the_deploy_stamp_without_git_and_to_none_without_either() {
    let root = repo();
    let read = || read_build_info(Some(&root));
    assert_eq!(read(), info(Some("1.2.3"), None));
    root.write(VERSION_STAMP_FILE, stringify(&json!({ "commit": commit("a"), "version": "1.2.3", "deployedAt": "2026-10-22T00:00:00Z" })));
    assert_eq!(read(), info(Some("1.2.3"), Some(commit("a"))));
    root.write(VERSION_STAMP_FILE, stringify(&json!({ "commit": "not-a-sha" })));
    assert_eq!(read(), info(Some("1.2.3"), None));
    root.write(VERSION_STAMP_FILE, "{broken");
    assert_eq!(read(), info(Some("1.2.3"), None));
    assert_eq!(read_build_info(None), info(None, None));

    // Git, when present, wins over a stale stamp.
    root.write(VERSION_STAMP_FILE, stringify(&json!({ "commit": commit("a") })));
    mkdir(&root.join(".git"));
    root.write(".git/HEAD", format!("{}\n", commit("b")));
    assert_eq!(read(), info(Some("1.2.3"), Some(commit("b"))));
}
