//! `remote_url` / `current_branch`: the project-side reads the git trigger (repo kind "project") resolves its repository from.
use super::git_test::{init, run};
use super::*;
use rt::fs::{MkdirOptions, realpath};
use rt::testing::temp_dir;

/// remoteUrl reads origin (or a named remote) and strips its credentials
#[rt::test]
async fn remote_url_strips_credentials() {
    let dir = init().await;
    let service = GitService::new();
    let remote = |name: Option<&'static str>| {
        let (service, dir) = (service.clone(), dir.path().to_owned());
        async move { service.remote_url(&dir, name).await.unwrap() }
    };
    assert_eq!(remote(None).await, None);
    for (name, url) in [
        ("origin", "git@github.com:octo-org/hello-world.git"),
        ("upstream", "https://x-access-token:ghp_secret@github.com/up/hello-world.git"),
        ("tokenuser", "https://ghp_secret@github.com/up/hello-world.git"),
    ] {
        run(&dir, &["remote", "add", name, url]).await;
    }
    assert_eq!(remote(None).await.as_deref(), Some("git@github.com:octo-org/hello-world.git"));
    assert_eq!(remote(Some("upstream")).await.as_deref(), Some("https://github.com/up/hello-world.git"));
    assert_eq!(remote(Some("tokenuser")).await.as_deref(), Some("https://github.com/up/hello-world.git"));
    assert_eq!(remote(Some("missing")).await, None);
    assert_eq!(remote(Some("--help")).await, None);
}

/// remoteUrl is null outside a repo
#[rt::test]
async fn nothing_outside_a_repo() {
    let dir = temp_dir("orq-git-remote-none-");
    assert_eq!(GitService::new().remote_url(&dir, None).await.unwrap(), None);
    assert_eq!(GitService::new().current_branch(&dir).await.unwrap(), None);
}

/// currentBranch names the branch, even unborn; null when detached
#[rt::test]
async fn current_branch() {
    let dir = init().await;
    let service = GitService::new();
    assert_eq!(service.current_branch(&dir).await.unwrap().as_deref(), Some("main"));
    run(&dir, &["-c", "user.name=t", "-c", "user.email=t@t.invalid", "commit", "-q", "--allow-empty", "-m", "x"]).await;
    run(&dir, &["checkout", "-q", "-b", "feature/x"]).await;
    assert_eq!(service.current_branch(&dir).await.unwrap().as_deref(), Some("feature/x"));
    run(&dir, &["checkout", "-q", "--detach"]).await;
    assert_eq!(service.current_branch(&dir).await.unwrap(), None);
}

/// topLevel names the work tree's top directory, also from a folder below it; null outside a repo
#[rt::test]
async fn top_level() {
    let dir = init().await;
    let service = GitService::new();
    let below = dir.join("sub/folder");
    rt::fs::mkdir(&below, MkdirOptions::RECURSIVE).await.unwrap();
    let real = realpath(&dir).await.unwrap();
    for cwd in [dir.path(), &below] {
        let top = service.top_level(cwd).await.unwrap().unwrap();
        assert_eq!(realpath(&top).await.unwrap(), real, "git searches upward");
    }
    assert_eq!(service.top_level(&temp_dir("orq-git-toplevel-none-")).await.unwrap(), None);
}
