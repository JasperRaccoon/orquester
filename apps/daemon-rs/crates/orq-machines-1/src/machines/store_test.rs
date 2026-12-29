//! `machines.json` on disk: the TypeScript suite reaches it only through the registry.
use super::*;
use rt::console::silent;
use rt::testing::{TempDir, temp_dir};
use rt::{fs, json, re};

fn store(dir: &TempDir) -> Rc<MachinePolicyStore> {
    MachinePolicyStore::new(MachinePolicyStoreOptions { path: dir.join("machines.json"), logger: Some(silent()) })
}
async fn hide(store: &MachinePolicyStore, id: &str) -> Result<()> {
    let change = |records: &mut IndexMap<String, StoredMachine>| {
        records.entry(id.to_owned()).or_default().visibility = Some("hidden".into());
        true
    };
    store.update(change).await
}

#[rt::test]
async fn what_this_build_cannot_read_survives_a_rewrite() {
    let dir = temp_dir("orq-machines-store-");
    dir.write(
        "machines.json",
        r#"{"later":{"a":1},"version":1,"machines":{"ts:odd":{"visibility":7},"ts:a":{"visibility":"ask","later":[1],"ssh":{"user":"u","later":true}}}}"#,
    );
    let store = store(&dir);
    store.load().await;
    assert_eq!(store.all().keys().collect::<Vec<_>>(), ["ts:odd", "ts:a"]);
    hide(&store, "ts:a").await.unwrap();
    hide(&store, "ts:b").await.unwrap();
    let file = json::parse(&fs::read_file_to_string(&dir.join("machines.json")).await.unwrap()).unwrap();
    let kept = serde_json::json!({
        "later": { "a": 1 },
        "version": 1,
        "machines": {
            "ts:odd": { "visibility": 7 },
            "ts:a": { "visibility": "hidden", "ssh": { "user": "u", "later": true }, "later": [1] },
            "ts:b": { "visibility": "hidden" }
        }
    });
    assert_eq!(file, kept);
    assert_eq!(fs::stat(&dir.join("machines.json")).await.unwrap().mode & 0o777, 0o600);
}

#[rt::test]
async fn a_corrupt_file_is_moved_aside_and_nothing_is_written_over_it() {
    let dir = temp_dir("orq-machines-store-");
    dir.write("machines.json", "{oops");
    let store = store(&dir);
    assert!(hide(&store, "ts:a").await.is_err(), "nothing is written before the file was read");
    store.load().await;
    let refused = hide(&store, "ts:a").await.unwrap_err();
    assert!(refused.downcast_ref::<MachineStoreError>().is_some_and(|error| error.read_only));
    let names = fs::readdir(&dir).await.unwrap();
    assert!(names.len() == 1 && re!(r"^machines\.json\.corrupt-\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-\d{3}Z$").test(&names[0]), "{names:?}");
    let detail = "not JSON: Expected property name or '}' in JSON at position 1 (line 1 column 2)";
    let reason = format!("machines.json was corrupt ({detail}) and was moved to {}", dir.join(&names[0]));
    assert_eq!(refused.message(), format!("Machine settings can't be saved: {reason}. Fix or remove the file and restart Orquester."));
    assert_eq!(fs::read_file_to_string(&dir.join(&names[0])).await.unwrap(), "{oops");
    assert!(store.all().is_empty());
}
