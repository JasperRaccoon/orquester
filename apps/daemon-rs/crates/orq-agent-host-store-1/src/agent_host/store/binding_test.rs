//! Port of apps/daemon/src/agent-host/store/binding.test.ts
//!
//! The provider-session binding's merge contract. The whole point of the file is that a write which says nothing about the cursor
//! cannot erase it, so that is what most of this asserts.
use super::{BINDING_FILE_NAME, MergeSessionBindingInput, merge_session_binding};
use crate::agent_host::store::store_testing::default_options;
use crate::agent_host::store::{AgentThreadStore, create_thread_store};
use orq_agent_host_1::agent_host::services::UpsertSessionBindingInput;
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentAdapterId, ProviderSessionBinding, ProviderSessionBindingPatch, ProviderSessionStatus};
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::rc::Rc;

fn base() -> ProviderSessionBinding {
    json::from_value(json!({
        "threadId": "t1",
        "adapter": "claude",
        "adapterKey": "claude",
        "runtimeMode": "approval-required",
        "providerInstanceId": "account:acc1",
        "status": "running",
        "resumeCursor": { "resume": "sess-1" },
        "providerThreadId": "prov-1",
        "lastSeenAt": "2026-09-22T00:00:00.000Z",
    }))
    .unwrap()
}
/// The merge as it is written.
fn merge(existing: Option<&ProviderSessionBinding>, patch: ProviderSessionBindingPatch) -> Value {
    let now = "2026-09-22T01:00:00.000Z";
    json::to_value(&merge_session_binding(MergeSessionBindingInput {
        thread_id: "t1",
        existing,
        patch: &patch,
        fallback_adapter: AgentAdapterId::Claude,
        now,
    }))
}

// mergeSessionBinding

/// an omitted field is UNCHANGED — the rule the cursor exists for
/// (an explicit `undefined` is also unchanged, never a clear: in Rust both are `None`)
#[test]
fn omitted_field_is_unchanged() {
    let next = merge(Some(&base()), ProviderSessionBindingPatch { status: Some(ProviderSessionStatus::Ready), ..Default::default() });
    assert_eq!(next["resumeCursor"], json!({ "resume": "sess-1" }));
    assert_eq!(next["adapterKey"], "claude");
    assert_eq!(next["runtimeMode"], "approval-required");
    assert_eq!(next["providerInstanceId"], "account:acc1");
    assert_eq!(next["providerThreadId"], "prov-1");
    assert_eq!(next["status"], "ready");
}

/// `null` clears, and is distinguishable from an omission
#[test]
fn null_clears() {
    let patch = ProviderSessionBindingPatch {
        resume_cursor: Some(Value::Null),
        adapter_key: Some(None),
        runtime_mode: Some(None),
        provider_instance_id: Some(None),
        provider_thread_id: Some(None),
        ..Default::default()
    };
    let next = merge(Some(&base()), patch);
    for field in ["resumeCursor", "adapterKey", "runtimeMode", "providerInstanceId", "providerThreadId"] {
        assert_eq!(next.get(field), Some(&Value::Null), "{field}");
    }
}

/// a first write with no existing binding takes the fallback adapter and null defaults
#[test]
fn first_write_takes_the_defaults() {
    let next = merge(None, ProviderSessionBindingPatch { resume_cursor: Some(json!({ "resume": "fresh" })), ..Default::default() });
    assert_eq!(next["adapter"], "claude");
    assert_eq!(next["adapterKey"], Value::Null);
    assert_eq!(next["status"], "stopped");
    assert_eq!(next["resumeCursor"], json!({ "resume": "fresh" }));
}

/// an absent cursor is stored as null, never as undefined
#[test]
fn absent_cursor_is_stored_as_null() {
    let next = merge(None, ProviderSessionBindingPatch { status: Some(ProviderSessionStatus::Starting), ..Default::default() });
    assert_eq!(next.get("resumeCursor"), Some(&Value::Null));
}

/// `lastSeenAt` is always the write's own stamp
#[test]
fn last_seen_at_is_the_writes_own_stamp() {
    assert_eq!(merge(Some(&base()), ProviderSessionBindingPatch::default())["lastSeenAt"], "2026-09-22T01:00:00.000Z");
}

// the store's binding file (rollback boundary)

