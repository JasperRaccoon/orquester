//! Port of packages/api/src/forge-links.test.ts
use super::{
    ForgeLink, ForgeLinkLabelContext, GitHubLinkTarget, GitHubPreviewTarget, forge_link_description, forge_link_label, github_preview_key,
    github_preview_target, parse_change_request_link, parse_forge_link, parse_git_hub_link,
};
use serde_json::{Value, json};

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

/// Only the fields a case asserts; `forge`, `owner`, `repo` and `url` are checked separately. `null` for no link.
fn target(href: &str) -> Value {
    parse_git_hub_link(href).map_or(Value::Null, |link| rt::json::to_value(&link.target))
}

fn label_in(href: &str, current_repo_key: Option<&str>) -> String {
    let link = parse_forge_link(href).expect(href);
    forge_link_label(&link, Some(&ForgeLinkLabelContext { current_repo_key: current_repo_key.map(str::to_owned) }))
}

fn label(href: &str) -> String {
    label_in(href, None)
}

const OWN: Option<&str> = Some("github.com/acme/app");

fn preview(href: &str) -> Value {
    rt::json::to_value(&github_preview_target(&parse_forge_link(href).expect(href)))
}

/// reads pull requests, their tabs and their comment anchors
#[test]
fn reads_pull_requests_their_tabs_and_their_comment_anchors() {
    assert_eq!(target("https://github.com/acme/app/pull/123"), json!({ "kind": "pull", "number": 123 }));
    assert_eq!(target("https://github.com/acme/app/pull/123/"), json!({ "kind": "pull", "number": 123 }));
    assert_eq!(target("https://github.com/acme/app/pull/123/files"), json!({ "kind": "pull", "number": 123, "tab": "files" }));
    assert_eq!(target("https://github.com/acme/app/pull/123/changes"), json!({ "kind": "pull", "number": 123, "tab": "files" }));
    assert_eq!(target("https://github.com/acme/app/pull/123/commits"), json!({ "kind": "pull", "number": 123, "tab": "commits" }));
    assert_eq!(target("https://github.com/acme/app/pull/123/checks"), json!({ "kind": "pull", "number": 123, "tab": "checks" }));
    assert_eq!(target("https://github.com/acme/app/pull/123/files#diff-abc"), json!({ "kind": "pull", "number": 123, "tab": "files" }));
    assert_eq!(target("https://github.com/acme/app/pull/123#discussion_r1500"), json!({ "kind": "pull", "number": 123, "comment": true }));
    assert_eq!(target("https://github.com/acme/app/pull/123#issuecomment-99"), json!({ "kind": "pull", "number": 123, "comment": true }));
    assert_eq!(
        target("https://github.com/acme/app/pull/123#pullrequestreview-7"),
        json!({ "kind": "pull", "number": 123, "comment": true })
    );
    assert_eq!(target("https://github.com/acme/app/pull/123?w=1"), json!({ "kind": "pull", "number": 123 }));
    assert_eq!(target("http://www.github.com/acme/app/pull/5"), json!({ "kind": "pull", "number": 5 }));
}

/// reads a commit inside a pull request as that commit
#[test]
fn reads_a_commit_inside_a_pull_request_as_that_commit() {
    assert_eq!(
        target(&format!("https://github.com/acme/app/pull/12/commits/{SHA}")),
        json!({ "kind": "commit", "sha": SHA, "pullNumber": 12 })
    );
    assert_eq!(
        target("https://github.com/acme/app/pull/12/commits/ABCDEF1"),
        json!({ "kind": "commit", "sha": "abcdef1", "pullNumber": 12 })
    );
    assert_eq!(target("https://github.com/acme/app/pull/12/commits/nothex!"), Value::Null);
}

