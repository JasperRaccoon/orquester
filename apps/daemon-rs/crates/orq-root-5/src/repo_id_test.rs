use super::*;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};

fn git_repo(dir: &TempDir, at: &str, config: &str) {
    dir.write(&join(&[at, ".git/config"]), config);
}
fn origin(url: &str) -> String {
    format!("[core]\n\trepositoryformatversion = 0\n[remote \"origin\"]\n\turl = {url}\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n")
}
fn info(repo_id: &str, origin_url: Option<&str>) -> Option<RepoInfo> {
    Some(RepoInfo { repo_id: repo_id.into(), origin_url: origin_url.map(Into::into) })
}
fn fields(repo_key: &str, repo_name: &str, clone_url: &str) -> Option<RemoteRepoFields> {
    Some(RemoteRepoFields { repo_key: repo_key.into(), repo_name: repo_name.into(), clone_url: clone_url.into() })
}
fn clone_url(url: &str) -> Option<String> {
    remote_repo_fields(url).map(|fields| fields.clone_url)
}

/// "normalizeGitUrl collapses every URL form of one repo onto host/path"
#[test]
fn normalize_git_url_collapses_every_form_of_one_repo() {
    for url in [
        "git@github.com:JasperRaccoon/JasperEngine.git",
        "ssh://git@github.com/JasperRaccoon/JasperEngine.git",
        "https://github.com/JasperRaccoon/JasperEngine.git",
        "https://github.com/JasperRaccoon/JasperEngine/",
        "https://ghp_secret@github.com/JasperRaccoon/JasperEngine.git",
        "https://user:pass@GITHUB.COM/JasperRaccoon/JasperEngine",
        "  git://github.com/JasperRaccoon/JasperEngine.git  ",
    ] {
        assert_eq!(normalize_git_url(url).as_deref(), Some("github.com/JasperRaccoon/JasperEngine"), "{url}");
    }
    // The port survives (it is part of the host).
    let with_port = normalize_git_url("ssh://git@GitHub.com:22/JasperRaccoon/JasperEngine");
    assert_eq!(with_port.as_deref(), Some("github.com:22/JasperRaccoon/JasperEngine"));
    assert_eq!(normalize_git_url("github.com:o/r").as_deref(), Some("github.com/o/r"));
}

/// "normalizeGitUrl drops a userinfo whose password holds an unencoded @"
#[test]
fn normalize_git_url_drops_a_userinfo_whose_password_holds_an_at() {
    assert_eq!(normalize_git_url("https://user:p@ss@github.com/o/r.git").as_deref(), Some("github.com/o/r"));
}

/// "normalizeGitUrl refuses a scheme URL whose authority is ambiguous (an unencoded / in the password)"
#[test]
fn normalize_git_url_refuses_an_ambiguous_authority() {
    assert_eq!(normalize_git_url("https://u:p/ss@github.com/o/r.git"), None);
    assert_eq!(normalize_git_url("ssh://git@host/o/r@x"), None, "an @ left anywhere after the userinfo");
    // Normal URLs keep their ids.
    for url in ["https://u:p%2Fss@github.com/o/r.git", "ssh://git@github.com/o/r.git", "git@github.com:o/r.git"] {
        assert_eq!(normalize_git_url(url).as_deref(), Some("github.com/o/r"), "{url}");
    }
}

/// "detectRepoInfo: an ambiguous origin URL falls back to the realpathed root, and no remote fields"
#[rt::test]
async fn an_ambiguous_origin_url_falls_back_to_the_realpathed_root() {
    let dir = temp_dir("orquester-repo-id-");
    let url = "https://u:p/ss@github.com/o/r.git";
    git_repo(&dir, "", &origin(url));
    let found = detect_repo_info(dir.path()).await;
    assert!(!found.as_ref().unwrap().repo_id.contains("ss@"));
    assert_eq!(found, info(&sync::realpath(dir.path()).unwrap(), Some(url)));
    assert_eq!(remote_repo_fields(url), None);
}

