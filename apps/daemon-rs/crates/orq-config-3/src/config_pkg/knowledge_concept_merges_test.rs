//! Port of packages/config/src/knowledge-concept-merges.test.ts
use crate::config_pkg::{KnowledgeConceptMergesFile, knowledge_concept_merges_path, parse_knowledge_concept_merges_file, serialize_knowledge_concept_merges_file};
use rt::json::{self, Value};
use serde_json::json;

fn read(raw: Value) -> KnowledgeConceptMergesFile {
    parse_knowledge_concept_merges_file(&raw).unwrap()
}
fn written(file: &KnowledgeConceptMergesFile) -> Value {
    json::parse(&serialize_knowledge_concept_merges_file(file)).unwrap()
}
fn with(value: &Value, over: Value) -> Value {
    let mut out = value.clone();
    json::spread(out.as_object_mut().unwrap(), &over);
    out
}

/// the concept merges file sits in the plugin dir
#[test]
fn the_concept_merges_file_sits_in_the_plugin_dir() {
    assert_eq!(knowledge_concept_merges_path("/app", None), "/app/daemon/plugins/knowledge-graph/concept-merges.json");
}

/// a record this build cannot read is kept verbatim; unknown fields and keys survive a rewrite
#[test]
fn an_unreadable_record_is_kept_and_unknown_fields_survive() {
    let raw = json!({
        "version": 1,
        "merges": [
            { "id": "cm_a", "type": "Tactic", "into": "tactic-a", "merged": ["tactic-b"], "similarity": 0.95, "createdAt": "t", "note": "newer" },
            { "id": "cm_b", "type": "Tactic", "into": "tactic-c", "merged": [] },
            { "id": "cm_a", "type": "Tactic", "into": "tactic-x", "merged": ["tactic-y"], "similarity": 0.9, "createdAt": "t" },
            { "id": "cm_c", "type": "Tool", "into": "tool-a", "merged": ["tool-b"], "similarity": "high" }
        ],
        "rejected": [
            { "id": "cm_z", "type": "Tactic", "concepts": ["tactic-p", "tactic-q"], "names": "bad", "rejectedAt": "t" },
            { "id": "cm_y", "concepts": ["one"] }
        ],
        "future": { "kept": true }
    });
    let file = read(raw.clone());
    assert_eq!(file.merges.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["cm_a", "cm_c"]);
    assert_eq!(file.merges[1].similarity, 0.0, "a bad value costs that field");
    assert_eq!(file.merges[0].extra["note"], "newer");
    assert_eq!(file.unreadable.merges.len(), 2);
    assert_eq!(file.rejected.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["cm_z"]);
    assert_eq!(file.rejected[0].names, None);
    let written = written(&file);
    assert_eq!(written["future"], json!({ "kept": true }));
    assert_eq!(written["merges"].as_array().unwrap().len(), 4);
    assert_eq!(written["rejected"].as_array().unwrap().len(), 2);
    assert_eq!(written["merges"][2], raw["merges"][1]);
}

/// not a version-1 object throws (the daemon leaves the file alone)
#[test]
fn not_a_version_1_object_throws() {
    for raw in [json!({ "version": 2, "merges": [] }), json!([]), json!("x")] {
        assert!(parse_knowledge_concept_merges_file(&raw).is_err(), "{raw}");
    }
    assert_eq!(read(json!({ "version": 1 })).merges, []);
}

/// LLM checks and a merge's source read tolerantly and survive a rewrite
#[test]
fn llm_checks_and_a_merge_source_survive_a_rewrite() {
    let raw = json!({
        "version": 1,
        "merges": [
            { "id": "cm_a", "type": "Tactic", "into": "tactic-a", "merged": ["tactic-b"], "similarity": 0.97, "createdAt": "t", "source": "checked" }
        ],
        "rejected": [],
        "checks": [
            {
                "a": "tactic-a", "b": "tactic-b", "type": "Tactic", "nameA": "A", "nameB": "B", "same": true,
                "keep": "tactic-a", "reason": "same", "similarity": 0.97, "checkedAt": "t", "future": 1
            },
            {
                "a": "tactic-c", "b": "tactic-d", "type": "Tactic", "nameA": "C", "nameB": "D", "same": false,
                "keep": 7, "reason": "different", "similarity": 0.96, "checkedAt": "t"
            },
            { "a": "tactic-e", "b": "tactic-f", "same": "maybe" }
        ]
    });
    let file = read(raw.clone());
    assert_eq!(file.merges[0].source.as_deref(), Some("checked"));
    let checks: Vec<_> = file.checks.iter().map(|c| (c.a.as_str(), c.same, c.keep.as_deref())).collect();
    assert_eq!(checks, [("tactic-a", true, Some("tactic-a")), ("tactic-c", false, None)]);
    assert_eq!(file.checks[0].extra["future"], 1);
    assert_eq!(file.unreadable.checks.len(), 1);
    let written = written(&file);
    assert_eq!(written["checks"].as_array().unwrap().len(), 3);
    assert_eq!(written["checks"][2], raw["checks"][2]);
    assert_eq!(written["merges"][0]["source"], "checked");
    // A newer source value reads as it is; a bad one costs the field.
    let source = |source: Value| read(json!({ "version": 1, "merges": [with(&raw["merges"][0], json!({ "source": source }))] })).merges[0].source.clone();
    assert_eq!(source(json!("future")).as_deref(), Some("future"));
    assert_eq!(source(json!(5)), None);
}

/// a check's input version reads when valid; an older check has none and is written as it was; a bad one costs only the field
#[test]
fn a_check_input_version_reads_when_valid() {
    let check = json!({
        "a": "tactic-a", "b": "tactic-b", "type": "Tactic", "nameA": "A", "nameB": "B", "same": false,
        "keep": "tactic-a", "reason": "r", "similarity": 0.97, "checkedAt": "t"
    });
    let second = with(&check, json!({ "b": "tactic-c", "inputVersion": 2 }));
    let bad = with(&check, json!({ "b": "tactic-d", "inputVersion": "x" }));
    let file = read(json!({ "version": 1, "checks": [check, second, bad] }));
    assert_eq!(file.unreadable.checks, [] as [Value; 0]);
    let versions: Vec<_> = file.checks.iter().map(|c| (c.b.as_str(), c.input_version)).collect();
    assert_eq!(versions, [("tactic-b", None), ("tactic-c", Some(2)), ("tactic-d", None)]);
    let written = written(&file);
    assert_eq!(written["checks"][0], check);
    assert_eq!(written["checks"][1], second);
}

/// a file without checks is written exactly as before; a non-list `checks` is kept as an unknown key
#[test]
fn a_file_without_checks_is_written_as_before() {
    let plain = read(json!({ "version": 1, "merges": [], "rejected": [] }));
    assert_eq!(written(&plain).get("checks"), None);
    let odd = read(json!({ "version": 1, "checks": { "not": "a list" } }));
    assert_eq!(odd.checks, []);
    assert_eq!(written(&odd)["checks"], json!({ "not": "a list" }));
}
