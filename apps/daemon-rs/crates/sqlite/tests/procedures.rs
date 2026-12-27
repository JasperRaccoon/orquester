//! The procedures of tests/oracle/procedures.mjs, whose logs must be those the real better-sqlite3 produced.
use rt_core::{Error, Result, runtime::run_test};
use serde_json::{Value as Json, json};
use sqlite::{BackupOptions, Behavior, Database, Options, SqliteError, Value, params};
use std::cell::RefCell;
use std::rc::Rc;

fn golden(name: &str) -> Vec<String> {
    let all: Json = serde_json::from_str(include_str!("golden/procedures.json")).unwrap();
    serde_json::from_value(all[name].clone()).unwrap()
}

#[derive(Default)]
struct Log(RefCell<Vec<String>>);
impl Log {
    fn say(&self, what: impl ToString) {
        self.0.borrow_mut().push(what.to_string());
    }
    fn result(&self, label: &str, ok: &str, r: Result<Option<Json>>) {
        self.say(match r {
            Ok(None) => format!("{label}:{ok}"),
            Ok(Some(v)) => format!("{label}:{ok} {v}"),
            Err(e) => format!("{label}: {e}{}", e.code().map(|c| format!(" [{c}]")).unwrap_or_default()),
        });
    }
    fn attempt(&self, label: &str, f: impl FnOnce() -> Result<Option<Json>>) {
        self.result(label, " ok", f());
    }
}

fn fresh() -> Database {
    let db = Database::new(":memory:").unwrap();
    db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    db
}
fn ids(db: &Database) -> Result<Json> {
    Ok(db.prepare("SELECT id FROM t ORDER BY id")?.pluck(true)?.all(())?.iter().map(|r| r.to_json()).collect())
}
fn rows(rows: Vec<sqlite::Row>) -> Json {
    rows.iter().map(|r| r.to_json()).collect()
}

#[test]
fn transactions() {
    let log = Log::default();
    let db = fresh();
    let add = db.prepare("INSERT INTO t VALUES (?)").unwrap();
    let add = |id: i64| add.run(id).map(drop);
    log.attempt("commit", || db.transaction(|| add(1).map(|()| Some(json!(db.in_transaction())))));
    log.attempt("rollback", || db.transaction(|| add(2).and(Err(Error::range_error("mine")))));
    log.attempt("failed statement", || db.transaction(|| add(3).and_then(|()| add(3)).map(|()| None)));
    log.attempt("nested", || {
        db.transaction(|| {
            add(4)?;
            log.attempt("inner", || db.transaction(|| add(5).and(Err(Error::new("inner")))));
            log.attempt("inner immediate", || db.transaction_with(Behavior::Immediate, || add(6)).map(|()| None));
            ids(&db).map(Some)
        })
    });
    log.attempt("nested, outer fails", || {
        db.transaction(|| {
            db.transaction(|| add(7))?;
            Err(Error::new("outer"))
        })
    });
    for (name, behavior) in [("deferred", Behavior::Deferred), ("immediate", Behavior::Immediate), ("exclusive", Behavior::Exclusive)] {
        log.attempt(name, || db.transaction_with(behavior, || add(name.len() as i64 * 100)).map(|()| None));
    }
    log.attempt("committed by its own body", || db.transaction(|| add(8).and_then(|()| db.exec("COMMIT"))).map(|()| None));
    log.attempt("rolled back by its own body", || {
        db.transaction(|| add(9).and_then(|()| db.exec("ROLLBACK")).and(Err(Error::new("after rollback"))))
    });
    log.attempt("rolled back by sqlite", || {
        db.transaction(|| add(10).and_then(|()| db.exec("INSERT OR ROLLBACK INTO t VALUES (1)"))).map(|()| None)
    });
    log.say(ids(&db).unwrap());
    log.say(db.in_transaction());
    log.attempt("deferred foreign key", || {
        db.exec("CREATE TABLE f (t_id INTEGER REFERENCES t (id) DEFERRABLE INITIALLY DEFERRED)")?;
        db.transaction(|| db.exec("INSERT INTO f VALUES (999)")).map(|()| None)
    });
    log.say(db.in_transaction());
    let mut it = db.prepare("SELECT id FROM t").unwrap().iterate(()).unwrap();
    it.next();
    log.attempt("under an iterator", || db.transaction(|| Ok(None)));
    drop(it);
    db.close().unwrap();
    log.attempt("closed", || db.transaction(|| Ok(None)));
    assert_eq!(log.0.take(), golden("transactions"));
}

