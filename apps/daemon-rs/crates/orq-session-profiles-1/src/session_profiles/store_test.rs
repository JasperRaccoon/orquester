//! What store.test.ts (ported in `orq-session-profiles-3`) leaves out.
use super::*;
use rt::testing::temp_dir;
use serde_json::json;

fn draft(value: Value) -> SessionProfileItemDraft {
    json::from_value(value).unwrap()
}

/// An edit keeps an item's unknown keys, but none of another kind's own (`without(existing, ["mcp", "hook", "plugin", "description"])`).
#[rt::test]
async fn an_edit_drops_another_kinds_keys_and_keeps_the_unknown_ones() {
    let appdir = temp_dir("orq-session-profiles-");
    let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: appdir.path().to_owned(), ..Default::default() });
    let profile = store.create(CreateStoredProfileInput { name: "Dev".into(), ..Default::default() }).await.unwrap();
    let id = profile.manifest.id;
    let command = json!({ "kind": "command", "document": { "name": "review", "frontmatter": { "description": "Reviews." }, "body": "Do it.\n" } });
    let item_id = store.create_item(&id, "1", draft(command.clone())).await.unwrap().item_id;

    let file = profile_layout(&profile.dir).manifest;
    let mut manifest = json::parse(&fs::read_file_to_string(&file).await.unwrap()).unwrap();
    let keys = |item: &Value| item.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(",");
    assert_eq!(keys(&manifest["items"][0]), "id,enabled,agents,createdAt,updatedAt,kind,name,description", "as its literal has them");
    for (key, value) in [("mcp", json!({ "x": 1 })), ("hook", json!(2)), ("plugin", json!(null)), ("future", json!([3]))] {
        manifest["items"][0][key] = value;
    }
    fs::write_file(&file, json::stringify(&manifest)).await.unwrap();

    store.update_item(&id, &item_id, "2", draft(command)).await.unwrap();
    let after = json::parse(&fs::read_file_to_string(&file).await.unwrap()).unwrap();
    let item = after["items"][0].as_object().unwrap();
    assert_eq!(item["future"], json!([3]));
    assert_eq!(keys(&after["items"][0]), "id,name,enabled,agents,createdAt,updatedAt,kind,future,description", "read by the schema, then edited");
    for key in ["mcp", "hook", "plugin"] {
        assert!(!item.contains_key(key), "{key}");
    }
}