/// "parseOriginUrl reads the first url of [remote \"origin\"] only"
#[test]
fn parse_origin_url_reads_the_first_url_of_origin_only() {
    let config = [
        "[core]",
        "\turl = https://not-a-remote.example/x/y",
        "[remote \"upstream\"]",
        "\turl = https://github.com/upstream/repo.git",
        "[remote \"origin\"]",
        "\tfetch = +refs/heads/*:refs/remotes/origin/*",
        "\tpushurl = git@github.com:push/only.git",
        "\turl = git@github.com:me/repo.git",
        "\turl = https://github.com/second/url.git",
        "[branch \"main\"]",
        "\tremote = origin",
        "\turl = https://github.com/branch/section.git",
    ]
    .join("\n");
    assert_eq!(parse_origin_url(Some(&config)).as_deref(), Some("git@github.com:me/repo.git"));
}

/// "parseOriginUrl honors git value syntax: quotes, escapes, comments, case"
#[test]
fn parse_origin_url_honors_git_value_syntax() {
    for (config, url) in [
        ("[remote \"origin\"]\n  url = \"https://github.com/o/r.git\"\n", Some("https://github.com/o/r.git")),
        ("[remote \"origin\"]\n  url = \"https://h/o/r#x\"  ; trailing comment\n", Some("https://h/o/r#x")),
        ("[remote \"origin\"]\n  url = https://h/o/r # comment\n", Some("https://h/o/r")),
        ("[remote \"origin\"]\n  url = \"a\\\"b\"\n", Some("a\"b")),
        ("[Remote \"origin\"]\n\tURL=https://h/o/r\r\n", Some("https://h/o/r")),
        // Subsection names are case-sensitive: "Origin" is a different remote.
        ("[remote \"Origin\"]\n\turl = https://h/o/r\n", None),
        ("[remote \"origin\"]\n\turl =\n", None),
        ("[core]\n\tbare = false\n", None),
    ] {
        assert_eq!(parse_origin_url(Some(config)).as_deref(), url, "{config}");
    }
    assert_eq!(parse_origin_url(None), None);
}

/// "detectRepoInfo: a checkout with an origin yields the normalized id and the raw URL"
#[rt::test]
async fn a_checkout_with_an_origin_yields_the_normalized_id_and_the_raw_url() {
    let dir = temp_dir("orquester-repo-id-");
    let url = "https://ghp_token@github.com/Me/Repo.git";
    git_repo(&dir, "", &origin(url));
    assert_eq!(detect_repo_info(dir.path()).await, info("github.com/Me/Repo", Some(url)));
}

/// "detectRepoInfo: a local-only repo is identified by its realpathed root"
#[rt::test]
async fn a_local_only_repo_is_identified_by_its_realpathed_root() {
    let base = temp_dir("orquester-repo-id-");
    git_repo(&base, "real", "[core]\n\tbare = false\n");
    let (real, link) = (base.join("real"), base.join("link"));
    sync::symlink(&real, &link).unwrap();
    assert_eq!(detect_repo_info(&link).await, info(&sync::realpath(&real).unwrap(), None));
}

/// "detectRepoInfo: a linked worktree resolves to its main repo's config and root"
#[rt::test]
async fn a_linked_worktree_resolves_to_its_main_repo() {
    let base = temp_dir("orquester-repo-id-");
    let main = base.join("main");
    git_repo(&base, "main", &origin("git@github.com:me/repo.git"));
    let git_dir = join(&[&main, ".git/worktrees/feature"]);
    sync::mkdir(&git_dir, fs::MkdirOptions::RECURSIVE).unwrap();
    base.write("feature/.git", format!("gitdir: {git_dir}\n"));
    let worktree = base.join("feature");
    assert_eq!(detect_repo_info(&worktree).await, info("github.com/me/repo", Some("git@github.com:me/repo.git")));

    // Without an origin the worktree shares the main checkout's realpath, like a sibling clone would share a URL.
    git_repo(&base, "main", "[core]\n");
    assert_eq!(detect_repo_info(&worktree).await, info(&sync::realpath(&main).unwrap(), None));
}