/// reads issues and discussions
#[test]
fn reads_issues_and_discussions() {
    assert_eq!(target("https://github.com/acme/app/issues/9"), json!({ "kind": "issue", "number": 9 }));
    assert_eq!(target("https://github.com/acme/app/issues/9#issuecomment-1"), json!({ "kind": "issue", "number": 9, "comment": true }));
    assert_eq!(target("https://github.com/acme/app/discussions/41"), json!({ "kind": "discussion", "number": 41 }));
    assert_eq!(
        target("https://github.com/acme/app/discussions/41#discussioncomment-3"),
        json!({ "kind": "discussion", "number": 41, "comment": true })
    );
    assert_eq!(target("https://github.com/acme/app/issues"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/issues/new"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/issues/0"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/issues/012"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/issues/99999999999"), Value::Null);
}

/// reads commits by short or full SHA
#[test]
fn reads_commits_by_short_or_full_sha() {
    assert_eq!(target(&format!("https://github.com/acme/app/commit/{SHA}")), json!({ "kind": "commit", "sha": SHA }));
    assert_eq!(target("https://github.com/acme/app/commit/abc1234"), json!({ "kind": "commit", "sha": "abc1234" }));
    assert_eq!(target("https://github.com/acme/app/commit/abc12"), Value::Null);
    assert_eq!(target(&format!("https://github.com/acme/app/commit/{SHA}0")), Value::Null);
    assert_eq!(target(&format!("https://github.com/acme/app/commit/{SHA}.patch")), Value::Null);
}

/// reads repos, with or without .git
#[test]
fn reads_repos_with_or_without_git() {
    let repo = parse_git_hub_link("https://github.com/Acme/My.App").unwrap();
    assert_eq!(repo.target, GitHubLinkTarget::Repo);
    assert_eq!(repo.owner, "Acme");
    assert_eq!(repo.repo, "My.App");
    assert_eq!(parse_git_hub_link("https://github.com/acme/app.git").unwrap().repo, "app");
    assert_eq!(target("https://github.com/acme/app/"), json!({ "kind": "repo" }));
}

/// reads blobs with line ranges and trees
#[test]
fn reads_blobs_with_line_ranges_and_trees() {
    assert_eq!(
        target("https://github.com/acme/app/blob/main/src/index.ts"),
        json!({ "kind": "blob", "ref": "main", "path": "src/index.ts" })
    );
    assert_eq!(
        target("https://github.com/acme/app/blob/main/src/index.ts#L10"),
        json!({ "kind": "blob", "ref": "main", "path": "src/index.ts", "lines": { "start": 10 } })
    );
    assert_eq!(
        target("https://github.com/acme/app/blob/v1.2/src/a.ts#L10-L20"),
        json!({ "kind": "blob", "ref": "v1.2", "path": "src/a.ts", "lines": { "start": 10, "end": 20 } })
    );
    assert_eq!(
        target(&format!("https://github.com/acme/app/blob/{SHA}/a.ts#L5C3-L9C1")),
        json!({ "kind": "blob", "ref": SHA, "path": "a.ts", "lines": { "start": 5, "end": 9 } })
    );
    // A reversed range reads in order; a range on one line is that line.
    assert_eq!(target("https://github.com/acme/app/blob/main/a.ts#L20-L10")["lines"], json!({ "start": 10, "end": 20 }));
    assert_eq!(target("https://github.com/acme/app/blob/main/a.ts#L7-L7")["lines"], json!({ "start": 7 }));
    // An anchor that is not a line range is ignored.
    assert_eq!(
        target("https://github.com/acme/app/blob/main/README.md#install"),
        json!({ "kind": "blob", "ref": "main", "path": "README.md" })
    );
    assert_eq!(
        target("https://github.com/acme/app/blob/main/docs/My%20File.md"),
        json!({ "kind": "blob", "ref": "main", "path": "docs/My File.md" })
    );
    assert_eq!(
        target("https://github.com/acme/app/tree/main/packages/ui"),
        json!({ "kind": "tree", "ref": "main", "path": "packages/ui" })
    );
    assert_eq!(target("https://github.com/acme/app/tree/dev"), json!({ "kind": "tree", "ref": "dev", "path": "" }));
    assert_eq!(target("https://github.com/acme/app/blob/main"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/blob"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/blob/main/%E0%A4%A"), Value::Null);
    // `URL` resolves an encoded traversal before the parser sees it: the link is to `b`.
    assert_eq!(target("https://github.com/acme/app/blob/main/a/%2E%2E/b"), json!({ "kind": "blob", "ref": "main", "path": "b" }));
}

