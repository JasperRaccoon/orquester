//! Port of packages/config/src/knowledge-concept-families.test.ts
use crate::config_pkg::{knowledge_concept_families_path, read_knowledge_concept_families_file, serialize_knowledge_concept_families_file};
use rt::json::{self, Value};
use serde_json::json;

/// the concept families file sits in the plugin dir
#[test]
fn the_concept_families_file_sits_in_the_plugin_dir() {
    assert_eq!(knowledge_concept_families_path("/app", None), "/app/daemon/plugins/knowledge-graph/concept-families.json");
}

fn record(family_id: &str, extra: Value) -> Value {
    let mut record = json!({
        "familyId": family_id,
        "concepts": ["tactic-warm-48", "tactic-warm-3"],
        "hash": "h",
        "members": [{ "id": "ke_a", "contentHash": "ca", "future": 1 }, { "id": "ke_b", "contentHash": "cb" }],
        "inputs": ["ke_a", "ke_b"],
        "attributed": ["ke_b"],
        "name": "Warm-up length before the first post",
        "text": "How long a new account is used normally before it posts.",
        "positions": [{ "entryId": "ke_a", "claim": "48 hours." }],
        "writtenAt": "t"
    });
    json::spread(record.as_object_mut().unwrap(), &extra);
    record
}

/// family records read tolerantly; unreadable ones, unknown fields and keys survive a rewrite
#[test]
fn family_records_read_tolerantly_and_survive_a_rewrite() {
    let mut old = record("family-old", json!({ "writtenAt": 5 }));
    json::delete(old.as_object_mut().unwrap(), "attributed");
    let raw = json!({
        "version": 1,
        "families": [
            record("family-warm", json!({ "extra": true })),
            record("family-warm", json!({ "name": "a second record of the same family" })),
            record("family-one", json!({ "concepts": ["tactic-alone"] })),
            record("family-noname", json!({ "name": "" })),
            old,
            { "familyId": "family-broken" }
        ],
        "future": [1]
    });
    let file = read_knowledge_concept_families_file(&raw);
    let read: Vec<_> = file.families.iter().map(|f| (f.family_id.as_str(), f.written_at.as_str(), f.attributed.clone())).collect();
    assert_eq!(read, [("family-warm", "t", Some(vec!["ke_b".to_owned()])), ("family-old", "", None)]);
    assert_eq!(file.families[0].extra["extra"], true);
    assert_eq!(file.families[0].members[0].extra["future"], 1);
    assert_eq!(file.unreadable.len(), 4);
    assert!(!file.read_only);
    let written = json::parse(&serialize_knowledge_concept_families_file(&file)).unwrap();
    assert_eq!(written["families"].as_array().unwrap().len(), 6);
    assert_eq!(written["future"], json!([1]));
}

/// a newer version is read-only; anything but an object is empty
#[test]
fn a_newer_version_is_read_only_and_a_non_object_is_empty() {
    assert!(read_knowledge_concept_families_file(&json!({ "version": 2, "families": [] })).read_only);
    for raw in [json!([]), json!("x"), json!({ "version": 1 })] {
        assert_eq!(read_knowledge_concept_families_file(&raw).families, []);
    }
}
