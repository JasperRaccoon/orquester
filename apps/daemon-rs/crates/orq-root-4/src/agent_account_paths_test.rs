//! Port of apps/daemon/src/agent-account-paths.test.ts
use crate::agent_account_paths::{ACCOUNT_MARKER, AgentAccountError, assert_owned_account_home};
use rt::fs::{MkdirOptions, RmOptions, sync};
use rt::path::join;
use rt::testing::temp_dir;

async fn refused(root: &str, id: &str, home: &str) {
    let error = assert_owned_account_home(root, "claude", id, home).await.unwrap_err();
    assert!(error.is::<AgentAccountError>(), "{error}");
}

/// rejects a missing marker
#[rt::test]
async fn rejects_a_missing_marker() {
    let root = temp_dir("orq-acct-");
    let home = root.join("claude/id2/home");
    sync::mkdir(&home, MkdirOptions::RECURSIVE).unwrap();
    refused(&root, "id2", &home).await;
}

/// rejects a marker with the wrong id
#[rt::test]
async fn rejects_a_marker_with_the_wrong_id() {
    let root = temp_dir("orq-acct-");
    root.write(&format!("claude/id3/home/{ACCOUNT_MARKER}"), "somethingelse");
    refused(&root, "id3", &root.join("claude/id3/home")).await;
}

/// rejects a symlinked home that escapes the accounts dir
#[rt::test]
async fn rejects_a_symlinked_home_that_escapes() {
    let root = temp_dir("orq-acct-");
    let outside = temp_dir("orq-out-");
    outside.write(ACCOUNT_MARKER, "id4");
    let link = root.join("claude/id4/home");
    sync::mkdir(&root.join("claude/id4"), MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(&outside, &link).unwrap();
    refused(&root, "id4", &link).await;
    // Realpath containment alone cannot refuse an alias of the valid owned home.
    sync::rm(&link, RmOptions::default()).unwrap();
    sync::mkdir(&link, MkdirOptions::default()).unwrap();
    sync::write_file(&join(&[&link, ACCOUNT_MARKER]), "id4").unwrap();
    assert_owned_account_home(&root, "claude", "id4", &link).await.unwrap();
    let alias = outside.join("owned-home");
    sync::symlink(&link, &alias).unwrap();
    refused(&root, "id4", &alias).await;
}
