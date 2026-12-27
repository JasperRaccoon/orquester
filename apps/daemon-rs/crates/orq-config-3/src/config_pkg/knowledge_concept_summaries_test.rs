//! Port of packages/config/src/knowledge-concept-summaries.test.ts
use crate::config_pkg::{knowledge_concept_summaries_path, read_knowledge_concept_summaries_file, serialize_knowledge_concept_summaries_file};
use rt::json::{self, Value};
use serde_json::json;

/// the concept summaries file sits in the plugin dir
#[test]
fn the_concept_summaries_file_sits_in_the_plugin_dir() {
    assert_eq!(knowledge_concept_summaries_path("/app", None), "/app/daemon/plugins/knowledge-graph/concept-summaries.json");
}

fn record(concept_id: &str, extra: Value) -> Value {
    let mut record = json!({
        "conceptId": concept_id,
        "hash": "h",
        "members": [{ "id": "ke_a", "contentHash": "ca", "future": 1 }, { "id": "ke_b", "contentHash": "cb" }],
        "inputs": ["ke_a", "ke_b"],
        "text": "Warming up a new account before posting.",
        "positions": [{ "entryId": "ke_a", "claim": "First video after 1–2 days." }],
        "writtenAt": "t"
    });
    json::spread(record.as_object_mut().unwrap(), &extra);
    record
}

/// records read tolerantly; unreadable ones, unknown fields and keys survive a rewrite
#[test]
fn records_read_tolerantly_and_survive_a_rewrite() {
    let raw = json!({
        "version": 1,
        "summaries": [
            record("tactic-warmup", json!({ "extra": true })),
            record("tactic-warmup", json!({ "text": "a second record of the same concept" })),
            record("tactic-empty", json!({ "members": [] })),
            record("tactic-old", json!({ "writtenAt": 5 })),
            { "conceptId": "tactic-broken" }
        ],
        "future": [1]
    });
    let file = read_knowledge_concept_summaries_file(&raw);
    let read: Vec<_> = file.summaries.iter().map(|s| (s.concept_id.as_str(), s.written_at.as_str())).collect();
    assert_eq!(read, [("tactic-warmup", "t"), ("tactic-old", "")]);
    assert_eq!(file.summaries[0].extra["extra"], true);
    assert_eq!(file.summaries[0].members[0].extra["future"], 1);
    assert_eq!(file.unreadable.len(), 3);
    assert!(!file.read_only);
    let written = json::parse(&serialize_knowledge_concept_summaries_file(&file)).unwrap();
    assert_eq!(written["summaries"].as_array().unwrap().len(), 5);
    assert_eq!(written["future"], json!([1]));
}

/// a newer version is read-only; anything but an object is empty
#[test]
fn a_newer_version_is_read_only_and_a_non_object_is_empty() {
    assert!(read_knowledge_concept_summaries_file(&json!({ "version": 2, "summaries": [] })).read_only);
    for raw in [json!([]), json!("x"), json!({ "version": 1 })] {
        assert_eq!(read_knowledge_concept_summaries_file(&raw).summaries, []);
    }
}
