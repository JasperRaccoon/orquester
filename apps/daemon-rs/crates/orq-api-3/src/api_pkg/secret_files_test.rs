//! `packages/api/src/secret-files.ts` has no TS test: the shared rules' texts, the wire order and what the agent tools read back.
use super::*;
use serde_json::json;

#[test]
fn a_managed_path_is_refused_for_the_reason_ts_gives() {
    const RELATIVE: &str = "The path must be relative to the project folder.";
    const DOTS: &str = "The path may not contain empty, '.' or '..' parts.";
    for (path, problem) in [
        ("", Some("The path is empty.")),
        (&"é".repeat(513), Some("The path is too long.")),
        ("a\nb", Some("The path may not contain control characters.")),
        ("a\\b", Some("Use / to separate folders.")),
        ("/a", Some(RELATIVE)),
        ("C:x", Some(RELATIVE)),
        ("a//b", Some(DOTS)),
        ("a/./b", Some(DOTS)),
        ("sub/.GIT/x", Some("Files inside .git can't be managed.")),
        (&"é".repeat(512), None),
        ("a/ b", None),
    ] {
        assert_eq!(secret_file_path_problem(path), problem, "{path}");
    }
}

#[test]
fn tool_folders_and_conventional_names() {
    for path in [".claude/worktrees/x/.env", "a/Node_Modules/.env"] {
        assert!(is_in_secret_file_tool_folder(path), "{path}");
    }
    for path in [".claude", "a/b/.env"] {
        assert!(!is_in_secret_file_tool_folder(path), "{path}");
    }
    for name in [".env", ".env.local", ".env.EXAMPLE"] {
        assert!(is_conventional_secret_file_name(name), "{name}");
    }
    for name in [".env.", ".envrc", ".env.example", ".env.local.dist"] {
        assert!(!is_conventional_secret_file_name(name), "{name}");
    }
}

/// TS only casts the daemon's answers: a missing, null or odd field costs itself, not the vault around it.
#[test]
fn an_odd_vault_or_compare_still_reads() {
    let body = json!({ "vault": {
        "workspace": "w", "repoKey": "h/o/r", "updatedAt": null, "excluded": "x", "revision": 3,
        "files": [{ "path": ".env", "version": "v1", "updatedBy": { "kind": "robot", "threadId": "t" } }],
        "clones": [
            { "projectName": "a", "files": [{ "path": "new", "state": "new-state" }, { "path": ".env", "state": "refused", "refusal": "new", "contentToken": 4 }] },
            7,
            { "projectName": "b", "needsAttention": true },
        ],
    } });
    let vault = serde_json::from_value::<SecretVaultResponse>(body).unwrap().vault;
    assert_eq!((vault.workspace.as_str(), vault.file_count, vault.revision.is_none()), ("w", 0, true));
    let by = SecretFileUpdatedBy { kind: SecretFileUpdatedByKind::User, thread_id: Some("t".into()), project_name: None };
    assert_eq!(vault.files[0].updated_by, by);
    let refused = SecretFileCloneState { path: ".env".into(), state: SecretFileState::Refused, refusal: None, content_token: None };
    assert_eq!(vault.clones[0].files, [refused]);
    assert_eq!((vault.clones[1].project_name.as_str(), vault.clones[1].needs_attention), ("b", true));
    let compare = |value| serde_json::from_value::<SecretFileCompareResponse>(json!({ "compare": value })).unwrap().compare;
    assert_eq!(compare(json!({ "format": "lines", "linesAdded": "2" })), SecretFileCompare::Lines { lines_added: 0, lines_removed: 0 });
    let same = SecretFileCompareKey { key: "A".into(), change: SecretKeyChange::Same };
    let keys = json!([{ "key": "A", "change": "same" }, { "key": "B", "change": "renamed" }]);
    assert_eq!(compare(json!({ "format": "env", "keys": keys })), SecretFileCompare::Env { keys: vec![same] });
    assert_eq!(compare(json!({ "format": "missing" })), SecretFileCompare::Missing { side: SecretFileCompareSide::Right });
}

/// The daemon appends `keys` last, and an absent key's class is `null`.
#[test]
fn a_candidate_serialises_as_ts_writes_it() {
    let candidate = SecretFileCandidate {
        path: ".env".into(),
        conventional: true,
        managed: false,
        excluded: false,
        format: SecretFileCandidateFormat::Env,
        variants: vec![],
        default_variant_id: None,
        keys: Some(vec![SecretFileCandidateKey { key: "A".into(), by_variant: [("v1".into(), Some(0)), ("v2".into(), None)].into() }]),
        refused: vec![SecretFileCandidateRefusal { project_path: "/p".into(), refusal: SecretFileRefusal::NotAFile }],
    };
    assert_eq!(
        rt::json::stringify(&candidate),
        r#"{"path":".env","conventional":true,"managed":false,"excluded":false,"format":"env","variants":[],"defaultVariantId":null,"refused":[{"projectPath":"/p","refusal":"not-a-file"}],"keys":[{"key":"A","byVariant":{"v1":0,"v2":null}}]}"#
    );
}
