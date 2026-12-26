//! Port of apps/daemon/src/agent-host/index/sqlite.test.ts
//!
//! The index file's lifecycle: bootstrap, 0600, WAL, and "any doubt → delete and start empty" (design 2026-09-23 §C, invariants 1, 5 and 8).
use super::super::testing::{Draft, TestLog, created, test_logger, user_message};
use super::super::{IndexCursor, IndexedThreadMeta, ObserveInput, SearchInput, ThreadIndex, ThreadIndexOptions, create_thread_index};
use ::sqlite::{Database, Options, Value};
use rt::fs::{self, MkdirOptions};
use rt::testing::{TempDir, temp_dir};
use std::rc::Rc;

struct Setup {
    dir: TempDir,
    file_path: String,
}

fn setup() -> Setup {
    let dir = temp_dir("orq-index-");
    let file_path = dir.join("daemon/agent/index.sqlite");
    Setup { dir, file_path }
}

fn open(file_path: &str) -> Rc<dyn ThreadIndex> {
    create_thread_index(ThreadIndexOptions {
        file_path: file_path.to_owned(),
        logger: test_logger(),
        clock: None,
    })
}

fn observe(index: &Rc<dyn ThreadIndex>, log: &TestLog, drafts: impl IntoIterator<Item = Draft>) {
    let batch = log.append(drafts);
    index.observe(ObserveInput {
        meta: IndexedThreadMeta {
            thread_id: log.thread_id.clone(),
            project_path: "/w/p".to_owned(),
            title: "T".to_owned(),
        },
        events: batch.events,
        positions: batch.positions,
    });
}

async fn mode_of(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode as i64 & 0o777
}

/// bootstraps a fresh private WAL database and its parent directories
#[rt::test]
async fn bootstraps_a_fresh_private_wal_database() {
    let Setup { dir: _dir, file_path } = setup();
    let index = open(&file_path);
    assert!(index.available());
    index.close();

    assert_eq!(mode_of(&file_path).await, 0o600);
    // A second connection, for looking at what the index wrote.
    let db = Database::open(&file_path, Options { readonly: true, ..Options::default() }).unwrap();
    assert_eq!(db.pragma_simple("journal_mode").unwrap(), Some(Value::from("wal")));
    db.close().unwrap();
}

/// reopens an intact file without rebuilding it
#[rt::test]
async fn reopens_an_intact_file_without_rebuilding_it() {
    let Setup { dir: _dir, file_path } = setup();
    let log = TestLog::default();
    let first = open(&file_path);
    observe(&first, &log, [created()]);
    first.drain().await;
    first.close();

    let second = open(&file_path);
    assert!(second.available());
    assert_eq!(second.cursor(&log.thread_id), Some(IndexCursor { last_seq: 1, last_byte: log.size() }));
    second.close();
}

/// tightens a pre-existing file to 0600
#[rt::test]
async fn tightens_a_pre_existing_file_to_0600() {
    let Setup { dir: _dir, file_path } = setup();
    open(&file_path).close();
    fs::chmod(&file_path, 0o644).await.unwrap();
    open(&file_path).close();
    assert_eq!(mode_of(&file_path).await, 0o600);
}

/// replaces a file with incompatible schema version ${version} and starts empty
#[rt::test]
async fn replaces_a_file_with_an_incompatible_schema_version() {
    for version in ["1", "999"] {
        let Setup { dir: _dir, file_path } = setup();
        let log = TestLog::default();
        let first = open(&file_path);
        observe(&first, &log, [created(), user_message("u1", "remember the parser", None)]);
        first.drain().await;
        first.close();
        let writable = Database::new(&file_path).unwrap();
        writable.prepare("UPDATE meta SET value = ? WHERE key = 'schema_version'").unwrap().run(version).unwrap();
        writable.close().unwrap();

        let second = open(&file_path);
        assert!(second.available(), "{version}");
        assert_eq!(second.cursor(&log.thread_id), None, "the old rows are gone ({version})");
        let search = SearchInput {
            q: "parser".to_owned(),
            limit: 10.0,
            project_path: None,
        };
        assert!(second.search(search).is_empty(), "{version}");
        second.close();
    }
}

/// replaces a file that is not a database at all
#[rt::test]
async fn replaces_a_file_that_is_not_a_database_at_all() {
    let Setup { dir, file_path } = setup();
    let text = "this is not a sqlite file, just some text that is long enough".repeat(20);
    assert_eq!(dir.write("daemon/agent/index.sqlite", text), file_path);
    let index = open(&file_path);
    assert!(index.available());
    let log = TestLog::default();
    observe(&index, &log, [created()]);
    index.drain().await;
    assert_eq!(index.cursor(&log.thread_id), Some(IndexCursor { last_seq: 1, last_byte: log.size() }));
    index.close();
}

/// replaces a file that claims the version but lacks a table
#[rt::test]
async fn replaces_a_file_that_claims_the_version_but_lacks_a_table() {
    let Setup { dir: _dir, file_path } = setup();
    open(&file_path).close();
    let writable = Database::new(&file_path).unwrap();
    writable.exec("DROP TABLE markers").unwrap();
    writable.close().unwrap();
    let index = open(&file_path);
    assert!(index.available());
    index.close();
}

/// rebuilds a file at this version whose tables predate a column this build writes
#[rt::test]
async fn rebuilds_a_file_whose_tables_predate_a_column() {
    let Setup { dir: _dir, file_path } = setup();
    open(&file_path).close();
    let writable = Database::new(&file_path).unwrap();
    writable
        .exec(
            "DROP TABLE message_docs;
             CREATE TABLE message_docs (
               thread_id TEXT NOT NULL,
               message_id TEXT NOT NULL,
               seq INTEGER NOT NULL,
               PRIMARY KEY (thread_id, message_id)
             );",
        )
        .unwrap();
    writable.close().unwrap();

    let index = open(&file_path);
    assert!(index.available());
    index.close();
}

/// runs unavailable when the file can be neither opened nor recreated
#[rt::test]
async fn runs_unavailable_when_the_file_can_be_neither_opened_nor_recreated() {
    let Setup { dir: _dir, file_path } = setup();
    fs::mkdir(&file_path, MkdirOptions::RECURSIVE).await.unwrap();
    let index = open(&file_path);
    assert!(!index.available());
}
