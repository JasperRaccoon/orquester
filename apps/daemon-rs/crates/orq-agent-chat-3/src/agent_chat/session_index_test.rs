//! Port of apps/daemon/src/agent-chat/session-index.test.ts
//!
//! `sessions.json` is shared by two owners (chat spec §5.2). These pin the three rules that makes safe: the PTY manager is the only WRITER, a
//! chat record is routed to its contributor instead of being reattached or reaped, and a legacy `kind: "agent"` record is migrated per §5.2.
use super::chat_sessions::{ChatSessionManager, ChatSessionManagerOptions};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{RegistryEntry, RegistryKind};
use orq_config_3::config_pkg::{SessionRecord, SessionRecordKind};
use orq_root_5::tmux::{NewSessionOptions, TerminalSize};
use orq_root_6::sessions::{
    ISessionManager, LocalSessionManager, SessionIndexContributor, SessionManager, SessionManagerOptions, SessionRegistry, SessionTmux,
    SessionsIndexUnreadableError, drain_session_index_writes,
};
use rt::json::{self, Value, from_value, stringify};
use rt::testing::{TempDir, temp_dir};
use rt::{Result, fs};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

struct NoEntries;
impl SessionRegistry for NoEntries {
    fn get(&self, _id: &str) -> Option<RegistryEntry> {
        None
    }
}

/// A tmux stub. `attach_args` points at `tmux -V`, which prints a version and exits immediately: the attach PTY is a real spawn and must not be
/// allowed to touch a real tmux server.
struct FakeTmux {
    live: Vec<String>,
    killed: Rc<RefCell<Vec<String>>>,
}
#[async_trait(?Send)]
impl SessionTmux for FakeTmux {
    async fn new_session(&self, _opts: NewSessionOptions) -> Result<()> {
        unreachable!("nothing is launched")
    }
    fn attach_args(&self, _id: &str) -> Vec<String> {
        vec!["-V".into()]
    }
    async fn capture_pane(&self, _id: &str) -> String {
        String::new()
    }
    /// The harmless attach client exits; the fixture pane remains live independently.
    async fn has_session(&self, id: &str) -> bool {
        self.live.iter().any(|live| live == id)
    }
    async fn list_sessions(&self) -> Vec<String> {
        self.live.clone()
    }
    async fn window_sizes(&self) -> IndexMap<String, TerminalSize> {
        IndexMap::new()
    }
    async fn client_sizes(&self, _id: &str) -> Vec<TerminalSize> {
        vec![]
    }
    async fn set_window_size_latest(&self) {}
    async fn scrub_global_secrets(&self) {}
    async fn inherited_env_value(&self, _key: &str) -> Option<String> {
        None
    }
    async fn kill_session(&self, id: &str) {
        self.killed.borrow_mut().push(id.into());
    }
}

/// The chat tabs as the index's second owner.
struct ChatRows(Rc<ChatSessionManager>);
impl SessionIndexContributor for ChatRows {
    fn records(&self) -> Result<Vec<SessionRecord>> {
        Ok(self.0.records())
    }
    fn adopt(&self, records: &[SessionRecord]) {
        self.0.adopt(records);
    }
    fn owns(&self, record: &SessionRecord) -> bool {
        record.kind == SessionRecordKind::AgentChat
    }
}

fn chat_record(id: &str, order: i64) -> Value {
    json!({
        "id": id,
        "title": format!("chat {id}"),
        "order": order,
        "projectPath": "/w/p",
        "refId": "claude",
        "kind": "agent-chat",
        "cwd": "/w/p",
        "createdAt": "2026-09-21T00:00:00.000Z",
        "chat": { "threadId": id, "accountId": "acc-1", "home": "account", "lastSeq": 7 }
    })
}

fn terminal_record(id: &str, kind: &str, order: i64) -> Value {
    json!({
        "id": id,
        "title": id,
        "order": order,
        "projectPath": "/w/p",
        "refId": if kind == "shell" { "bash" } else { "claude" },
        "kind": kind,
        "cwd": "/w/p",
        "createdAt": "2026-09-21T00:00:00.000Z",
        "cols": 100,
        "rows": 30
    })
}

fn chat_rows() -> (Rc<ChatSessionManager>, SessionManagerOptions) {
    let chat = ChatSessionManager::new(ChatSessionManagerOptions::default());
    let options = SessionManagerOptions { index_contributor: Some(Rc::new(ChatRows(chat.clone()))), ..Default::default() };
    (chat, options)
}

