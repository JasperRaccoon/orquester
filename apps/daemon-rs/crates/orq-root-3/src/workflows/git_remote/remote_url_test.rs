use super::*;

/// repoKeyOf: every GitHub form of one repo has one key
#[test]
fn github_forms_have_one_key() {
    for form in [
        "https://github.com/Octo-Org/Hello-World",
        "https://github.com/Octo-Org/Hello-World.git",
        "https://github.com/octo-org/hello-world/",
        "https://GitHub.com/octo-org/hello-world.git/",
        "http://github.com/octo-org/hello-world",
        "https://octocat@github.com/octo-org/hello-world.git",
        "https://x-access-token:ghp_secret@github.com/octo-org/hello-world.git",
        "https://github.com:443/octo-org/hello-world.git",
        "https://github.com/octo-org/hello-world/tree/main/src",
        "git@github.com:octo-org/hello-world.git",
        "git@github.com:octo-org/hello-world",
        "github.com:octo-org/hello-world.git",
        "ssh://git@github.com/octo-org/hello-world.git",
        "ssh://git@ssh.github.com:443/octo-org/hello-world.git",
        "git://github.com/octo-org/hello-world.git",
        "  https://github.com/octo-org/hello-world.git  ",
    ] {
        assert_eq!(repo_key_of(form).as_deref(), Some("github.com/octo-org/hello-world"), "{form}");
    }
}

/// repoKeyOf: Bitbucket Cloud's old and new SSH hosts are one host
#[test]
fn bitbucket_cloud_hosts_are_one() {
    for form in [
        "https://bitbucket.org/acme/web-app.git",
        "https://jdoe@bitbucket.org/acme/web-app.git",
        "git@bitbucket.org:acme/web-app.git",
        "git@ssh.bitbucket.org:acme/web-app.git",
        "ssh://git@ssh.bitbucket.org/acme/web-app.git",
        "https://bitbucket.org/acme/web-app/src/main/",
    ] {
        assert_eq!(repo_key_of(form).as_deref(), Some("bitbucket.org/acme/web-app"), "{form}");
    }
}

/// repoKeyOf: Bitbucket Server/DC forms reduce to host/project/repo
#[test]
fn bitbucket_server_forms() {
    for form in [
        "https://bb.corp.example/bitbucket/scm/PRJ/api.git",
        "https://jdoe@bb.corp.example:8443/bitbucket/scm/prj/api.git",
        "https://bb.corp.example/scm/PRJ/api",
        "ssh://git@bb.corp.example:7999/PRJ/api.git",
        "https://bb.corp.example/bitbucket/projects/PRJ/repos/api/browse",
        "https://bb.corp.example/bitbucket/projects/PRJ/repos/api/browse/src/main.ts",
    ] {
        assert_eq!(repo_key_of(form).as_deref(), Some("bb.corp.example/prj/api"), "{form}");
    }
    for form in ["https://bb.corp.example/bitbucket/users/jdoe/repos/site/browse", "ssh://git@bb.corp.example:7999/~jdoe/site.git"] {
        assert_eq!(repo_key_of(form).as_deref(), Some("bb.corp.example/~jdoe/site"), "{form}");
    }
}

/// repoKeyOf: other hosts keep their whole path (GitLab subgroups)
#[test]
fn other_hosts_keep_the_whole_path() {
    for form in ["https://gitlab.com/group/sub/repo.git", "git@gitlab.com:group/sub/repo.git"] {
        assert_eq!(repo_key_of(form).as_deref(), Some("gitlab.com/group/sub/repo"), "{form}");
    }
}

/// repoKeyOf: a folder named scm on a known cloud host is part of the path, not Bitbucket Server's marker
#[test]
fn scm_is_an_ordinary_folder_on_a_cloud_host() {
    for (form, key) in [
        ("https://gitlab.com/scm/acme/app.git", "gitlab.com/scm/acme/app"),
        ("git@gitlab.com:corp/scm/backend/api.git", "gitlab.com/corp/scm/backend/api"),
        ("https://github.com/acme/scm/tree/main", "github.com/acme/scm"),
        ("https://bitbucket.org/acme/scm/src/main/", "bitbucket.org/acme/scm"),
    ] {
        assert_eq!(repo_key_of(form).as_deref(), Some(key), "{form}");
    }
}

/// repoKeyOf: refuses what git would not be handed
#[test]
fn refuses_what_git_would_not_be_handed() {
    for bad in [
        "",
        "octo-org/hello-world",
        "https://github.com/only-owner",
        "file:///tmp/repo",
        "/tmp/repo",
        "ext::sh -c touch% /tmp/pwned",
        "--upload-pack=touch /tmp/x",
        "https://github.com/o/r\nx",
        "https://github.com/o/r x",
    ] {
        assert_eq!(repo_key_of(bad), None, "{bad:?}");
    }
}

/// repoDisplayName keeps the original case
#[test]
fn display_name_keeps_the_case() {
    assert_eq!(repo_display_name("git@github.com:AppsStats/Apps-Stats.git"), "AppsStats/Apps-Stats");
    assert_eq!(repo_display_name("https://bb.corp.example/bitbucket/scm/PRJ/api.git"), "PRJ/api");
    assert_eq!(repo_display_name("https://gitlab.com/group/sub/repo.git"), "group/sub/repo");
    assert_eq!(repo_display_name("  not a url  "), "not a url");
}

/// remoteUrlProblem accepts the four transports and refuses the rest
#[test]
fn remote_url_transports() {
    for ok in [
        "https://github.com/o/r.git",
        "http://git.local/o/r.git",
        "ssh://git@host:2222/o/r.git",
        "git://host/o/r.git",
        "git@github.com:o/r.git",
        "host.example:o/r",
    ] {
        assert_eq!(remote_url_problem(ok), None, "{ok}");
    }
    for bad in ["-uhttps://x", "file:///etc", "ext::sh", "fd::3", "/abs/path", "https://h/o/r\t", "a b:c/d"] {
        assert_ne!(remote_url_problem(bad), None, "{bad}");
    }
}

/// stripUrlCredentials drops the whole http(s) userinfo (a token may be the user) and an ssh password
#[test]
fn strips_credentials() {
    for (url, stripped) in [
        ("https://x-access-token:ghp_secret@github.com/o/r.git", "https://github.com/o/r.git"),
        ("https://ghp_secret@github.com/o/r.git", "https://github.com/o/r.git"),
        ("https://:tok@github.com/o/r.git", "https://github.com/o/r.git"),
        ("https://jdoe@bitbucket.org/a/b.git", "https://bitbucket.org/a/b.git"),
        ("git://tok@example.com/a/b.git", "git://example.com/a/b.git"),
        ("ssh://git@github.com/o/r.git", "ssh://git@github.com/o/r.git"),
        ("ssh://git:pw@github.com/o/r.git", "ssh://git@github.com/o/r.git"),
        ("git@github.com:o/r.git", "git@github.com:o/r.git"),
    ] {
        assert_eq!(strip_url_credentials(url), stripped);
    }
}

/// redactUrlUserinfo hides a token user in http(s) text and a password anywhere, keeps ssh logins
#[test]
fn redacts_userinfo_in_text() {
    for (text, redacted) in [
        ("fatal: unable to access 'https://ghp_secret@github.com/o/r.git/': 403", "fatal: unable to access 'https://***@github.com/o/r.git/': 403"),
        ("see https://u:p@h/x", "see https://***@h/x"),
        ("ssh://git@github.com/o/r", "ssh://git@github.com/o/r"),
        ("no url here", "no url here"),
    ] {
        assert_eq!(redact_url_userinfo(text), redacted);
    }
}
