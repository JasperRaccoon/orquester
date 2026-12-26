//! Port of packages/config/src/saved-prompts-config.test.ts
use super::test_support::{plain, same, with, without};
use super::*;
use rt::json::{self, Value};
use serde_json::json;

fn record(overrides: Value) -> Value {
    let record = json!({
        "id": "p-1",
        "title": "Review",
        "description": "One line",
        "body": "Review {diff}",
        "tags": ["Review"],
        "projectPath": "/ws/acme/site",
        "pinned": true,
        "createdAt": "2026-09-27T10:00:00.000Z",
        "updatedAt": "2026-09-27T10:05:00.000Z",
        "lastUsedAt": "2026-09-27T11:00:00.000Z",
        "useCount": 3
    });
    with(record, overrides)
}
#[track_caller]
fn read(prompts: Value) -> SavedPromptsFile {
    parse_saved_prompts_config(&json!({ "version": 1, "prompts": prompts })).unwrap()
}
fn ids(file: &SavedPromptsFile) -> Vec<&str> {
    file.prompts.iter().map(|p| p.id.as_str()).collect()
}

/// savedPromptsPath lives beside the other daemon-owned indexes
#[test]
fn saved_prompts_path_lives_beside_the_other_indexes() {
    assert_eq!(saved_prompts_path("/srv/orq"), "/srv/orq/daemon/saved-prompts.json");
}

/// bad entries are set aside one by one, verbatim; the rest of the library loads
#[test]
fn bad_entries_are_set_aside_one_by_one_verbatim() {
    let bad = vec![
        record(json!({ "id": "" })),
        without(record(json!({ "id": "no-body" })), "body"),
        record(json!({ "id": "bad-tags", "tags": [{ "name": "Review", "color": "teal" }] })),
        record(json!({ "id": "bad-count", "useCount": -1 })),
        record(json!({ "id": "bad-stamp", "updatedAt": "soon" })),
        record(json!({ "id": "bad-scope", "projectPath": "" })),
        json!(42),
        Value::Null,
    ];
    let mut prompts = vec![record(json!({ "id": "keep" }))];
    prompts.extend(bad.iter().cloned());
    let parsed = read(prompts.into());
    assert_eq!(ids(&parsed), ["keep"]);
    assert_eq!(parsed.rejected, bad);
}

/// a repeated id keeps its first record; the others are set aside, not dropped
#[test]
fn a_repeated_id_keeps_its_first_record() {
    let first = record(json!({ "id": "same", "title": "First" }));
    let second = record(json!({ "id": "same", "title": "Second" }));
    let parsed = read(json!([first, record(json!({ "id": "other" })), second]));
    let seen: Vec<_> = parsed.prompts.iter().map(|p| (p.id.as_str(), p.title.as_str())).collect();
    assert_eq!(seen, [("same", "First"), ("other", "Review")]);
    assert_eq!(parsed.rejected, [second]);
}

/// repository scope round-trips, accepts legacy records, and preserves invalid entries
#[test]
fn repository_scope_round_trips() {
    let good = json!([
        record(json!({})),
        record(json!({ "id": "repo", "repoKey": "github.com/acme/site" })),
        record(json!({ "id": "global", "projectPath": null, "repoKey": null }))
    ]);
    let invalid = [record(json!({ "id": "empty", "repoKey": "" })), record(json!({ "id": "invalid", "repoKey": 42 }))];
    let mut prompts = good.as_array().unwrap().clone();
    prompts.extend(invalid.iter().cloned());
    let parsed = read(prompts.into());
    same(&parsed.prompts, good);
    assert_eq!(parsed.rejected, invalid);
}

