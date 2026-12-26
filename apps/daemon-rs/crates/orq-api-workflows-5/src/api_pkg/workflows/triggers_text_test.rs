//! Port of packages/api/src/workflows/triggers-text.test.ts
use super::repo_display_name;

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