fn index_of(records: Vec<Value>) -> String {
    stringify(&json!({ "version": 1, "sessions": records }))
}

async fn read_index(index_path: &str) -> Value {
    json::parse(&fs::read_file_to_string(index_path).await.unwrap()).unwrap()
}

fn record_of<'a>(index: &'a Value, id: &str) -> Option<&'a Value> {
    index["sessions"].as_array().unwrap().iter().find(|record| record["id"] == id)
}

fn ids(index: &Value) -> Vec<&str> {
    index["sessions"].as_array().unwrap().iter().map(|record| record["id"].as_str().unwrap()).collect()
}

#[track_caller]
fn assert_unreadable(outcome: Result<()>) {
    let error = outcome.expect_err("the reattach went on without its index");
    assert!(error.is::<SessionsIndexUnreadableError>(), "expected SessionsIndexUnreadableError, got {error}");
}

struct Harness {
    manager: Rc<SessionManager>,
    chat: Rc<ChatSessionManager>,
    index_path: String,
    killed: Rc<RefCell<Vec<String>>>,
    dir: TempDir,
}
impl Harness {
    fn new(records: Vec<Value>, live: &[&str]) -> Self {
        let dir = temp_dir("orq-session-index-");
        let index_path = dir.write("sessions.json", index_of(records));
        let (chat, options) = chat_rows();
        let killed: Rc<RefCell<Vec<String>>> = Rc::default();
        let tmux = FakeTmux { live: live.iter().map(ToString::to_string).collect(), killed: killed.clone() };
        let manager = SessionManager::new(Rc::new(NoEntries), Rc::new(tmux), index_path.as_str(), options);
        Self { manager, chat, index_path, killed, dir }
    }
    async fn drain(&self) {
        drain_session_index_writes(Some(&self.index_path)).await;
    }
    /// `persist_index_now()` is fire-and-forget: drain it before the teardown, or a temp file can appear after the rmdir listed the directory.
    async fn close(self) {
        self.manager.close_all();
        self.drain().await;
    }
}

/// reattach routes chat records to their contributor and never attaches a PTY to them
#[rt::test]
async fn reattach_routes_chat_records_to_their_contributor() {
    let h = Harness::new(vec![chat_record("chat-1", 0), terminal_record("bash-1", "shell", 1)], &["chat-1", "bash-1"]);
    h.manager.reattach().await.unwrap();
    assert_eq!(h.chat.get("chat-1").unwrap().kind, RegistryKind::AgentChat);
    assert_eq!(h.chat.last_seq("chat-1"), 7, "the render cursor survives a daemon restart");
    assert!(h.manager.get("chat-1").is_none(), "the PTY manager never holds a chat tab");
    let bash = h.manager.get("bash-1").unwrap();
    assert_eq!(bash.id, "bash-1");
    assert!(json::to_value(&bash).get("legacyAgentTerminal").is_none());
    h.close().await;
}

/// a chat record is never reaped as an orphan tmux session
#[rt::test]
async fn a_chat_record_is_never_reaped_as_an_orphan() {
    let h = Harness::new(vec![chat_record("chat-1", 0)], &["chat-1", "orphan-1"]);
    h.manager.reattach().await.unwrap();
    assert_eq!(*h.killed.borrow(), ["orphan-1"], "a genuine orphan is still reaped");
    h.close().await;
}

/// §5.2 migration: a legacy `agent` record with a live pane stays a terminal, flagged
#[rt::test]
async fn a_legacy_agent_record_with_a_live_pane_stays_a_flagged_terminal() {
    let h = Harness::new(vec![terminal_record("legacy-1", "agent", 0)], &["legacy-1"]);
    h.manager.reattach().await.unwrap();
    let summary = h.manager.get("legacy-1").unwrap();
    assert_eq!(summary.kind, RegistryKind::Agent);
    assert_eq!(json::to_value(&summary)["legacyAgentTerminal"], true, "the UI tags it 'legacy terminal'");
    h.close().await;
}

/// §5.2 migration: a legacy `agent` record with NO live pane is forgotten
#[rt::test]
async fn a_legacy_agent_record_with_no_live_pane_is_forgotten() {
    let h = Harness::new(vec![terminal_record("legacy-1", "agent", 0)], &[]);
    h.manager.reattach().await.unwrap();
    assert!(h.manager.get("legacy-1").is_none());
    h.close().await;
}

