use super::*;
use serde_json::json;

const SHA: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// cloneRefProblem accepts branches, tags and shas
#[test]
fn accepts_branches_tags_and_shas() {
    for ok in ["main", "feature/retry", "v1.2.3", "release-2026.09", SHA, &"a".repeat(250)] {
        assert_eq!(clone_ref_problem(&json!(ok)), None, "{ok}");
    }
}

/// cloneRefProblem refuses empty, long, option-like, whitespace and control characters
#[test]
fn refuses_bad_refs() {
    let long = "a".repeat(251);
    let texts = ["", &long, "-b", "--upload-pack=x", "has space", "tab\there", "new\nline", "nul\0", "del\u{7f}"];
    for bad in texts.iter().map(|text| json!(text)).chain([json!(42), json!(null)]) {
        assert_ne!(clone_ref_problem(&bad), None, "{bad}");
    }
}

/// sha detection: only full ids skip --branch; short hex may be either
#[test]
fn sha_detection() {
    assert!(is_full_sha(SHA) && is_full_sha(&"b".repeat(64)));
    assert!(!is_full_sha(&SHA[..12]));
    for (r#ref, short) in [(&SHA[..7], true), ("20260928", true), (SHA, false), ("main", false), ("abc12", false)] {
        assert_eq!(may_be_abbreviated_sha(r#ref), short, "{ref}");
    }
}

/// cloneArgs: a name rides --branch, a sha and no ref clone plainly, the URL follows --
#[test]
fn clone_arguments() {
    let url = "https://github.com/o/r.git";
    assert_eq!(clone_args("git@github.com:o/r.git", "r", None), ["clone", "--", "git@github.com:o/r.git", "r"]);
    assert_eq!(clone_args(url, "wf-x", Some("v1.2.3")), ["clone", "--branch", "v1.2.3", "--", url, "wf-x"]);
    assert_eq!(clone_args(url, "wf-x", Some(SHA)), ["clone", "--", url, "wf-x"]);
}

/// isMissingRemoteRef recognises git's messages
#[test]
fn missing_remote_ref() {
    assert!(is_missing_remote_ref(
        "warning: Could not find remote branch nope to clone.\nfatal: Remote branch nope not found in upstream origin"
    ));
    assert!(is_missing_remote_ref("fatal: couldn't find remote ref deadbeef"));
    assert!(!is_missing_remote_ref("fatal: Authentication failed"));
}

/// resolveAbbreviatedSha: one commit by prefix, null when none or ambiguous
#[test]
fn abbreviated_sha() {
    let (a, b) = (format!("abcdef012345{}", "0".repeat(28)), format!("abcdef012345{}", "1".repeat(28)));
    let listing = format!("{a}\trefs/heads/main\n{a}\tHEAD\n{}\trefs/tags/v1\n", "9".repeat(40));
    assert_eq!(resolve_abbreviated_sha(&listing, "ABCDEF012345"), Some(a));
    assert_eq!(resolve_abbreviated_sha(&listing, "123456789abc"), None);
    assert_eq!(resolve_abbreviated_sha(&format!("{listing}{b}\trefs/pull/1/head\n"), "abcdef012345"), None);
}
