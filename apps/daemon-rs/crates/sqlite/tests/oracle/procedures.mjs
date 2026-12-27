// What control flow does under the real better-sqlite3: transactions, open iterators, closing, backups. Each procedure
// logs lines; tests/procedures.rs runs the same procedures and compares the logs.
// node crates/sqlite/tests/oracle/procedures.mjs   (from apps/daemon-rs; writes tests/golden/procedures.json)
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";

const Database = createRequire(new URL("../../../../../daemon/package.json", import.meta.url))("better-sqlite3");
const golden = {};
const dir = mkdtempSync(join(tmpdir(), "sqlite-oracle-"));
async function procedure(name, body) {
  const log = [];
  const say = (what) => log.push(String(what).replaceAll(dir, "{dir}"));
  const attempt = (label, f) => {
    try {
      const r = f();
      say(`${label}: ok${r === undefined ? "" : ` ${JSON.stringify(r)}`}`);
    } catch (e) {
      say(`${label}: ${e.name}: ${e.message}${e.code ? ` [${e.code}]` : ""}`);
    }
  };
  await body(say, attempt);
  golden[name] = log;
}
const fresh = () => {
  const db = new Database(":memory:");
  db.exec("CREATE TABLE t (id INTEGER PRIMARY KEY)");
  return db;
};
const ids = (db) => db.prepare("SELECT id FROM t ORDER BY id").pluck().all();

await procedure("transactions", (say, attempt) => {
  const db = fresh();
  const add = db.prepare("INSERT INTO t VALUES (?)");
  attempt("commit", () => db.transaction(() => { add.run(1); return db.inTransaction; })());
  attempt("rollback", () => db.transaction(() => { add.run(2); throw new RangeError("mine"); })());
  attempt("failed statement", () => db.transaction(() => { add.run(3); add.run(3); })());
  attempt("nested", () => db.transaction(() => {
    add.run(4);
    attempt("inner", () => db.transaction(() => { add.run(5); throw new Error("inner"); })());
    attempt("inner immediate", () => db.transaction(() => { add.run(6); }).immediate());
    return ids(db);
  })());
  attempt("nested, outer fails", () => db.transaction(() => {
    db.transaction(() => { add.run(7); })();
    throw new Error("outer");
  })());
  for (const behavior of ["deferred", "immediate", "exclusive"]) attempt(behavior, () => db.transaction(() => { add.run(behavior.length * 100); })[behavior]());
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
  const it = db.prepare("SELECT id FROM t").iterate();
  it.next();
  attempt("under an iterator", () => db.transaction(() => {})());
  it.return();
  db.close();
  attempt("closed", () => db.transaction(() => {})());
});

await procedure("iterators", (say, attempt) => {
  const db = fresh();
  db.exec("INSERT INTO t VALUES (1), (2), (3)");
  const stmt = db.prepare("SELECT id FROM t WHERE id > ? ORDER BY id");
  const it = stmt.iterate(0);
  say(JSON.stringify(it.next().value));
  say(stmt.busy);
  attempt("get, same statement", () => stmt.get(0));
  attempt("bind, same statement", () => { stmt.bind(0); });
  attempt("pluck, same statement", () => { stmt.pluck(); });
  attempt("columns, same statement", () => stmt.columns().length);
  attempt("another read", () => db.prepare("SELECT id FROM t WHERE id = 2").get());
  attempt("a write", () => db.prepare("INSERT INTO t VALUES (9)").run());
  attempt("exec", () => { db.exec("SELECT 1"); });
  attempt("pragma", () => db.pragma("user_version"));
  attempt("close", () => { db.close(); });
  say(JSON.stringify(it.next().value));
  it.return();
  say(stmt.busy);
  attempt("after return", () => stmt.get(0));
  for (const row of stmt.iterate(1)) { say(JSON.stringify(row)); break; }
  attempt("after break", () => db.prepare("INSERT INTO t VALUES (9)").run());
  say(JSON.stringify([...stmt.iterate(0)]));
  const failing = db.prepare("SELECT CASE WHEN id = 2 THEN abs(-9223372036854775808) ELSE id END v FROM t ORDER BY id").iterate();
  say(JSON.stringify(failing.next().value));
  attempt("a failing row", () => failing.next());
  say(failing.next().done);
  attempt("after the failure", () => { db.exec("DELETE FROM t WHERE id = 9"); });
  const open = db.prepare("SELECT 1");
  db.close();
  attempt("closed get", () => open.get());
  attempt("closed bind", () => { open.bind(); });
  attempt("closed columns", () => open.columns());
  attempt("closed pluck", () => { open.pluck(); });
  attempt("closed prepare", () => { db.prepare("SELECT 1"); });
  attempt("closed again", () => { db.close(); });
});

await procedure("schema changes under a prepared statement", (say, attempt) => {
  const db = fresh();
  db.exec("INSERT INTO t VALUES (1)");
  const star = db.prepare("SELECT * FROM t");
  attempt("before", () => star.all());
  db.exec("ALTER TABLE t ADD COLUMN extra TEXT DEFAULT 'x'");
  attempt("after", () => star.all());
  attempt("get", () => star.get());
  attempt("iterate", () => [...star.iterate()]);
  db.exec("DROP TABLE t");
  attempt("dropped", () => star.all());
  db.defaultSafeIntegers(true);
  attempt("safe integers by default", () => typeof db.prepare("SELECT 1").pluck().get());
  db.close();
});

await procedure("backups", async (say, attempt) => {
  const db = fresh();
  const add = db.prepare("INSERT INTO t VALUES (?)");
  db.transaction(() => { for (let i = 0; i < 60000; i++) add.run(i); })();
  const tried = async (label, f) => {
    try { say(`${label}: ${JSON.stringify(await f())}`); }
    catch (e) { say(`${label}: ${e.name}: ${e.message}${e.code ? ` [${e.code}]` : ""}`); }
  };
  await tried("whole", () => db.backup(join(dir, "a.sqlite")));
  const copy = new Database(join(dir, "a.sqlite"), { readonly: true });
  say(copy.prepare("SELECT count(*) FROM t").pluck().get());
  copy.close();
  await tried("over an existing file", () => db.backup(join(dir, "a.sqlite")));
  const seen = [];
  await tried("with progress", () => db.backup(join(dir, "b.sqlite"), { progress: (p) => { seen.push(p.remainingPages); return seen.length === 1 ? 10 : undefined; } }));
  say(JSON.stringify(seen));
  await tried("empty name", () => db.backup(" "));
  await tried("memory", () => db.backup(":memory:"));
  await tried("no directory", () => db.backup(join(dir, "none", "x.sqlite")));
  await tried("no such attached", () => db.backup(join(dir, "c.sqlite"), { attached: "nope" }));
  await tried("empty attached", () => db.backup(join(dir, "c.sqlite"), { attached: "" }));
  await tried("closed meanwhile", () => db.backup(join(dir, "d.sqlite"), { progress: () => { db.close(); } }));
  say(existsSync(join(dir, "d.sqlite")));
  await tried("closed", () => db.backup(join(dir, "e.sqlite")));
});

rmSync(dir, { recursive: true, force: true });
writeFileSync(new URL("../golden/procedures.json", import.meta.url), JSON.stringify(golden, null, 1) + "\n");
console.log(JSON.stringify(golden, null, 1));
