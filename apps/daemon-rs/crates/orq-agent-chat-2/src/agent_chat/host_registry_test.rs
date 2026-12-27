//! Port of apps/daemon/src/agent-chat/host-registry.test.ts
//!
//! Host updates (spec 2026-11-01 P2.2): the registry is tolerant like every persisted store: a rewrite by this daemon keeps what a
//! newer one recorded.
use super::*;
use rt::testing::temp_dir;
use serde_json::json;

#[rt::test]
async fn a_rewrite_keeps_unknown_fields_and_entries_it_cannot_parse_as_they_were() {
    let dir = temp_dir("orq-host-registry-");
    let path = dir.join("daemon/agent-hosts.json");
    assert_eq!(read_host_registry(&path).await.unwrap(), None, "no file: the single-host layout");

    let future = json!({ "generation": 7, "role": "draining", "note": "a newer daemon's role" });
    let source = dir.write(
        "agent-hosts.json",
        json::stringify(&json!({
            "version": 3,
            "hosts": [
                { "generation": 0, "role": "retiring", "ownedThreadIds": ["t-1"], "futureField": { "x": 1 } },
                future,
                "garbage",
            ],
        })),
    );
    let mut registry = read_host_registry(&source).await.unwrap().unwrap();
    assert_eq!(registry.entries.iter().map(|entry| entry.generation).collect::<Vec<_>>(), [0], "only what it understands is live");

    for entry in &mut registry.entries {
        entry.owned_thread_ids = Some(vec![]);
    }
    write_host_registry(&path, &registry).await.unwrap();
    let written: Value = json::parse(&fs::read_file_to_string(&path).await.unwrap()).unwrap();
    assert_eq!(written["version"], 3);
    assert_eq!(
        written["hosts"],
        json!([{ "generation": 0, "role": "retiring", "ownedThreadIds": [], "futureField": { "x": 1 } }, future, "garbage"])
    );
    assert_eq!(fs::stat(&path).await.unwrap().mode & 0o777, 0o600);
}

#[rt::test]
async fn a_file_that_is_not_a_registry_is_unreadable_not_missing() {
    let dir = temp_dir("orq-host-registry-");
    let path = dir.write("agent-hosts.json", "{ not json");
    assert!(read_host_registry(&path).await.unwrap_err().is::<HostRegistryUnreadableError>());
}