#[test]
fn iterators() {
    let log = Log::default();
    let db = fresh();
    db.exec("INSERT INTO t VALUES (1), (2), (3)").unwrap();
    let stmt = db.prepare("SELECT id FROM t WHERE id > ? ORDER BY id").unwrap();
    let one = |r: Option<sqlite::Row>| r.map(|r| r.to_json());
    let run = |sql: &str| db.prepare(sql)?.run(()).map(|r| Some(serde_json::to_value(r).unwrap()));
    let mut it = stmt.iterate(0).unwrap();
    log.say(it.next().unwrap().unwrap().to_json());
    log.say(stmt.busy());
    log.attempt("get, same statement", || stmt.get(0).map(one));
    log.attempt("bind, same statement", || stmt.bind(0).map(|_| None));
    log.attempt("pluck, same statement", || stmt.pluck(true).map(|_| None));
    log.attempt("columns, same statement", || stmt.columns().map(|c| Some(json!(c.len()))));
    log.attempt("another read", || db.prepare("SELECT id FROM t WHERE id = 2")?.get(()).map(one));
    log.attempt("a write", || run("INSERT INTO t VALUES (9)"));
    log.attempt("exec", || db.exec("SELECT 1").map(|()| None));
    log.attempt("pragma", || db.pragma("user_version").map(|r| Some(rows(r))));
    log.attempt("close", || db.close().map(|()| None));
    log.say(it.next().unwrap().unwrap().to_json());
    drop(it);
    log.say(stmt.busy());
    log.attempt("after return", || stmt.get(0).map(one));
    log.say(stmt.iterate(1).unwrap().next().unwrap().unwrap().to_json());
    log.attempt("after break", || run("INSERT INTO t VALUES (9)"));
    log.say(rows(stmt.iterate(0).unwrap().collect::<Result<_>>().unwrap()));
    let failing = "SELECT CASE WHEN id = 2 THEN abs(-9223372036854775808) ELSE id END v FROM t ORDER BY id";
    let mut failing = db.prepare(failing).unwrap().iterate(()).unwrap();
    log.say(failing.next().unwrap().unwrap().to_json());
    log.attempt("a failing row", || failing.next().unwrap().map(|r| Some(r.to_json())));
    log.say(failing.next().is_none());
    log.attempt("after the failure", || db.exec("DELETE FROM t WHERE id = 9").map(|()| None));
    let open = db.prepare("SELECT 1").unwrap();
    db.close().unwrap();
    log.attempt("closed get", || open.get(()).map(one));
    log.attempt("closed bind", || open.bind(()).map(|_| None));
    log.attempt("closed columns", || open.columns().map(|_| None));
    log.attempt("closed pluck", || open.pluck(true).map(|_| None));
    log.attempt("closed prepare", || db.prepare("SELECT 1").map(|_| None));
    log.attempt("closed again", || db.close().map(|()| None));
    assert_eq!(log.0.take(), golden("iterators"));
}

#[test]
fn schema_changes_under_a_prepared_statement() {
    let log = Log::default();
    let db = fresh();
    db.exec("INSERT INTO t VALUES (1)").unwrap();
    let star = db.prepare("SELECT * FROM t").unwrap();
    log.attempt("before", || star.all(()).map(|r| Some(rows(r))));
    db.exec("ALTER TABLE t ADD COLUMN extra TEXT DEFAULT 'x'").unwrap();
    log.attempt("after", || star.all(()).map(|r| Some(rows(r))));
    log.attempt("get", || star.get(()).map(|r| r.map(|r| r.to_json())));
    log.attempt("iterate", || star.iterate(())?.collect::<Result<_>>().map(|r| Some(rows(r))));
    db.exec("DROP TABLE t").unwrap();
    log.attempt("dropped", || star.all(()).map(|r| Some(rows(r))));
    db.default_safe_integers(true);
    log.attempt("safe integers by default", || {
        let row = db.prepare("SELECT 1")?.pluck(true)?.get(())?;
        Ok(Some(json!(if matches!(row.unwrap().value(), Value::BigInt(1)) { "bigint" } else { "number" })))
    });
    assert_eq!(log.0.take(), golden("schema changes under a prepared statement"));
}

#[test]
fn backups() {
    run_test(false, async {
        let log = Log::default();
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let db = fresh();
        let add = db.prepare("INSERT INTO t VALUES (?)").unwrap();
        db.transaction(|| (0..60000).try_for_each(|i: i64| add.run(i).map(drop))).unwrap();
        let backup = async |label: &str, file: String, options: BackupOptions| {
            log.result(label, "", db.backup(&file, options).await.map(|p| Some(serde_json::to_value(p).unwrap())));
        };
        backup("whole", path("a.sqlite"), BackupOptions::default()).await;
        let copy = Database::open(&path("a.sqlite"), Options { readonly: true, ..Default::default() }).unwrap();
        log.say(copy.prepare("SELECT count(*) FROM t").unwrap().get(()).unwrap().unwrap().value().to_json());
        copy.close().unwrap();
        backup("over an existing file", path("a.sqlite"), BackupOptions::default()).await;
        let seen = Rc::new(RefCell::new(Vec::new()));
        let pages = seen.clone();
        let progress = Box::new(move |p: sqlite::BackupProgress| {
            pages.borrow_mut().push(p.remaining_pages);
            (pages.borrow().len() == 1).then_some(10)
        });
        backup("with progress", path("b.sqlite"), BackupOptions { progress: Some(progress), ..Default::default() }).await;
        log.say(json!(*seen.borrow()));
        backup("empty name", " ".into(), BackupOptions::default()).await;
        backup("memory", ":memory:".into(), BackupOptions::default()).await;
        backup("no directory", path("none/x.sqlite"), BackupOptions::default()).await;
        backup("no such attached", path("c.sqlite"), BackupOptions { attached: Some("nope".into()), ..Default::default() }).await;
        backup("empty attached", path("c.sqlite"), BackupOptions { attached: Some(String::new()), ..Default::default() }).await;
        let closing = db.clone();
        let progress = Box::new(move |_| {
            closing.close().unwrap();
            None
        });
        backup("closed meanwhile", path("d.sqlite"), BackupOptions { progress: Some(progress), ..Default::default() }).await;
        log.say(std::path::Path::new(&path("d.sqlite")).exists());
        backup("closed", path("e.sqlite"), BackupOptions::default()).await;
        assert_eq!(log.0.take(), golden("backups"));
    });
}

