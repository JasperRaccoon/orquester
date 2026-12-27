//! Port of packages/config/src/knowledge-cluster-labels.test.ts
use crate::config_pkg::{knowledge_cluster_labels_path, read_knowledge_cluster_labels_file, serialize_knowledge_cluster_labels_file};
use rt::json;
use serde_json::json;

/// the cluster labels file sits in the plugin dir
#[test]
fn the_cluster_labels_file_sits_in_the_plugin_dir() {
    assert_eq!(knowledge_cluster_labels_path("/app", None), "/app/daemon/plugins/knowledge-graph/cluster-labels.json");
}

/// records read tolerantly; unreadable ones, unknown fields and keys survive a rewrite
#[test]
fn records_read_tolerantly_and_survive_a_rewrite() {
    let raw = json!({
        "version": 1,
        "labels": [
            { "key": "k1", "members": ["ke_a", "ke_b", "ke_c"], "label": "App Store review", "labeledAt": "t", "extra": true },
            { "key": "k1", "members": ["ke_x"], "label": "Duplicate key" },
            { "key": "k2", "members": [], "label": "No members" },
            { "key": "k3", "members": ["ke_d"], "label": "Paywall pricing", "labeledAt": 5 }
        ],
        "future": [1]
    });
    let file = read_knowledge_cluster_labels_file(&raw);
    let read: Vec<_> = file.labels.iter().map(|l| (l.key.as_str(), l.label.as_str(), l.labeled_at.as_str())).collect();
    assert_eq!(read, [("k1", "App Store review", "t"), ("k3", "Paywall pricing", "")]);
    assert_eq!(file.labels[0].extra["extra"], true);
    assert_eq!(file.unreadable.len(), 2);
    assert!(!file.read_only);
    let written = json::parse(&serialize_knowledge_cluster_labels_file(&file)).unwrap();
    assert_eq!(written["labels"].as_array().unwrap().len(), 4);
    assert_eq!(written["future"], json!([1]));
}

/// a newer version is read-only; anything but an object is empty
#[test]
fn a_newer_version_is_read_only_and_a_non_object_is_empty() {
    assert!(read_knowledge_cluster_labels_file(&json!({ "version": 2, "labels": [] })).read_only);
    for raw in [json!([]), json!("x"), json!({ "version": 1 })] {
        assert_eq!(read_knowledge_cluster_labels_file(&raw).labels, []);
    }
}
