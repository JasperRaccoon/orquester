//! The procedures of tests/oracle/procedures.mjs, whose logs must be those the real better-sqlite3 produced.
use rt_core::{Error, Result};
use serde_json::{Value as Json, json};
use sqlite::{Database, Options, SqliteError, Value, params};
use std::cell::RefCell;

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
    fn attempt(&self, label: &str, f: impl FnOnce() -> Result<Option<Json>>) {
        self.say(match f() {
            Ok(None) => format!("{label}: ok"),
            Ok(Some(v)) => format!("{label}: ok {v}"),
            Err(e) => format!("{label}: {e}{}", e.code().map(|c| format!(" [{c}]")).unwrap_or_default()),
        });
    }
}

fn fresh() -> Database {
    let db = Database::new(":memory:").unwrap();
    db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY)").unwrap();
    db
}
fn ids(db: &Database) -> Result<Json> {
    Ok(db.prepare("SELECT id FROM t ORDER BY id")?.all(())?.iter().map(|r| r.int("id")).collect())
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
            log.attempt("inner kept", || db.transaction(|| add(6)).map(|()| None));
            ids(&db).map(Some)
        })
    });
    log.attempt("nested, outer fails", || {
        db.transaction(|| {
            db.transaction(|| add(7))?;
            Err(Error::new("outer"))
        })
    });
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
    db.close().unwrap();
    log.attempt("closed", || db.transaction(|| Ok(None)));
    assert_eq!(log.0.take(), golden("transactions"));
}

#[test]
fn a_closed_connection() {
    let log = Log::default();
    let db = fresh();
    let open = db.prepare("SELECT 1").unwrap();
    db.close().unwrap();
    log.attempt("closed get", || open.get(()).map(|r| r.map(|r| r.to_json())));
    log.attempt("closed prepare", || db.prepare("SELECT 1").map(|_| None));
    log.attempt("closed again", || db.close().map(|()| None));
    assert_eq!(log.0.take(), golden("a closed connection"));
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
    db.exec("DROP TABLE t").unwrap();
    log.attempt("dropped", || star.all(()).map(|r| Some(rows(r))));
    assert_eq!(log.0.take(), golden("schema changes under a prepared statement"));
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
        db.exec("BEGIN IMMEDIATE; INSERT INTO t VALUES (1); COMMIT").map_err(|e| e.to_string())
    });
    start.recv().unwrap();
    holder.exec("COMMIT").unwrap();
    assert_eq!(waiter.join().unwrap(), Ok(()));
}

#[test]
fn rows_read_typed() {
    let db = Database::new(":memory:").unwrap();
    db.exec("CREATE TABLE item (id INTEGER PRIMARY KEY, title TEXT, score REAL, data BLOB)").unwrap();
    let insert = db.prepare("INSERT INTO item VALUES (:id, :title, :score, :data)").unwrap();
    let title: Option<&str> = None;
    insert.run(params! { "id" => 1, "title" => title, "score" => 2, "data" => vec![1u8, 2] }).unwrap();
    let row = db.prepare("SELECT * FROM item").unwrap().get(()).unwrap().unwrap();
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