/// one persisted index holds updated chat and terminal records
#[rt::test]
async fn one_persisted_index_holds_updated_chat_and_terminal_records() {
    let h = Harness::new(vec![chat_record("chat-1", 1), terminal_record("bash-1", "shell", 0)], &["bash-1"]);
    h.manager.reattach().await.unwrap();
    h.chat.note_seq("chat-1", 11);
    h.manager.persist_index_now();
    h.drain().await;
    let index = read_index(&h.index_path).await;
    let mut rows = ids(&index);
    rows.sort_unstable();
    assert_eq!(rows, ["bash-1", "chat-1"]);
    assert_eq!(record_of(&index, "chat-1").unwrap()["chat"]["lastSeq"], 11);
    h.close().await;
}

/// concurrent writes retain the latest complete session index
#[rt::test]
async fn concurrent_writes_retain_the_latest_complete_index() {
    let h = Harness::new(vec![], &[]);
    h.manager.reattach().await.unwrap();
    let adopt = |id: String, order| h.chat.adopt(&[from_value(chat_record(&id, order)).unwrap()]);
    for round in 0..40 {
        for session in h.chat.list(None) {
            h.chat.close(&session.id);
        }
        if round % 2 == 0 {
            for i in 0..12 {
                adopt(format!("long-{round}-{i}"), i);
            }
        } else {
            adopt("short".into(), 0);
        }
        h.manager.persist_index_now();
    }
    h.drain().await;
    let index = read_index(&h.index_path).await;
    assert_eq!(ids(&index), ["short"]);
    assert_eq!(index["sessions"][0]["chat"]["lastSeq"], 7);
    h.close().await;
}

/// an unreadable sessions index fails reattach, so nothing takes a missing tab for a deleted thread (D-M2)
#[rt::test]
async fn an_unreadable_index_fails_the_reattach() {
    // What reaches `console.error` is seen from outside: this test runs itself once more and reads that process's stderr.
    const INNER: &str = "ORQ_SESSION_INDEX_TEST_INNER";
    if std::env::var_os(INNER).is_none() {
        let name = "agent_chat::session_index_test::an_unreadable_index_fails_the_reattach";
        let run = std::process::Command::new(std::env::current_exe().unwrap()).args([name, "--exact"]).env(INNER, "1").output().unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stdout));
        assert!(!run.stderr.is_empty(), "logged");
        return;
    }
    let h = Harness::new(vec![], &[]);
    fs::write_file(&h.index_path, "{ torn").await.unwrap();
    assert_unreadable(h.manager.reattach().await);
    h.close().await;
}

fn local(index_path: &str) -> (Rc<ChatSessionManager>, Rc<LocalSessionManager>) {
    let (chat, options) = chat_rows();
    (chat, LocalSessionManager::new(Rc::new(NoEntries), options, Some(index_path.into())))
}

/// the direct-PTY backend's reattach also fails on an unreadable index, and not on a missing one (D-M2)
#[rt::test]
async fn the_direct_pty_reattach_fails_on_an_unreadable_index_not_on_a_missing_one() {
    let dir = temp_dir("orq-session-index-local-");
    let index_path = dir.join("sessions.json");
    let (_, missing) = local(&index_path);
    missing.reattach().await.unwrap();
    fs::write_file(&index_path, "{ torn").await.unwrap();
    let (_, torn) = local(&index_path);
    assert_unreadable(torn.reattach().await);
}

// --- a reattach never rewrites what it could not read (both backends) ---

/// Root reads any file: TS skips the permission tests for it.
fn as_root() -> bool {
    rt::process::getuid() == 0
}

/// tmux: an unreadable index is never written over — the chat tabs in it survive the run
#[rt::test]
async fn tmux_an_unreadable_index_is_never_written_over() {
    if as_root() {
        return;
    }
    let h = Harness::new(vec![chat_record("chat-1", 0)], &[]);
    let before = fs::read_file_to_string(&h.index_path).await.unwrap();
    fs::chmod(&h.index_path, 0o000).await.unwrap();
    assert_unreadable(h.manager.reattach().await);
    h.manager.persist_index_now();
    h.drain().await;
    fs::chmod(&h.index_path, 0o600).await.unwrap();
    assert_eq!(fs::read_file_to_string(&h.index_path).await.unwrap(), before, "the file is as it was");
    h.close().await;
}

