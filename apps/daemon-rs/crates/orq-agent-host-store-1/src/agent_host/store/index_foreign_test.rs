//! Port of apps/daemon/src/agent-host/store/index.foreign.test.ts
//!
//! Host updates (spec 2026-11-01 P2.3 R16, R18): the store beside another host. Its sweeps never touch a thread that host serves, a retiring
//! host sweeps nothing, and a thread of another host is read without a write (no torn tail cut, no cache entry) for a fork that reads its
//! parent.
use super::store_testing::{append, created, default_options, events_path_of, head_of, read, read_json, seqs};
use super::{AgentThreadStore, SweepScope, ThreadStoreOptions, create_thread_store};
use orq_agent_host_1::agent_host::services::PruneAttachmentsInput;
use orq_api_agent_chat_13::api_pkg::agent_chat::{CommandReceipt, CommandReceiptStatus};
use rt::fs::{FileTime, sync};
use rt::testing::{TempDir, temp_dir};
use rt::time;
use std::cell::Cell;
use std::rc::Rc;

fn temp_root() -> TempDir {
    temp_dir("orq-agent-store-foreign-")
}
fn stale_part(root: &TempDir, thread_id: &str) -> String {
    let file = root.write(&format!("threads/{thread_id}/attachments/attachment-stale.part"), "half an upload");
    let long = FileTime::date(time::now_ms() - 6 * 60 * 60_000);
    sync::utimes(&file, long, long).unwrap();
    file
}
fn sharing(root: &TempDir) -> Rc<dyn AgentThreadStore> {
    create_thread_store(ThreadStoreOptions { shared_receipts: Some(Rc::new(|| true)), ..default_options(root) })
}
fn receipt(command_id: &str, thread_id: &str) -> CommandReceipt {
    CommandReceipt {
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        seq: 1,
        status: CommandReceiptStatus::Accepted,
        accepted_at: "2026-11-01T00:00:00.000Z".to_owned(),
        error: None,
        origin: rt::Origin::new(),
    }
}
fn command_ids_on_disk(root: &TempDir) -> Vec<String> {
    let on_disk = read_json(&root.join("receipts.json"));
    let receipts = on_disk["receipts"].as_array().unwrap().iter();
    let mut ids: Vec<String> = receipts.map(|entry| entry["commandId"].as_str().unwrap().to_owned()).collect();
    ids.sort_unstable();
    ids
}

/// the boot sweep and the scheduled one skip another host's thread, and a retiring host sweeps nothing
#[rt::test]
async fn sweeps_skip_another_hosts_thread() {
    let root = temp_root();
    let retiring = Rc::new(Cell::new(false));
    let suspended = retiring.clone();
    let scope = SweepScope { owns: Rc::new(|thread_id| thread_id != "theirs"), suspended: Rc::new(move || suspended.get()) };
    let store = create_thread_store(ThreadStoreOptions { sweep_scope: Some(scope), ..default_options(&root) });
    for thread_id in ["ours", "theirs"] {
        append(&store, thread_id, vec![created(thread_id)]).await;
    }

    let theirs = stale_part(&root, "theirs");
    let ours = stale_part(&root, "ours");
    store.sweep_startup().await.unwrap();
    assert!(!sync::exists(&ours), "its own partial upload is collected");
    assert!(sync::exists(&theirs), "another host's thread is never swept");

    stale_part(&root, "ours");
    store.prune_attachments(PruneAttachmentsInput::default()).await.unwrap();
    assert!(!sync::exists(&ours));
    assert!(sync::exists(&theirs));

    retiring.set(true);
    stale_part(&root, "ours");
    store.prune_attachments(PruneAttachmentsInput::default()).await.unwrap();
    store.sweep_startup().await.unwrap();
    assert!(sync::exists(&ours), "a retiring host leaves every sweep to the primary");
}

/// two hosts sharing receipts.json lose neither's receipts, and an adopter reads the other's
#[rt::test]
async fn sharing_hosts_lose_no_receipts() {
    let root = temp_root();
    let (old, next) = (sharing(&root), sharing(&root));
    // Both hosts read the ring before either wrote (each caches it from then on).
    assert_eq!(old.get_receipt("none").await.unwrap(), None);
    assert_eq!(next.get_receipt("none").await.unwrap(), None);
    old.put_receipt(receipt("cmd-old", "busy")).await.unwrap();
    next.put_receipt(receipt("cmd-new", "fresh")).await.unwrap();
    assert_eq!(command_ids_on_disk(&root), ["cmd-new", "cmd-old"], "the second write kept the first's");
    // The new host adopts `busy`: the retried command is known there.
    let late = create_thread_store(default_options(&root));
    assert_eq!(late.get_receipt("cmd-none").await.unwrap(), None);
    old.put_receipt(receipt("cmd-old-2", "busy")).await.unwrap();
    late.refresh_receipts().await.unwrap();
    assert_eq!(late.get_receipt("cmd-old-2").await.unwrap().unwrap().thread_id, "busy");
}

/// two hosts writing receipts at the same moment lose none of them
#[rt::test]
async fn simultaneous_receipt_writes_lose_none() {
    let root = temp_root();
    let hosts = [sharing(&root), sharing(&root)];
    let (mut ids, mut writes) = (Vec::new(), Vec::new());
    for (which, host) in hosts.iter().enumerate() {
        for n in 0..10 {
            let command_id = format!("cmd-{which}-{n}");
            writes.push(host.put_receipt(receipt(&command_id, &format!("t-{which}"))));
            ids.push(command_id);
        }
    }
    for write in writes {
        write.await.unwrap();
    }
    ids.sort_unstable();
    assert_eq!(command_ids_on_disk(&root), ids);
    assert!(!sync::exists(&root.join("receipts.json.lock")), "the lock is let go of");
}

/// a read-only read of another host's thread leaves its files byte for byte, a half-written line included
#[rt::test]
async fn read_only_read_leaves_the_files_alone() {
    let root = temp_root();
    let writer = create_thread_store(default_options(&root));
    append(&writer, "theirs", vec![created("theirs")]).await;
    // `meta.json`, as the writing host's orchestrator saves it on every head-shaped change.
    writer.save_head(&head_of(&writer, "theirs").await).await.unwrap();
    writer.drain().await.unwrap();
    let events = events_path_of(&root, "theirs");
    // The other host is in the middle of appending its next line.
    sync::append_file(&events, r#"{"seq":2,"half"#).unwrap();
    let before = read(&events);

    let reader = create_thread_store(default_options(&root));
    let theirs = reader.read_thread_read_only("theirs").await.unwrap().unwrap();
    assert_eq!(theirs.head.unwrap().id, "theirs");
    assert_eq!(seqs(&theirs.events), [1], "only complete lines");
    assert_eq!(read(&events), before, "no torn tail was cut under the writer");
    assert_eq!(reader.read_thread_read_only("missing").await.unwrap(), None);
}
