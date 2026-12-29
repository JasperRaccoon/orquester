// What control flow does under the real better-sqlite3: transactions, closing, schema changes. Each procedure logs
// lines; tests/procedures.rs runs the same procedures and compares the logs.
// node crates/sqlite/tests/oracle/procedures.mjs   (from apps/daemon-rs; writes tests/golden/procedures.json)
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";

const Database = createRequire(new URL("../../../../../daemon/package.json", import.meta.url))("better-sqlite3");
const golden = {};
function procedure(name, body) {
  const log = [];
  const say = (what) => log.push(String(what));
  const attempt = (label, f) => {
    try {
      const r = f();
      say(`${label}: ok${r === undefined ? "" : ` ${JSON.stringify(r)}`}`);
    } catch (e) {
      say(`${label}: ${e.name}: ${e.message}${e.code ? ` [${e.code}]` : ""}`);
    }
  };
  body(say, attempt);
  golden[name] = log;
}
const fresh = () => {
  const db = new Database(":memory:");
  db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY)");
  return db;
};
const ids = (db) => db.prepare("SELECT id FROM t ORDER BY id").pluck().all();

procedure("transactions", (say, attempt) => {
  const db = fresh();
  const add = db.prepare("INSERT INTO t VALUES (?)");
  attempt("commit", () => db.transaction(() => { add.run(1); return db.inTransaction; })());
  attempt("rollback", () => db.transaction(() => { add.run(2); throw new RangeError("mine"); })());
  attempt("failed statement", () => db.transaction(() => { add.run(3); add.run(3); })());
  attempt("nested", () => db.transaction(() => {
    add.run(4);
    attempt("inner", () => db.transaction(() => { add.run(5); throw new Error("inner"); })());
    attempt("inner kept", () => db.transaction(() => { add.run(6); })());
    return ids(db);
  })());
  attempt("nested, outer fails", () => db.transaction(() => {
    db.transaction(() => { add.run(7); })();
    throw new Error("outer");
  })());
  attempt("committed by its own body", () => db.transaction(() => { add.run(8); db.exec("COMMIT"); })());
  attempt("rolled back by its own body", () => db.transaction(() => { add.run(9); db.exec("ROLLBACK"); throw new Error("after rollback"); })());
  attempt("rolled back by sqlite", () => db.transaction(() => { add.run(10); db.exec("INSERT OR ROLLBACK INTO t VALUES (1)"); })());
  say(JSON.stringify(ids(db)));
  say(db.inTransaction);
  attempt("deferred foreign key", () => {
    db.exec("CREATE TABLE f (t_id INTEGER REFERENCES t (id) DEFERRABLE INITIALLY DEFERRED)");
    db.transaction(() => { db.exec("INSERT INTO f VALUES (999)"); })();
  });
  say(db.inTransaction);
  db.close();
  attempt("closed", () => db.transaction(() => {})());
});

procedure("a closed connection", (say, attempt) => {
  const db = fresh();
  const open = db.prepare("SELECT 1");
  db.close();
  attempt("closed get", () => open.get());
  attempt("closed prepare", () => { db.prepare("SELECT 1"); });
  attempt("closed again", () => { db.close(); });
});

procedure("schema changes under a prepared statement", (say, attempt) => {
  const db = fresh();
  db.exec("INSERT INTO t VALUES (1)");
  const star = db.prepare("SELECT * FROM t");
  attempt("before", () => star.all());
  db.exec("ALTER TABLE t ADD COLUMN extra TEXT DEFAULT 'x'");
  attempt("after", () => star.all());
  attempt("get", () => star.get());
  db.exec("DROP TABLE t");
  attempt("dropped", () => star.all());
  db.close();
});

writeFileSync(new URL("../golden/procedures.json", import.meta.url), JSON.stringify(golden, null, 1) + "\n");
console.log(JSON.stringify(golden, null, 1));