fn open(root: &TempDir) -> Rc<dyn AgentThreadStore> {
    create_thread_store(default_options(root))
}
fn root() -> TempDir {
    temp_dir("orq-binding-")
}
fn binding_path(root: &TempDir) -> String {
    root.join(&format!("threads/t1/{BINDING_FILE_NAME}"))
}
async fn try_upsert(store: &Rc<dyn AgentThreadStore>, patch: ProviderSessionBindingPatch) -> rt::Result<ProviderSessionBinding> {
    let input = UpsertSessionBindingInput { thread_id: "t1".to_owned(), adapter: AgentAdapterId::Claude, patch };
    store.upsert_session_binding(input).await
}
async fn upsert(store: &Rc<dyn AgentThreadStore>, patch: ProviderSessionBindingPatch) {
    try_upsert(store, patch).await.unwrap();
}
fn cursor_patch() -> ProviderSessionBindingPatch {
    ProviderSessionBindingPatch { resume_cursor: Some(json!({ "resume": "sess-1" })), ..Default::default() }
}

/// round-trips a cursor through disk and merges the next write field-wise
#[rt::test]
async fn cursor_round_trips_and_merges_field_wise() {
    let root = root();
    let patch = ProviderSessionBindingPatch { adapter_key: Some(Some("claude".into())), status: Some(ProviderSessionStatus::Running), ..cursor_patch() };
    upsert(&open(&root), patch).await;
    // A second store reads what the first wrote: no in-memory shortcut.
    let reader = open(&root);
    let loaded = reader.load_binding("t1").await.unwrap().unwrap();
    assert_eq!(loaded.resume_cursor, json!({ "resume": "sess-1" }));
    assert_eq!(loaded.adapter_key.as_deref(), Some("claude"));
    // A status-only write must not take the cursor with it.
    upsert(&reader, ProviderSessionBindingPatch { status: Some(ProviderSessionStatus::Stopped), ..Default::default() }).await;
    let after = json::to_value(&open(&root).load_binding("t1").await.unwrap());
    assert_eq!(after["resumeCursor"], json!({ "resume": "sess-1" }));
    assert_eq!(after["status"], "stopped");
}

/// a binding that does not decode reads as absent, never as an error
#[rt::test]
async fn undecodable_binding_reads_as_absent() {
    let root = root();
    upsert(&open(&root), cursor_patch()).await;
    sync::write_file(&binding_path(&root), "{ not json").unwrap();
    let reader = open(&root);
    assert_eq!(reader.load_binding("t1").await.unwrap(), None);
    assert_eq!(reader.thread_error("t1"), None, "an unreadable binding never errors the thread");
}

/// a binding that cannot be read is read again, and no write replaces it meanwhile
#[rt::test]
async fn unreadable_binding_is_read_again() {
    let root = root();
    upsert(&open(&root), cursor_patch()).await;
    // A directory in the file's place: every read of it fails, whoever runs the test.
    let file = binding_path(&root);
    let aside = format!("{file}.aside");
    sync::rename(&file, &aside).unwrap();
    sync::mkdir(&file, Default::default()).unwrap();
    let reader = open(&root);
    let running = || ProviderSessionBindingPatch { status: Some(ProviderSessionStatus::Running), ..Default::default() };
    assert!(reader.load_binding("t1").await.unwrap_err().message().contains("EISDIR"));
    assert!(try_upsert(&reader, running()).await.unwrap_err().message().contains("EISDIR"));
    sync::rmdir(&file).unwrap();
    sync::rename(&aside, &file).unwrap();
    assert_eq!(try_upsert(&reader, running()).await.unwrap().resume_cursor, json!({ "resume": "sess-1" }));
}

/// a thread with no binding file reads as null
#[rt::test]
async fn missing_binding_reads_as_none() {
    let root = root();
    assert_eq!(open(&root).load_binding("never-written").await.unwrap(), None);
}

/// deleting the thread takes its binding with it
#[rt::test]
async fn deleting_the_thread_takes_its_binding() {
    let root = root();
    let store = open(&root);
    upsert(&store, cursor_patch()).await;
    store.delete_thread("t1").await.unwrap();
    assert_eq!(store.load_binding("t1").await.unwrap(), None);
    assert!(!sync::exists(&binding_path(&root)));
}