/// tmux: a corrupt index is moved aside, kept whole, before anything new is written
#[rt::test]
async fn tmux_a_corrupt_index_is_moved_aside_kept_whole() {
    let h = Harness::new(vec![], &[]);
    let torn = r#"{"version":1,"sessions":[{"id":"chat-1""#;
    fs::write_file(&h.index_path, torn).await.unwrap();
    assert_unreadable(h.manager.reattach().await);
    h.drain().await;
    let names = fs::readdir(h.dir.path()).await.unwrap();
    let aside = names.iter().find(|name| name.starts_with("sessions.json.corrupt-")).expect("moved aside");
    assert_eq!(fs::read_file_to_string(&h.dir.join(aside)).await.unwrap(), torn);
    h.close().await;
}

/// tmux: records and top-level keys this build cannot read are written back as found
#[rt::test]
async fn tmux_what_this_build_cannot_read_is_written_back_as_found() {
    let future = json!({ "id": "future-1", "kind": "hologram", "title": "from a newer build" });
    let h = Harness::new(vec![], &[]);
    let index = json!({ "version": 1, "sessions": [chat_record("chat-1", 0), future], "newerKey": { "keep": true } });
    fs::write_file(&h.index_path, stringify(&index)).await.unwrap();
    h.manager.reattach().await.unwrap();
    h.manager.persist_index_now();
    h.drain().await;
    let written = read_index(&h.index_path).await;
    assert_eq!(written["newerKey"], json!({ "keep": true }));
    assert_eq!(record_of(&written, "future-1"), Some(&future));
    assert!(record_of(&written, "chat-1").is_some(), "the chat tab too");
    h.close().await;
}

/// direct PTY: the same — never written over when unreadable, unknown records kept
#[rt::test]
async fn direct_pty_never_writes_over_the_unreadable_and_keeps_unknown_records() {
    if as_root() {
        return;
    }
    let dir = temp_dir("orq-session-index-local-");
    let future = json!({ "id": "future-1", "kind": "hologram" });
    let before = stringify(&json!({ "version": 1, "sessions": [chat_record("chat-1", 0), future], "newerKey": 1 }));
    let index_path = dir.write("sessions.json", &before);

    let (_, blocked) = local(&index_path);
    fs::chmod(&index_path, 0o000).await.unwrap();
    assert_unreadable(blocked.reattach().await);
    blocked.persist_index_now();
    drain_session_index_writes(Some(&index_path)).await;
    fs::chmod(&index_path, 0o600).await.unwrap();
    assert_eq!(fs::read_file_to_string(&index_path).await.unwrap(), before, "not written over");

    let (chat, readable) = local(&index_path);
    readable.reattach().await.unwrap();
    assert_eq!(chat.get("chat-1").unwrap().kind, RegistryKind::AgentChat);
    readable.persist_index_now();
    drain_session_index_writes(Some(&index_path)).await;
    let written = read_index(&index_path).await;
    assert_eq!(written["newerKey"], 1);
    assert_eq!(record_of(&written, "future-1"), Some(&future));
}

/// tmux: panes that survived a corrupt index are kept known, never reaped by a later boot, until they end
#[rt::test]
async fn tmux_panes_that_survived_a_corrupt_index_are_never_reaped_until_they_end() {
    let dir = temp_dir("orq-session-index-unclaimed-");
    let index_path = dir.write("sessions.json", r#"{"version":1,"sessions":[{"id":"bash-1""#);
    let killed: Rc<RefCell<Vec<String>>> = Rc::default();
    let boot = |live: &[&str]| {
        let tmux = FakeTmux { live: live.iter().map(ToString::to_string).collect(), killed: killed.clone() };
        SessionManager::new(Rc::new(NoEntries), Rc::new(tmux), index_path.as_str(), SessionManagerOptions::default())
    };
    let unclaimed = async || {
        drain_session_index_writes(Some(&index_path)).await;
        read_index(&index_path).await.get("unclaimedPanes").cloned()
    };
    // The corrupt index is moved aside; the surviving pane has no record, so it is written as unclaimed.
    let first = boot(&["bash-1"]);
    assert_unreadable(first.reattach().await);
    assert_eq!(unclaimed().await, Some(json!(["bash-1"])));
    first.close_all();
    // The next boot reads the fresh index: the pane is not reaped, and stays listed while it lives.
    let second = boot(&["bash-1", "orphan-2"]);
    second.reattach().await.unwrap();
    assert_eq!(*killed.borrow(), ["orphan-2"], "only a genuine orphan is reaped");
    assert_eq!(unclaimed().await, Some(json!(["bash-1"])));
    second.close_all();
    // Once it has ended, it leaves the list.
    let third = boot(&[]);
    third.reattach().await.unwrap();
    assert_eq!(unclaimed().await, None);
    third.close_all();
}
