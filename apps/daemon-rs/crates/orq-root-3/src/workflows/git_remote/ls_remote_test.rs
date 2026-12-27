use super::*;
use rt::json::to_value;
use serde_json::json;

const A: &str = "19f33c6764993e3cb961341967ac3b3c07579ef0";
const B: &str = "7ada497f806e271f569e1399b5e61d17fcb77cb4";
const C: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";

/// parseLsRemote reads heads, lightweight and annotated tags, and the HEAD symref
#[test]
fn heads_tags_and_symref() {
    let stdout = [
        "ref: refs/heads/main\tHEAD",
        &format!("{A}\tHEAD"),
        &format!("{A}\trefs/heads/main"),
        &format!("{C}\trefs/heads/feature/retry"),
        &format!("{A}\trefs/pull/1/head"),
        &format!("{C}\trefs/pull/1/merge"),
        &format!("{A}\trefs/tags/v1"),
        &format!("{B}\trefs/tags/v2"),
        &format!("{A}\trefs/tags/v2^{{}}"),
        "",
    ]
    .join("\n");
    let expected = json!({
        "heads": { "main": A, "feature/retry": C },
        "tags": { "v1": { "sha": A, "commit": A }, "v2": { "sha": B, "commit": A } },
        "defaultBranch": "main"
    });
    assert_eq!(to_value(&parse_ls_remote(&stdout)), expected);
}

/// parseLsRemote: a peeled line before its tag, CRLF, junk and uppercase shas
#[test]
fn peeled_first_crlf_and_junk() {
    let stdout = [
        &format!("{A}\trefs/tags/rel^{{}}"),
        &format!("{}\trefs/tags/rel\r", B.to_uppercase()),
        "warning: redirecting to https://example.invalid/",
        "not-a-sha\trefs/heads/x",
        &format!("{A}refs/heads/no-tab"),
        &format!("{A}\trefs/heads/"),
        &format!("{A}\trefs/remotes/origin/main"),
    ]
    .join("\n");
    assert_eq!(to_value(&parse_ls_remote(&stdout)), json!({ "heads": {}, "tags": { "rel": { "sha": B, "commit": A } } }));
}

/// parseLsRemote: no HEAD line → no defaultBranch; a __proto__ branch stays an own key
#[test]
fn no_head_line_and_a_proto_branch() {
    let result = parse_ls_remote(&format!("{A}\trefs/heads/__proto__\n{C}\trefs/heads/main\n"));
    assert_eq!(result.default_branch, None);
    assert_eq!(result.heads.len(), 2);
    assert_eq!(result.heads["__proto__"], A);
}

/// parseLsRemote: SHA-256 object ids
#[test]
fn sha256_object_ids() {
    let long = "a".repeat(64);
    assert_eq!(to_value(&parse_ls_remote(&format!("{long}\trefs/heads/main\n")).heads), json!({ "main": long }));
}
