//! TS covers this module from `import.test.ts` (its store's crate); the outcomes here are what the TS module answers.
use super::*;
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;

/// git URLs: accepted forms and what they clone
#[test]
fn accepted_forms_and_what_they_clone() {
    let cases = [
        ("https://github.com/acme/skills", "https://github.com/acme/skills", None, None, "skills"),
        ("  https://gitlab.com/acme/skills.git#readme  ", "https://gitlab.com/acme/skills.git", None, None, "skills"),
        ("ssh://git@github.com:22/acme/skills.git", "ssh://git@github.com:22/acme/skills.git", None, None, "skills"),
        ("git@github.com:acme/skills.git", "git@github.com:acme/skills.git", None, None, "skills"),
        (
            "https://github.com/anthropics/skills/tree/main/document-skills/pdf",
            "https://github.com/anthropics/skills.git",
            Some("main"),
            Some("document-skills/pdf"),
            "skills",
        ),
        ("https://github.com/acme/skills/tree/v1.2", "https://github.com/acme/skills.git", Some("v1.2"), None, "skills"),
        (
            "https://gitlab.example.com/group/sub/repo/-/tree/dev/skills%20dir?ref_type=heads",
            "https://gitlab.example.com/group/sub/repo.git",
            Some("dev"),
            Some("skills dir"),
            "repo",
        ),
        ("git@h:.git", "git@h:.git", None, None, "repository"),
        ("HTTPS://GitHub.com:443/a/b.GIT?x#y", "https://github.com/a/b.GIT", None, None, "b"),
        ("https://h/a/b.git/tree/v1/", "https://h/a/b.git", Some("v1"), None, "b"),
        ("https://h/a/-/tree/x", "https://h/a/-.git", Some("x"), None, "-"),
        ("https://h/g/r/-/tree", "https://h/g/r/-/tree", None, None, "tree"),
        ("ssh://git@h/a/tree/b/tree/c", "ssh://git@h/a/tree/b/tree/c", None, None, "c"),
        ("https://h/a%20b/c/tree/m", "https://h/a%20b/c.git", Some("m"), None, "c"),
        ("ssh://H/a", "ssh://H/a", None, None, "a"),
        ("https://h/a'(!)*/%C3%BC/tree/v1%2F2/x", "https://h/a'(!)*/%C3%BC.git", Some("v1/2"), Some("x"), "ü"),
        ("https://bücher.de/a/b/tree/m/💥", "https://xn--bcher-kva.de/a/b.git", Some("m"), Some("💥"), "b"),
        ("https://h/a/b/tree/m/%2e%2e/%2e%2e/x", "https://h/a/b/x", None, None, "x"),
        ("https://h/a/.git/tree/m", "https://h/a/.git", Some("m"), None, "repository"),
        ("ssh://a@b@h//x.git//", "ssh://a%40b@h//x.git//", None, None, "x"),
        ("a.b_c-d@h.x:ünï/b.GIT/", "a.b_c-d@h.x:ünï/b.GIT/", None, None, "b"),
        ("https:h\\a", "https://h/a", None, None, "a"),
        ("https://:@h/a", "https://h/a", None, None, "a"),
    ];
    for (url, clone_url, r#ref, sub_path, repo_name) in cases {
        let expected = GitImportSource {
            clone_url: clone_url.into(),
            r#ref: r#ref.map(Into::into),
            sub_path: sub_path.map(Into::into),
            repo_name: repo_name.into(),
        };
        assert_eq!(parse_git_import_url(url).unwrap(), expected, "{url}");
    }
}

/// git URLs: refused forms
#[test]
fn refused_forms_and_why() {
    let empty = "Enter the Git URL to import from.";
    let file = "Local repositories (file://) cannot be imported.";
    let local = "Local paths cannot be imported; use the repository's https:// or ssh:// URL.";
    let dash = "The Git URL may not start with '-'.";
    let credentials = "The Git URL may not contain credentials. Use an ssh:// URL or the host's own git credentials for a private repository.";
    let spaces = "The Git URL may not contain spaces or control characters.";
    let folder = "The URL's folder path is not a plain path inside the repository.";
    let path_dash = "The Git URL's path may not start with '-'.";
    let long = format!("https://github.com/{}", "a".repeat(2100));
    let cases = [
        ("", empty),
        ("   ", empty),
        ("file:///srv/repo.git", file),
        ("FILE:///srv/repo", file),
        ("/srv/repo.git", local),
        ("./repo", local),
        ("../repo", local),
        ("~/repo", local),
        ("C:\\repo", local),
        ("--upload-pack=touch /tmp/x", dash),
        ("-c core.sshCommand=x", dash),
        ("https://user:hunter2@github.com/acme/skills", credentials),
        ("https://ghp_token@github.com/acme/skills", credentials),
        ("ssh://git:secret@github.com/acme/skills", credentials),
        ("user:pass@github.com:acme/skills", "The Git URL may not contain credentials."),
        ("http://github.com/acme/skills", UNSUPPORTED),
        ("git://github.com/acme/skills", UNSUPPORTED),
        ("ext::sh -c touch% /tmp/pwned", spaces),
        ("ftp://example.com/repo", UNSUPPORTED),
        ("https://github.com/acme/sk\nills", spaces),
        ("https://github.com/acme/skills repo", spaces),
        ("ssh://-oProxyCommand=touch/x", UNSUPPORTED),
        ("ssh://-oProxyCommand@host/x", UNSUPPORTED),
        ("https://", UNSUPPORTED),
        ("nonsense", UNSUPPORTED),
        ("https://github.com/", "The Git URL names no repository."),
        ("https://github.com/acme/skills/tree/main/a%2F..%2F..%2Fetc", folder),
        ("https://github.com/acme/skills/tree/main/%2e%2e%5cetc", folder),
        ("https://github.com/acme/skills/tree/-main/x", "\"-main\" is not a branch or tag name that can be cloned."),
        ("https://github.com/acme/skills/tree/a..b/x", "\"a..b\" is not a branch or tag name that can be cloned."),
        ("git@github.com:-x/y", path_dash),
        ("https://h/-x/y", path_dash),
        ("https://h/%2Dx/y", path_dash),
        ("ssh:foo", UNSUPPORTED),
        ("git@h://a", UNSUPPORTED),
        ("https://h/a\u{3000}b", spaces),
        ("https://h/a/b/tree/r%0A", "\"r\n\" is not a branch or tag name that can be cloned."),
        ("https://h/%ff", "The Git URL's path is not valid."),
        ("https://h/%zz/x", "The Git URL's path is not valid."),
        (&long, "The Git URL is too long."),
    ];
    for (url, why) in cases {
        let error = parse_git_import_url(url).expect_err(url);
        assert!(error.is::<AgentProfileError>(), "{url}");
        assert_eq!((error.code(), error.message()), (Some("IMPORT_FAILED"), why), "{url}");
    }
}
