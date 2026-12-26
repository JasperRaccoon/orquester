//! Port of apps/daemon/src/session-profiles/manifest.test.ts
use super::*;
use rt::testing::temp_dir;
use serde_json::json;

fn manifest(changes: Value) -> Value {
    let mut manifest = json!({
        "schema": 1,
        "profileId": "p1",
        "revision": "4",
        "agent": "codex",
        "accountKey": "acc-1",
        "preparedAt": "2026-10-18T12:00:00.000Z",
        "agentSection": { "codexHome": "/x", "future": [1] },
    });
    json::spread(manifest.as_object_mut().unwrap(), &changes);
    manifest
}

fn parsed(changes: Value) -> PreparedManifest {
    parse_prepared_manifest(&manifest(changes)).unwrap()
}

const EXPECTED: ExpectedPreparedManifest<'static> = ExpectedPreparedManifest { profile_id: "p1", revision: "4" };

/// round-trips through the file, 0600, unknown fields kept
#[rt::test]
async fn round_trips_through_the_file() {
    let dir = temp_dir("orq-prepared-");
    write_prepared_manifest(&dir, &parsed(json!({ "futureEnvelope": true }))).await.unwrap();
    assert_eq!(fs::stat(&dir.join(PREPARED_MANIFEST_FILE)).await.unwrap().mode & 0o777, 0o600);
    let read = read_prepared_manifest::<CodexPreparedSection>(&dir, EXPECTED).await.unwrap();
    assert_eq!(json::to_value(&read.agent_section), json!({ "codexHome": "/x", "future": [1] }));
    assert_eq!(read.extra["futureEnvelope"], true);
    assert_eq!(PreparedManifest::from(read).agent(), SessionProfileAgentId::Codex);
    assert!(!fs::read_file_to_string(&dir.join(PREPARED_MANIFEST_FILE)).await.unwrap().contains(".tmp"));
}

/// fails a launch whose prepared dir is missing, unreadable, or for another profile, revision or agent
#[rt::test]
async fn fails_a_launch_whose_prepared_dir_is_not_the_one_asked_for() {
    let dir = temp_dir("orq-prepared-");
    let refused = async |expected: ExpectedPreparedManifest<'_>| {
        let error = read_prepared_manifest::<CodexPreparedSection>(&dir, expected).await.unwrap_err();
        assert!(error.is::<PreparedManifestError>());
        error.message().to_owned()
    };
    refused(EXPECTED).await;
    dir.write(PREPARED_MANIFEST_FILE, "{nope");
    assert!(refused(EXPECTED).await.contains("not valid JSON"));
    write_prepared_manifest(&dir, &parsed(json!({}))).await.unwrap();
    assert!(refused(ExpectedPreparedManifest { revision: "5", ..EXPECTED }).await.contains("another version"));
    assert!(refused(ExpectedPreparedManifest { profile_id: "p2", ..EXPECTED }).await.contains("another version"));
    let error = read_prepared_manifest::<GrokPreparedSection>(&dir, EXPECTED).await.unwrap_err();
    assert!(error.message().contains("for codex, not grok"));
}

/// refuses an unknown schema or agent
#[test]
fn refuses_an_unknown_schema_or_agent() {
    for changes in [json!({ "schema": 2 }), json!({ "agent": "cursor" }), json!({ "agentSection": "x" })] {
        parse_prepared_manifest(&manifest(changes)).unwrap_err();
    }
}