/// unknown top-level keys are kept, exactly as found
#[test]
fn unknown_top_level_keys_are_kept_exactly_as_found() {
    let text = r#"{"version":1,"order":["b","a"],"prompts":[],"__proto__":{"polluted":true},"layout":{"width":320}}"#;
    let parsed = parse_saved_prompts_config(&json::parse(text).unwrap()).unwrap();
    assert_eq!(json::stringify(&parsed.extra), r#"{"order":["b","a"],"__proto__":{"polluted":true},"layout":{"width":320}}"#);
}

/// optional fields default, limits are NOT re-applied, and unknown fields pass through
#[test]
fn optional_fields_default_and_limits_are_not_re_applied() {
    let tags: Vec<String> = (0..20).map(|i| format!("t{i}")).collect();
    let parsed = read(json!([
        { "id": "m", "title": "M", "body": "b", "createdAt": "2026-09-27T10:00:00.000Z", "updatedAt": "2026-09-27T10:00:00.000Z" },
        record(json!({ "id": "long", "title": "t".repeat(1_000), "tags": tags, "color": "teal" }))
    ]));
    same(
        &parsed.prompts[0],
        json!({
            "id": "m",
            "title": "M",
            "description": "",
            "body": "b",
            "tags": [],
            "projectPath": null,
            "pinned": false,
            "createdAt": "2026-09-27T10:00:00.000Z",
            "updatedAt": "2026-09-27T10:00:00.000Z",
            "lastUsedAt": null,
            "useCount": 0
        }),
    );
    let long = &parsed.prompts[1];
    assert_eq!(long.title.len(), 1_000, "another build's limits must not drop a stored prompt");
    assert_eq!(long.tags.len(), 20);
    assert_eq!(long.extra["color"], "teal", "a newer build's field survives a rewrite");
}

/// the outer shape still throws — an unknown version included — so the file is not rewritten
#[test]
fn the_outer_shape_still_throws() {
    for raw in [json!({ "version": 2, "prompts": [] }), json!({ "version": 1, "prompts": {} }), json!([]), Value::Null, json!("text"), json!(7)] {
        assert!(parse_saved_prompts_config(&raw).is_err(), "{raw}");
    }
    let error = parse_saved_prompts_config(&json!([])).unwrap_err();
    assert_eq!(error.message(), "Not a version-1 saved prompts file (the file: Expected object, received array)");
    // Absent fields default like the other indexes: an empty object is an empty library.
    let empty = parse_saved_prompts_config(&json!({})).unwrap();
    assert_eq!(empty, SavedPromptsFile { version: 1, ..Default::default() });
}

/// createdBy survives a read and a rewrite verbatim — newer kinds and fields too; a non-object makes the record unreadable, kept
/// verbatim
#[test]
fn created_by_survives_a_read_and_a_rewrite_verbatim() {
    let created_by = json!({ "kind": "agent", "threadId": "t-1", "agent": "claude", "title": "Implement auth", "fromNewerBuild": true });
    let newer = json!({ "kind": "workflow", "workflowId": "wf_1" });
    let broken = record(json!({ "id": "p-3", "createdBy": "agent" }));
    let parsed = read(json!([record(json!({ "createdBy": created_by })), record(json!({ "id": "p-2", "createdBy": newer })), broken]));
    same(&parsed.prompts[0].created_by, created_by);
    same(&parsed.prompts[1].created_by, newer);
    assert_eq!(parsed.rejected, [broken]);
    assert_eq!(read(json!([record(json!({}))])).prompts[0].created_by, None);
}

/// a null createdBy reads (and is rewritten) as absent; only a structurally invalid non-null value sets the record aside
#[test]
fn a_null_created_by_reads_as_absent() {
    let parsed = read(json!([
        record(json!({ "createdBy": null })),
        record(json!({ "id": "p-2", "createdBy": [] })),
        record(json!({ "id": "p-3", "createdBy": {} }))
    ]));
    assert_eq!(ids(&parsed), ["p-1"]);
    assert_eq!(parsed.prompts[0].created_by, None);
    assert!(plain(&parsed.prompts[0]).get("createdBy").is_none());
    assert_eq!(parsed.rejected.len(), 2);
}
