//! Port of packages/config/src/tailnet.test.ts
use crate::config_pkg::{StoredTailnetPreview, parse_tailnet_file, serialize_tailnet_file};
use serde_json::json;

/// tailnet.json: records it cannot read and unknown keys survive a rewrite
#[test]
fn tailnet_json_survives_a_rewrite() {
    let at = "2026-11-22T10:00:00.000Z";
    let raw = json!({
        "version": 1,
        "note": "from a newer build",
        "https": { "enabled": true, "port": 10000, "target": "http://127.0.0.1:47831", "updatedAt": at, "mode": "funnel" },
        "previews": {
            "5173": { "port": 5173, "target": "http://127.0.0.1:5173", "threadId": "t1", "createdAt": at },
            "3000": { "port": "3000", "target": 42 },
            "4000": { "port": 4001, "target": "http://127.0.0.1:4001", "createdAt": at }
        }
    });
    let mut file = parse_tailnet_file(&raw).unwrap();
    assert_eq!(file.https.as_ref().unwrap().port, 10000);
    assert_eq!(file.previews.keys().collect::<Vec<_>>(), ["5173"]);
    assert_eq!(file.previews["5173"].thread_id.as_deref(), Some("t1"));

    file.previews.shift_remove("5173");
    let preview =
        StoredTailnetPreview { port: 8080, target: "http://[::1]:8080".into(), created_at: "2026-11-22T11:00:00.000Z".into(), ..Default::default() };
    file.previews.insert("8080".into(), preview);
    let written = serialize_tailnet_file(&file);
    assert_eq!(written["note"], "from a newer build");
    assert_eq!(written["https"]["mode"], "funnel");
    assert_eq!(written["previews"].as_object().unwrap().keys().collect::<Vec<_>>(), ["3000", "4000", "8080"]);

    let unreadable_https = parse_tailnet_file(&json!({ "https": { "enabled": "yes" } })).unwrap();
    assert_eq!(unreadable_https.https, None);
    assert_eq!(serialize_tailnet_file(&unreadable_https)["https"], json!({ "enabled": "yes" }));
    assert!(parse_tailnet_file(&json!({ "version": 2 })).is_err());
}
