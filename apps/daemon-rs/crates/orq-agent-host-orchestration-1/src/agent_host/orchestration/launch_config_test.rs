//! Port of apps/daemon/src/agent-host/orchestration/launch-config.test.ts
use super::*;
use rt::testing::{TempDir, temp_dir};

const FILE: &str = "threads/t1/launch.json";

fn dir() -> TempDir {
    temp_dir("launch-config-")
}

fn record(entries: &[(&str, &str)]) -> Option<IndexMap<String, String>> {
    Some(entries.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect())
}

fn list(items: &[&str]) -> Option<Vec<String>> {
    Some(items.iter().map(|item| (*item).to_owned()).collect())
}

fn at_home(home: &str) -> ThreadLaunchConfig {
    ThreadLaunchConfig { home_path: Some(home.to_owned()), ..Default::default() }
}

/// "keeps only well-formed persisted fields and drops the empty ones"
#[rt::test]
async fn keeps_only_well_formed_fields() {
    let dir = dir();
    let store = create_file_launch_config_store(dir.path());
    let written = json!({
        "launchEnv": { "ANTHROPIC_AUTH_TOKEN": "tok", "BAD": 7, "": "x" },
        "unsetEnv": ["ANTHROPIC_API_KEY", 42],
        "homePath": "/home/acc",
        "proxyRefId": "claudex",
        "extra": "ignored"
    });
    dir.write(FILE, written.to_string());
    let kept = ThreadLaunchConfig {
        launch_env: record(&[("ANTHROPIC_AUTH_TOKEN", "tok")]),
        unset_env: list(&["ANTHROPIC_API_KEY"]),
        ..at_home("/home/acc")
    };
    assert_eq!(store.load("t1").await.unwrap(), Some(kept));
    dir.write(FILE, r#"{"launchEnv":{},"unsetEnv":[]}"#);
    assert_eq!(store.load("t1").await.unwrap(), Some(ThreadLaunchConfig::default()));
    for malformed in [r#""nope""#, "null"] {
        dir.write(FILE, malformed);
        assert_eq!(store.load("t1").await.unwrap(), None);
    }
}

/// "round-trips launcher credentials, keyed server and profile through a private file and a fresh store"
#[rt::test]
async fn round_trips_through_a_private_file() {
    let dir = dir();
    let store = create_file_launch_config_store(dir.path());
    assert_eq!(store.load("t1").await.unwrap(), None, "a thread with no file has no config");

    let config = ThreadLaunchConfig {
        launch_env: record(&[("ANTHROPIC_AUTH_TOKEN", "tok")]),
        unset_env: list(&["ANTHROPIC_API_KEY"]),
        server_pool: Some(HostThreadServerPool {
            key: "profile-a".into(),
            env: record(&[("XDG_CONFIG_HOME", "/profiles/a/xdg"), ("OPENCODE_CONFIG_DIR", "/profiles/a/opencode")]),
            unset_env: list(&["OPENCODE_DISABLE_CLAUDE_CODE"]),
        }),
        profile: Some(HostThreadProfile { profile_id: "p1".into(), revision: "3".into(), prepared_dir: "/prepared/p1/codex/acc1".into() }),
        ..at_home("/home/acc")
    };
    store.save("t1", &config).await.unwrap();
    // A launcher env can carry a credential, so it is as sensitive as the appdir.
    assert_eq!(fs::stat(&dir.join(FILE)).await.unwrap().mode & 0o777, 0o600);

    let reread = create_file_launch_config_store(dir.path());
    assert_eq!(reread.load("t1").await.unwrap(), Some(config));
    reread.remove("t1").await.unwrap();
    reread.remove("t1").await.unwrap();
    assert_eq!(reread.load("t1").await.unwrap(), None, "removed, and nothing to remove is fine");
}

/// "degrades to no launcher env on an unreadable file rather than failing the thread"
#[rt::test]
async fn degrades_to_no_launcher_env_on_an_unreadable_file() {
    let dir = dir();
    dir.write(FILE, "{not json");
    assert_eq!(create_file_launch_config_store(dir.path()).load("t1").await.unwrap(), None);
}

/// "keeps a well-formed spec's valid entries and drops a spec without a key"
#[rt::test]
async fn keeps_a_keyed_servers_valid_entries_and_drops_one_without_a_key() {
    let dir = dir();
    let store = create_file_launch_config_store(dir.path());
    let pool = |env, unset_env| {
        let server_pool = Some(HostThreadServerPool { key: "k".into(), env, unset_env });
        Some(ThreadLaunchConfig { server_pool, ..Default::default() })
    };
    let written = json!({ "serverPool": { "key": "k", "env": { "GOOD": "v", "BAD": 1, "": "x" }, "unsetEnv": ["U", 3, ""], "extra": true } });
    dir.write(FILE, written.to_string());
    assert_eq!(store.load("t1").await.unwrap(), pool(record(&[("GOOD", "v")]), list(&["U"])));
    dir.write(FILE, json!({ "serverPool": { "key": "k", "env": {}, "unsetEnv": [] } }).to_string());
    assert_eq!(store.load("t1").await.unwrap(), pool(None, None));
    for malformed in [json!({ "env": { "A": "1" } }), json!({ "key": "" }), json!({ "key": 7 }), json!("k"), Value::Null] {
        dir.write(FILE, json!({ "homePath": "/h", "serverPool": malformed }).to_string());
        assert_eq!(store.load("t1").await.unwrap(), Some(at_home("/h")), "{malformed}");
    }
}

/// "marks a profile that does not read as unreadable — never drops it to Global — and keeps the mark on a rewrite"
#[rt::test]
async fn marks_an_unreadable_profile_and_keeps_the_mark_on_a_rewrite() {
    const PREPARED: &str = "/appdir/session-profiles/prepared/p1/codex/acc1";
    let dir = dir();
    let store = create_file_launch_config_store(dir.path());
    let unreadable = Some(ThreadLaunchConfig { profile_unreadable: true, ..at_home("/h") });
    for malformed in [
        json!({ "profileId": "p1", "revision": "3", "preparedDir": "relative/dir" }),
        json!({ "profileId": "p1", "revision": "", "preparedDir": PREPARED }),
        json!({ "profileId": "", "revision": "3", "preparedDir": PREPARED }),
        json!({ "profileId": "p1", "revision": 3, "preparedDir": PREPARED }),
        json!({ "profileId": "p1" }),
        json!({}),
        json!([]),
        json!("p1"),
        json!(7),
    ] {
        dir.write(FILE, json!({ "homePath": "/h", "profile": malformed }).to_string());
        assert_eq!(store.load("t1").await.unwrap(), unreadable, "{malformed}");
    }
    // A rolled-back switch writes the loaded config back: the mark survives it.
    store.save("t1", &store.load("t1").await.unwrap().unwrap()).await.unwrap();
    assert_eq!(store.load("t1").await.unwrap(), unreadable);
    dir.write(FILE, json!({ "homePath": "/h", "profile": null }).to_string());
    assert_eq!(store.load("t1").await.unwrap(), Some(at_home("/h")), "an explicit null is Global");
    dir.write(FILE, json!({ "profile": { "profileId": "p1", "revision": "3", "preparedDir": PREPARED, "extra": true } }).to_string());
    let profile = Some(HostThreadProfile { profile_id: "p1".into(), revision: "3".into(), prepared_dir: PREPARED.into() });
    assert_eq!(store.load("t1").await.unwrap(), Some(ThreadLaunchConfig { profile, ..Default::default() }), "extra fields are dropped");
}