#[test]
fn an_error_is_a_sqlite_error_with_its_code() {
    let db = fresh();
    let e = db.prepare("INSERT INTO t VALUES (?), (?)").unwrap().run((1, 1)).unwrap_err();
    let class = e.downcast_ref::<SqliteError>().unwrap();
    assert_eq!((class.code.as_str(), e.code()), ("SQLITE_CONSTRAINT_PRIMARYKEY", Some("SQLITE_CONSTRAINT_PRIMARYKEY")));
    assert!(!db.prepare("").unwrap_err().is::<SqliteError>());
}

#[test]
fn a_busy_connection_gives_up_after_its_timeout_and_waits_until_then() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("x.sqlite").to_str().unwrap().to_owned();
    let holder = Database::new(&file).unwrap();
    holder.exec("CREATE TABLE t (x); BEGIN IMMEDIATE").unwrap();
    let impatient = Database::open(&file, Options { timeout: Some(0), ..Default::default() }).unwrap();
    assert_eq!(impatient.exec("BEGIN IMMEDIATE").unwrap_err().code(), Some("SQLITE_BUSY"));
    // The default waits: another thread's connection gets the lock once this one lets go of it.
    let (started, start) = std::sync::mpsc::channel();
    let waiter = std::thread::spawn(move || {
        let db = Database::new(&file).unwrap();
        started.send(()).unwrap();
        db.transaction_with(Behavior::Immediate, || db.exec("INSERT INTO t VALUES (1)")).map_err(|e| e.to_string())
    });
    start.recv().unwrap();
    holder.exec("COMMIT").unwrap();
    assert_eq!(waiter.join().unwrap(), Ok(()));
}

#[test]
fn a_cached_statement_starts_clean() {
    let db = fresh();
    let sql = "SELECT ? AS v";
    let first = db.prepare_cached(sql).unwrap().pluck(true).unwrap();
    first.bind("kept").unwrap();
    let second = db.prepare_cached(sql).unwrap();
    assert_eq!(second.get("live beside it").unwrap().unwrap().text("v"), Some("live beside it"));
    drop(first);
    let again = db.prepare_cached(sql).unwrap();
    assert!(again.get(()).is_err(), "the earlier statement's binding is gone");
    assert_eq!(again.get(5).unwrap().unwrap().to_json(), json!({ "v": 5 }));
    db.close().unwrap();
    assert!(db.prepare_cached(sql).is_err());
}

#[test]
fn rows_read_typed_and_as_structs() {
    #[derive(serde::Deserialize, Debug, PartialEq)]
    struct Item {
        id: i64,
        title: Option<String>,
        score: f64,
    }
    let db = Database::new(":memory:").unwrap();
    db.exec("CREATE TABLE item (id INTEGER PRIMARY KEY, title TEXT, score REAL, data BLOB)").unwrap();
    let insert = db.prepare("INSERT INTO item VALUES (:id, :title, :score, :data)").unwrap();
    let title: Option<&str> = None;
    insert.run(params! { "id" => 1, "title" => title, "score" => 2, "data" => vec![1u8, 2] }).unwrap();
    let row = db.prepare("SELECT * FROM item").unwrap().get(()).unwrap().unwrap();
    assert_eq!(row.deserialize::<Item>().unwrap(), Item { id: 1, title: None, score: 2.0 });
    assert_eq!((row.int("id"), row.int("score"), row.real("id")), (Some(1), Some(2), Some(1.0)));
    assert_eq!((row.text("title"), row.text("id"), row.get("absent")), (None, None, None));
    assert_eq!(row.get("title"), Some(&Value::Null));
    assert_eq!(row.blob("data"), Some(&[1u8, 2][..]));
    assert_eq!(row.to_json()["data"], json!({ "type": "Buffer", "data": [1, 2] }));
}

#[test]
fn a_megabyte_of_text_survives() {
    let db = Database::new(":memory:").unwrap();
    let text = "añ🙂\0".repeat(200_000);
    let row = db.prepare("SELECT ? AS s, length(CAST(? AS BLOB)) AS n").unwrap().get((&text, &text)).unwrap().unwrap();
    assert_eq!((row.text("s"), row.int("n")), (Some(text.as_str()), Some(text.len() as i64)));
}
