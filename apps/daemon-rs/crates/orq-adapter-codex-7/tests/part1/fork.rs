//! Port of apps/daemon/src/agent-host/adapters/codex/fork.test.ts
//!
//! Thread lineage, Codex's native fork (spec 2026-10-14 §6): `thread/fork` through the last kept turn, on a short-lived app-server, against the
//! mock server the session tests use.
use crate::support::{Cleanups, methods, params};
use orq_adapter_codex_6::agent_host::adapters::codex::fork::{ForkCodexThreadInput, codex_thread_id_of, fork_codex_thread};
use orq_adapter_codex_7::agent_host::adapters::codex::testing::{MockCodexServer, MockConfig, create_fake_context};
use rt::os::tmpdir;
use serde_json::json;

async fn fork(mock: &MockCodexServer, source: &str, last_turn_id: &str) -> rt::Result<String> {
    let env = [("PATH".to_owned(), rt::env::get("PATH").unwrap_or_default()), ("HOME".to_owned(), tmpdir())];
    fork_codex_thread(ForkCodexThreadInput {
        bin: mock.bin.clone(),
        env: env.into_iter().collect(),
        cwd: tmpdir(),
        source_codex_thread_id: source.to_owned(),
        last_turn_id: last_turn_id.to_owned(),
        logger: create_fake_context(|_| {}).context.logger,
        spawn: None,
    })
    .await
}

/// asks for thread/fork through the last kept turn and answers the new thread
#[rt::test]
async fn asks_for_a_fork_through_the_last_kept_turn() {
    let mut cleanups = Cleanups::default();
    let mock = cleanups.server(MockConfig { fork_thread_id: Some("forked-1".to_owned()), ..Default::default() });
    assert_eq!(fork(&mock, "source-1", "turn-2").await.unwrap(), "forked-1");
    let expected = json!({ "threadId": "source-1", "lastTurnId": "turn-2", "cwd": tmpdir(), "excludeTurns": true, "deferGoalContinuation": true });
    assert_eq!(params(&mock, "thread/fork"), expected);
    let worked = methods(&mock).iter().any(|method| ["thread/resume", "thread/start", "turn/start"].contains(&&**method));
    assert!(!worked, "a fork never resumes the source or starts work in its short-lived process");
    cleanups.run().await;
}

/// starts no MCP server in its short-lived process: every server the config defines is switched off
#[rt::test]
async fn starts_no_mcp_server_in_its_short_lived_process() {
    let mut cleanups = Cleanups::default();
    let servers = json!({ "orquester_remote": { "url": "http://127.0.0.1:47831/mcp" }, "dot.ted": { "command": "x" } });
    let mock = cleanups.server(MockConfig {
        fork_thread_id: Some("forked-2".to_owned()),
        mcp_servers: servers.as_object().cloned(),
        ..Default::default()
    });
    fork(&mock, "source-1", "turn-2").await.unwrap();
    let expected = json!({ "mcp_servers": { "orquester_remote": { "enabled": false }, "dot.ted": { "enabled": false } } });
    assert_eq!(params(&mock, "thread/fork")["config"], expected);
    cleanups.run().await;
}

/// rejects with the provider's refusal
#[rt::test]
async fn rejects_with_the_providers_refusal() {
    let mut cleanups = Cleanups::default();
    let mock = cleanups.server(MockConfig { fail_fork: Some(true), ..Default::default() });
    let error = fork(&mock, "gone", "turn-1").await.unwrap_err();
    assert!(error.message().contains("no rollout found"), "{error}");
    cleanups.run().await;
}

/// reads the source thread off a cursor, or nothing
#[test]
fn reads_the_source_thread_off_a_cursor_or_nothing() {
    assert_eq!(codex_thread_id_of(Some(&json!({ "threadId": "abc-1" }))).as_deref(), Some("abc-1"));
    assert_eq!(codex_thread_id_of(None), None);
    for cursor in [
        json!(null),
        json!({}),
        json!({ "threadId": "" }),
        json!({ "threadId": 42 }),
        json!("abc"),
        json!([]),
        json!({ "threadId": "../../etc/passwd" }),
        json!({ "threadId": "-flag" }),
        json!({ "threadId": "x".repeat(257) }),
    ] {
        assert_eq!(codex_thread_id_of(Some(&cursor)), None, "{cursor}");
    }
}
