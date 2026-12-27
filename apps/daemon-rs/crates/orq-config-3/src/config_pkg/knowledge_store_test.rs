//! Port of packages/config/src/knowledge-store.test.ts. The parsed frontmatter is read as its struct, so its fields are checked too.
use crate::config_pkg::{
    KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA, KnowledgeEntryFrontmatterConfig, KnowledgeEntryLinkState, is_knowledge_entry_id, parse_knowledge_collections_config,
    serialize_knowledge_collections_file,
};
use rt::json::{self, Value};
use serde_json::json;

const AT: &str = "2026-10-23T10:00:00.000Z";

fn collection(overrides: Value) -> Value {
    let mut out = json!({
        "id": "kc_abcdefghij",
        "name": "SEO",
        "description": "Search engines",
        "color": "chart-2",
        "createdAt": AT,
        "updatedAt": AT
    });
    json::spread(out.as_object_mut().unwrap(), &overrides);
    out
}

/// entry ids follow the stored file-name contract
#[test]
fn entry_ids_follow_the_stored_file_name_contract() {
    assert!(is_knowledge_entry_id("ke_abcdefgh2345"));
    assert!(!is_knowledge_entry_id("ke_ABCDEFGH2345"));
    assert!(!is_knowledge_entry_id("ke_abc"));
}

/// collections file: unknown fields, unreadable records and unknown keys survive a rewrite
#[test]
fn collections_file_survives_a_rewrite() {
    let raw = json!({
        "version": 1,
        "future": { "keep": true },
        "collections": [
            collection(json!({ "extraField": 7 })),
            { "id": "not-an-id", "name": "x" },
            collection(json!({ "id": "kc_abcdefgh234", "name": "Too-long id" })),
            collection(json!({ "id": "kc_bbbbbbbbbb", "name": "seo" })), // repeated name (case-insensitive)
            collection(json!({ "id": "kc_abcdefghij", "name": "Other" })), // repeated id
            collection(json!({ "id": "kc_cccccccccc", "name": "Ads", "color": "neon" }))
        ]
    });
    let file = parse_knowledge_collections_config(&raw).unwrap();
    let read: Vec<_> = file.collections.iter().map(|c| (c.id.as_str(), c.name.as_str(), c.color.as_str())).collect();
    assert_eq!(read, [("kc_abcdefghij", "SEO", "chart-2"), ("kc_cccccccccc", "Ads", "neon")]);
    assert_eq!(file.collections[0].extra["extraField"], 7);
    assert_eq!(file.rejected.len(), 4);
    let written = serialize_knowledge_collections_file(&file);
    assert_eq!(written["collections"].as_array().unwrap().len(), 6);
    assert_eq!(written["collections"][1]["color"], "neon");
    assert_eq!(written["future"], json!({ "keep": true }));
    assert_eq!(written["collections"][2], raw["collections"][1]);
}

/// collections file: a bare array reads as version 1; a wrong outer shape throws
#[test]
fn collections_file_a_bare_array_reads_as_version_1() {
    let mut colorless = collection(json!({}));
    json::delete(colorless.as_object_mut().unwrap(), "color");
    let from_array = parse_knowledge_collections_config(&json!([colorless])).unwrap();
    assert_eq!(from_array.collections.len(), 1);
    assert_eq!(from_array.collections[0].color, "chart-1");
    for raw in [json!({ "version": 2, "collections": [] }), json!("nope"), json!({ "collections": {} })] {
        assert!(parse_knowledge_collections_config(&raw).is_err(), "{raw}");
    }
    assert_eq!(parse_knowledge_collections_config(&json!({})).unwrap().collections, []);
}

fn frontmatter(over: Value) -> KnowledgeEntryFrontmatterConfig {
    let mut raw = json!({ "id": "ke_abcdefgh2345", "title": "T", "savedAt": AT, "contentHash": "ab".repeat(32) });
    json::spread(raw.as_object_mut().unwrap(), &over);
    KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA.parse_as(&raw).unwrap()
}

/// entry frontmatter: defaults, tolerated variants, and unknown keys kept
#[test]
fn entry_frontmatter_defaults_and_tolerated_variants() {
    let parsed = frontmatter(json!({ "savedFrom": "session-1", "linkState": "something-new", "author": "", "future": [1, 2] }));
    assert_eq!(parsed.kind, "note");
    assert_eq!(parsed.author, None);
    assert_eq!(parsed.handle, None);
    assert_eq!(json::to_value(&parsed.saved_from), json!({ "by": "agent", "sessionId": "session-1" }));
    assert_eq!(parsed.link_state, KnowledgeEntryLinkState::Pending);
    assert_eq!(parsed.collections, [] as [&str; 0]);
    assert_eq!(parsed.extra["future"], json!([1, 2]));
    // `author` and `handle` are null in the output, not absent.
    let written = json::to_value(&parsed);
    assert_eq!((written.get("author"), written.get("handle")), (Some(&Value::Null), Some(&Value::Null)));
    for bad in [
        json!({ "id": "ke_abcdefgh2345", "title": "T", "savedAt": AT }),
        json!({ "id": "bad", "title": "T", "savedAt": AT, "contentHash": "ab".repeat(32) }),
    ] {
        assert!(KNOWLEDGE_ENTRY_FRONTMATTER_SCHEMA.safe_parse(&bad).is_err(), "{bad}");
    }
}

/// entry frontmatter: savedFrom keeps unknown keys, and an unknown `by` still reads
#[test]
fn entry_frontmatter_saved_from_keeps_unknown_keys() {
    for saved_from in [json!({ "by": "agent", "sessionId": "s-1", "via": "mcp" }), json!({ "by": "workflow", "runId": "run-1" })] {
        assert_eq!(json::to_value(&frontmatter(json!({ "savedFrom": saved_from })).saved_from), saved_from);
    }
}