/// "detectRepoInfo: worktrees of a bare repository share its config and path"
#[rt::test]
async fn worktrees_of_a_bare_repository_share_its_config_and_path() {
    let base = temp_dir("orquester-repo-id-");
    let bare = base.join("app.git");
    for name in ["main", "feature"] {
        base.write(&format!("app.git/worktrees/{name}/commondir"), "../..\n");
        base.write(&format!("{name}/.git"), format!("gitdir: {bare}/worktrees/{name}\n"));
    }
    base.write("app.git/config", origin("git@github.com:me/repo.git"));
    for name in ["main", "feature"] {
        assert_eq!(detect_repo_info(&base.join(name)).await, info("github.com/me/repo", Some("git@github.com:me/repo.git")));
    }

    base.write("app.git/config", "[core]\n\tbare = true\n");
    for name in ["main", "feature"] {
        assert_eq!(detect_repo_info(&base.join(name)).await, info(&sync::realpath(&bare).unwrap(), None));
    }
}

/// "detectRepoInfo: not a git checkout (or a broken gitfile) is null"
#[rt::test]
async fn not_a_git_checkout_or_a_broken_gitfile_is_none() {
    let dir = temp_dir("orquester-repo-id-");
    assert_eq!(detect_repo_info(dir.path()).await, None);
    assert_eq!(detect_repo_info(&dir.join("missing")).await, None);
    dir.write(".git", "not a gitfile\n");
    assert_eq!(detect_repo_info(dir.path()).await, None);
}

/// "remoteRepoFields: https token userinfo never survives"
#[test]
fn https_token_userinfo_never_survives() {
    let owner = fields("github.com/owner/repo", "Owner/Repo", "https://github.com/Owner/Repo.git");
    assert_eq!(remote_repo_fields("https://ghp_x@github.com/Owner/Repo.git"), owner);
    let group = fields("gitlab.example.com/group/sub/repo", "group/sub/repo", "https://gitlab.example.com/group/sub/repo.git");
    assert_eq!(remote_repo_fields("https://user:pass@gitlab.example.com/group/sub/repo.git"), group);
    assert_eq!(clone_url("http://x-access-token:tok@github.com/o/r").as_deref(), Some("http://github.com/o/r"));
}

/// "remoteRepoFields: scp-like and ssh logins stay, an ssh password goes"
#[test]
fn scp_like_and_ssh_logins_stay_and_an_ssh_password_goes() {
    let scp = fields("github.com/owner/repo", "Owner/Repo", "git@github.com:Owner/Repo.git");
    assert_eq!(remote_repo_fields("git@github.com:Owner/Repo.git"), scp);
    assert_eq!(clone_url("ssh://git@github.com/o/r.git").as_deref(), Some("ssh://git@github.com/o/r.git"));
    assert_eq!(clone_url("ssh://git:secret@host.example/o/r.git").as_deref(), Some("ssh://git@host.example/o/r.git"));
}

/// "remoteRepoFields: malformed userinfo that stripping cannot remove yields nothing"
#[test]
fn malformed_userinfo_yields_nothing() {
    for url in [
        "https://user:p@ss@github.com/o/r.git",
        "https://user:pa/ss@github.com/o/r.git",
        "https://user:pa/a/b?s@github.com/o/r.git",
        "https://user:p?ss@github.com/o/r.git",
        "ssh://git:p@ss@host.example/o/r.git",
    ] {
        assert_eq!(remote_repo_fields(url), None, "{url}");
    }
}

/// "remoteRepoFields: no parseable remote, no fields"
#[test]
fn no_parseable_remote_no_fields() {
    for url in ["/srv/git/repo.git", "file:///srv/git/repo.git", "https://github.com/only-owner", "ext::sh -c evil"] {
        assert_eq!(remote_repo_fields(url), None, "{url}");
    }
}