/// reads releases and Actions runs
#[test]
fn reads_releases_and_actions_runs() {
    assert_eq!(target("https://github.com/acme/app/releases"), json!({ "kind": "release" }));
    assert_eq!(target("https://github.com/acme/app/releases/latest"), json!({ "kind": "release", "latest": true }));
    assert_eq!(target("https://github.com/acme/app/releases/tag/v1.2.3"), json!({ "kind": "release", "tag": "v1.2.3" }));
    assert_eq!(target("https://github.com/acme/app/releases/tag/app%401.0"), json!({ "kind": "release", "tag": "app@1.0" }));
    assert_eq!(target("https://github.com/acme/app/releases/download/v1/app.zip"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/actions/runs/1234567"), json!({ "kind": "actions-run", "runId": 1234567 }));
    assert_eq!(target("https://github.com/acme/app/actions/runs/1234567/attempts/2"), json!({ "kind": "actions-run", "runId": 1234567 }));
    assert_eq!(
        target("https://github.com/acme/app/actions/runs/1234567/job/89"),
        json!({ "kind": "actions-run", "runId": 1234567, "jobId": 89 })
    );
    assert_eq!(target("https://github.com/acme/app/actions"), Value::Null);
    assert_eq!(target("https://github.com/acme/app/actions/runs/x"), Value::Null);
}

/// rejects look-alike hosts, credentials, ports and other schemes
#[test]
fn rejects_look_alike_hosts_credentials_ports_and_other_schemes() {
    for href in [
        "https://github.com.evil.example/acme/app/pull/1",
        "https://evilgithub.com/acme/app/pull/1",
        "https://github.co/acme/app/pull/1",
        "https://gist.github.com/acme/abc123",
        "https://api.github.com/repos/acme/app/pulls/1",
        "https://raw.githubusercontent.com/acme/app/main/a.ts",
        "https://github.com@evil.example/acme/app/pull/1",
        "https://user:pass@github.com/acme/app/pull/1",
        "https://github.com:8443/acme/app/pull/1",
        "ftp://github.com/acme/app/pull/1",
        "javascript:alert(1)//github.com/acme/app/pull/1",
        "https://evil.example/github.com/acme/app/pull/1",
        "github.com/acme/app/pull/1",
        "/acme/app/pull/1",
        "",
        "not a url",
    ] {
        assert_eq!(target(href), Value::Null, "{href}");
    }
    // A default port normalizes away: still GitHub.
    assert_eq!(target("https://github.com:443/acme/app/pull/1")["kind"], "pull");
    assert_eq!(target("https://GITHUB.COM/acme/app/pull/1")["kind"], "pull");
}

/// rejects GitHub's own pages and invalid names
#[test]
fn rejects_github_s_own_pages_and_invalid_names() {
    for href in [
        "https://github.com/",
        "https://github.com/acme",
        "https://github.com/settings/tokens",
        "https://github.com/orgs/acme/people",
        "https://github.com/marketplace/actions/checkout",
        "https://github.com/notifications/beta",
        "https://github.com/pulls/assigned",
        "https://github.com/-acme/app",
        "https://github.com/ac_me/app",
        "https://github.com/acme/ap p",
        "https://github.com/acme/app/wiki/Home",
        "https://github.com/acme/app/compare/main...dev",
        "https://github.com/acme/app/pull/1/unknown-tab",
        "https://github.com/acme//app/pull/1",
    ] {
        assert_eq!(target(href), Value::Null, "{href}");
    }
}

/// keeps owner and repo as written and the URL normalized
#[test]
fn keeps_owner_and_repo_as_written_and_the_url_normalized() {
    let link = parse_forge_link("https://github.com/Acme/App/pull/7").unwrap();
    assert_eq!(link.forge(), "github");
    let ForgeLink::GitHub(link) = link else { unreachable!() };
    assert_eq!(link.owner, "Acme");
    assert_eq!(link.repo, "App");
    assert_eq!(link.url, "https://github.com/Acme/App/pull/7");
}

/// reads GitLab merge requests on gitlab.com and gitlab hosts
#[test]
fn reads_gitlab_merge_requests_on_gitlab_com_and_gitlab_hosts() {
    assert_eq!(
        rt::json::to_value(&parse_change_request_link("https://gitlab.com/group/sub/project/-/merge_requests/42")),
        json!({ "forge": "gitlab", "kind": "pull", "url": "https://gitlab.com/group/sub/project/-/merge_requests/42", "host": "gitlab.com", "repository": "group/sub/project", "number": 42 })
    );
    assert_eq!(parse_change_request_link("https://gitlab.example.org/a/b/-/merge_requests/3/diffs").unwrap().number, 3);
    assert_eq!(parse_change_request_link("https://gitlab.com/project/-/merge_requests/3"), None);
    assert_eq!(parse_change_request_link("https://example.org/a/b/-/merge_requests/3"), None);
    assert_eq!(parse_change_request_link("https://notgitlab.com/a/b/-/merge_requests/3"), None);
    assert_eq!(parse_change_request_link("https://gitlab.com/a/b/-/issues/3"), None);
}

/// reads Bitbucket Cloud pull requests
#[test]
fn reads_bitbucket_cloud_pull_requests() {
    assert_eq!(
        rt::json::to_value(&parse_change_request_link("https://bitbucket.org/team/repo/pull-requests/8/diff")),
        json!({ "forge": "bitbucket", "kind": "pull", "url": "https://bitbucket.org/team/repo/pull-requests/8/diff", "host": "bitbucket.org", "repository": "team/repo", "number": 8 })
    );
    assert_eq!(parse_change_request_link("https://bitbucket.org.evil.example/team/repo/pull-requests/8"), None);
    assert_eq!(parse_change_request_link("https://bitbucket.org/team/repo/issues/8"), None);
}

/// parseForgeLink prefers GitHub and falls through to the others
#[test]
fn parseforgelink_prefers_github_and_falls_through_to_the_others() {
    assert_eq!(parse_forge_link("https://github.com/a/b/pull/1").as_ref().map(ForgeLink::forge), Some("github"));
    assert_eq!(parse_forge_link("https://bitbucket.org/a/b/pull-requests/1").as_ref().map(ForgeLink::forge), Some("bitbucket"));
    assert_eq!(parse_forge_link("https://example.com/a/b/pull/1"), None);
}

/// names issues and PRs with owner/repo, dropping it inside the project's own repo
#[test]
fn names_issues_and_prs_with_owner_repo_dropping_it_inside_the_project_s_own_repo() {
    assert_eq!(label("https://github.com/acme/app/pull/123"), "acme/app#123");
    assert_eq!(label_in("https://github.com/acme/app/pull/123", OWN), "#123");
    assert_eq!(label_in("https://github.com/Acme/App/pull/123", OWN), "#123");
    assert_eq!(label_in("https://github.com/acme/other/pull/123", OWN), "acme/other#123");
    assert_eq!(label_in("https://github.com/acme/app/issues/4", OWN), "#4");
    assert_eq!(label("https://github.com/acme/app/discussions/4"), "acme/app#4");
    assert_eq!(label_in("https://github.com/acme/app/pull/123/files", OWN), "#123 (files)");
    assert_eq!(label("https://github.com/acme/app/pull/123/commits"), "acme/app#123 (commits)");
    assert_eq!(label_in("https://github.com/acme/app/pull/123#discussion_r1", OWN), "#123 (comment)");
    assert_eq!(label("https://github.com/acme/app/issues/5#issuecomment-1"), "acme/app#5 (comment)");
}

/// names commits by their short SHA
#[test]
fn names_commits_by_their_short_sha() {
    assert_eq!(label(&format!("https://github.com/acme/app/commit/{SHA}")), "acme/app@0123456");
    assert_eq!(label_in(&format!("https://github.com/acme/app/commit/{SHA}"), OWN), "0123456");
    assert_eq!(label(&format!("https://github.com/acme/app/pull/3/commits/{SHA}")), "acme/app@0123456");
}

/// names files, folders, releases and runs under the repo name
#[test]
fn names_files_folders_releases_and_runs_under_the_repo_name() {
    assert_eq!(label("https://github.com/acme/app"), "acme/app");
    assert_eq!(label_in("https://github.com/acme/app", OWN), "acme/app");
    assert_eq!(label("https://github.com/acme/app/blob/main/src/index.ts#L10-L20"), "app › src/index.ts#L10-20");
    assert_eq!(label_in("https://github.com/acme/app/blob/main/src/index.ts#L10", OWN), "src/index.ts#L10");
    assert_eq!(label("https://github.com/acme/app/blob/main/a/b/c/d/e.ts"), "app › …/c/d/e.ts");
    assert_eq!(label("https://github.com/acme/app/tree/main/packages/ui"), "app › packages/ui/");
    assert_eq!(label_in("https://github.com/acme/app/tree/main", OWN), "app › main");
    assert_eq!(label("https://github.com/acme/app/releases/tag/v1.2.3"), "app › v1.2.3");
    assert_eq!(label_in("https://github.com/acme/app/releases/tag/v1.2.3", OWN), "v1.2.3");
    assert_eq!(label("https://github.com/acme/app/releases/latest"), "app › latest release");
    assert_eq!(label("https://github.com/acme/app/releases"), "app › releases");
    assert_eq!(label("https://github.com/acme/app/actions/runs/77"), "app › run 77");
    assert_eq!(label_in("https://github.com/acme/app/actions/runs/77/job/8", OWN), "run 77 › job 8");
}

/// names GitLab MRs with ! and Bitbucket PRs with #
#[test]
fn names_gitlab_mrs_with_and_bitbucket_prs_with() {
    assert_eq!(label("https://gitlab.com/g/p/-/merge_requests/42"), "g/p!42");
    assert_eq!(label("https://bitbucket.org/team/repo/pull-requests/8"), "team/repo#8");
    let described = |href: &str| forge_link_description(&parse_forge_link(href).expect(href));
    assert_eq!(described("https://gitlab.com/g/p/-/merge_requests/42"), "GitLab merge request g/p!42");
    assert_eq!(described("https://bitbucket.org/team/repo/pull-requests/8"), "Bitbucket pull request team/repo#8");
}

/// fetches PRs, issues and commits only
#[test]
fn fetches_prs_issues_and_commits_only() {
    assert_eq!(preview("https://github.com/a/b/pull/1/files"), json!({ "kind": "pull", "owner": "a", "repo": "b", "number": 1 }));
    assert_eq!(preview("https://github.com/a/b/issues/2"), json!({ "kind": "issue", "owner": "a", "repo": "b", "number": 2 }));
    assert_eq!(
        preview(&format!("https://github.com/a/b/pull/1/commits/{SHA}")),
        json!({ "kind": "commit", "owner": "a", "repo": "b", "sha": SHA })
    );
    for href in [
        "https://github.com/a/b",
        "https://github.com/a/b/discussions/3",
        "https://github.com/a/b/blob/main/x",
        "https://github.com/a/b/releases",
        "https://github.com/a/b/actions/runs/3",
        "https://gitlab.com/g/p/-/merge_requests/2",
    ] {
        assert_eq!(preview(href), Value::Null, "{href}");
    }
}

/// keys targets case-insensitively
#[test]
fn keys_targets_case_insensitively() {
    let pull = |owner: &str, repo: &str| GitHubPreviewTarget::Pull { owner: owner.into(), repo: repo.into(), number: 3 };
    assert_eq!(github_preview_key(&pull("Acme", "App")), github_preview_key(&pull("acme", "app")));
    let issue = GitHubPreviewTarget::Issue { owner: "acme".into(), repo: "app".into(), number: 3 };
    assert_ne!(github_preview_key(&pull("acme", "app")), github_preview_key(&issue));
    let commit = GitHubPreviewTarget::Commit { owner: "a".into(), repo: "b".into(), sha: "ABCDEF1".into() };
    assert_eq!(github_preview_key(&commit), "commit:a/b@abcdef1");
}
