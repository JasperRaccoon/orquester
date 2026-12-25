// Runs every scenario below against the real better-sqlite3 and records what each step returned or threw.
// node crates/sqlite/tests/oracle/scenarios.mjs   (from apps/daemon-rs; writes tests/golden/scenarios.json)
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";

const daemon = new URL("../../../../../daemon/", import.meta.url);
const Database = createRequire(new URL("package.json", daemon))("better-sqlite3");
const { SCHEMA_STATEMENTS } = await import(new URL("src/agent-host/index/schema.ts", daemon).href);

const big = (v) => ({ $bigint: String(v) });
const blob = (...bytes) => ({ $blob: bytes });
const decode = (v) =>
  Array.isArray(v) ? v.map(decode)
  : v && typeof v === "object" ? "$bigint" in v ? BigInt(v.$bigint) : "$blob" in v ? Buffer.from(v.$blob)
    : Object.fromEntries(Object.entries(v).map(([k, x]) => [k, decode(x)]))
  : v;
const encode = (v) =>
  v === undefined ? { $undefined: true }
  : typeof v === "bigint" ? big(v)
  : typeof v === "number" && !Number.isFinite(v) ? { $number: String(v) }
  : Buffer.isBuffer(v) ? blob(...v)
  : Array.isArray(v) ? v.map(encode)
  : v && typeof v === "object" ? { $entries: Object.entries(v).map(([k, x]) => [k, encode(x)]) }
  : v;

const q = (sql, ...params) => ({ op: "all", sql, params });
const get = (sql, ...params) => ({ op: "get", sql, params });
const run = (sql, ...params) => ({ op: "run", sql, params });
const iterate = (sql, ...params) => ({ op: "iterate", sql, params });
const exec = (sql) => ({ op: "exec", sql });
const pragma = (source, simple = false) => ({ op: "pragma", source, simple });
const open = (file, options = {}, db = "main") => ({ op: "open", file, options, db });
const on = (db, step) => ({ ...step, db });
const modes = (step, ...calls) => ({ ...step, modes: calls });
const typed = "SELECT ? AS v, typeof(?) AS t";

const scenarios = {
  "numbers bind as reals, bigints as integers": [
    q(typed, 5, 5), q(typed, big(5), big(5)), q(typed, 1.5, 1.5), q(typed, -0, -0), q(typed, 1e300, 1e300),
    q(typed, null, null), q(typed, "x", "x"), q(typed, blob(0, 255), blob(0, 255)), q(typed, blob(), blob()),
    q(typed, "", ""), q("SELECT ? || '' AS s", 5), q("SELECT ? || '' AS s", big(5)), q("SELECT json_array(?, ?) AS j", 1, big(1)),
    exec("CREATE TABLE a (i INTEGER, r REAL, t TEXT, n NUMERIC, b BLOB, x)"),
    run("INSERT INTO a VALUES (?, ?, ?, ?, ?, ?)", 7, 7, 7, 7, 7, 7),
    run("INSERT INTO a VALUES (?, ?, ?, ?, ?, ?)", 7.5, 7.5, 7.5, 7.5, 7.5, 7.5),
    run("INSERT INTO a VALUES (?, ?, ?, ?, ?, ?)", "12", "12", "12", "12", "12", "12"),
    q("SELECT *, typeof(i) ti, typeof(r) tr, typeof(t) tt, typeof(n) tn, typeof(b) tb, typeof(x) tx FROM a")
  ],
  "integers beyond 2^53": [
    q("SELECT 9007199254740992 a, 9007199254740993 b, -9007199254740993 c, 9223372036854775807 d, -9223372036854775808 e"),
    modes(q("SELECT 9007199254740993 b, 1 c, 1.5 d, 'x' e, NULL f"), ["safeIntegers", true]),
    run("CREATE TABLE t (id INTEGER PRIMARY KEY)"), run("INSERT INTO t VALUES (?)", big("4611686018427387905")),
    modes(q("SELECT id, typeof(id) t FROM t"), ["safeIntegers", true]), q("SELECT id FROM t"),
    q("SELECT 9e999 AS inf, -9e999 AS ninf, 0.0 AS zero, 1e21 AS big, 0.1 + 0.2 AS sum")
  ],
  "text": [
    q("SELECT ? AS s, length(?) AS n", "héllo 🙂 日本", "héllo 🙂 日本"), q("SELECT ? AS s", "a\0b"),
    q("SELECT CAST(x'ff41c3' AS TEXT) AS s, CAST(x'f09f98' AS TEXT) AS cut, CAST(x'eda080' AS TEXT) AS surrogate"),
    q("SELECT char(0, 65) AS s"), q("SELECT x'' AS b, x'00ff' AS c"), q("SELECT 'ñ' AS \"columna ñ\""),
    q("SELECT 1 -- a comment\n"), q("SELECT 1; /* one */ -- two\n ;; \t"), q("SELECT 'a;b' AS s;"), q("  \n SELECT 2 AS two")
  ],
  "row shapes": [
    exec("CREATE TABLE a (id INTEGER, name TEXT); CREATE TABLE b (id INTEGER, a_id INTEGER); INSERT INTO a VALUES (1, 'x'); INSERT INTO b VALUES (9, 1), (10, 1)"),
    q("SELECT * FROM a JOIN b ON a.id = b.a_id ORDER BY b.id"), q("SELECT 1, 2, 'z' AS z, 3 AS \"0\", 4 AS \"01\""),
    ...["pluck", "raw", "expand"].flatMap((m) => [
      modes(q("SELECT *, 1 + 1 AS two FROM a JOIN b ON a.id = b.a_id ORDER BY b.id"), [m, true]),
      modes(get("SELECT *, 1 + 1 AS two FROM a JOIN b ON a.id = b.a_id ORDER BY b.id"), [m, true]),
      modes(iterate("SELECT *, 1 + 1 AS two FROM a JOIN b ON a.id = b.a_id ORDER BY b.id"), [m, true]),
      modes(get("SELECT * FROM a WHERE 0"), [m, true]),
      modes(run("DELETE FROM a WHERE 0"), [m, true])
    ]),
    modes(q("SELECT id, name FROM a"), ["raw", true], ["raw", false]), modes(q("SELECT id, name FROM a"), ["raw", true], ["pluck", false]),
    modes(q("SELECT id, name FROM a"), ["raw", true], ["pluck", true]),
    get("SELECT * FROM a WHERE id = ?", 2), q("SELECT * FROM a WHERE id = ?", 2), iterate("SELECT * FROM a WHERE id = ?", 2),
    { op: "columns", sql: "SELECT a.id, name AS n, id + 1, count(*) c FROM a" }, { op: "columns", sql: "DELETE FROM a" },
    { op: "info", sql: "SELECT 1" }, { op: "info", sql: "DELETE FROM a" }, { op: "info", sql: "INSERT INTO a VALUES (1, 2) RETURNING id" },
    { op: "info", sql: "BEGIN" }, { op: "info", sql: "PRAGMA journal_mode" }
  ],
  "parameters": [
    q("SELECT ? a, ? b", 1, 2), q("SELECT ? a, ? b", [1, 2]), q("SELECT ? a, ? b, ? c", 1, [2], [3]), q("SELECT ? a, ? b", [1], 2, []),
    q("SELECT ? a, ? b", 1), q("SELECT ? a", 1, 2), q("SELECT ? a"), q("SELECT 1 a", 1), q("SELECT 1 a", []), q("SELECT 1 a", {}),
    q("SELECT :a a, @b b, $c c", { a: 1, b: 2, c: 3 }), q("SELECT :a a, :a again", { a: 1, extra: true }),
    q("SELECT :a a", {}), q("SELECT :a a"), q("SELECT :a a", 1), q("SELECT ? a", { a: 1 }), q("SELECT ? a, :b b", { b: 2 }, 1),
    q("SELECT ? a, :b b", 1), q("SELECT ? a, :b b", 1, { b: 2 }), q("SELECT ? a, :b b", { b: 2 }), q("SELECT :a a", { a: 1 }, { a: 2 }),
    q("SELECT ?2 a, ?1 b", { 1: "one", 2: "two" }), q("SELECT ?2 a, ?1 b", 1, 2), q("SELECT ?1 a, ?1 b", { 1: 5 }),
    q("SELECT ? a", true), q("SELECT ? a", [[1]]), q("SELECT ? a", [{ b: 1 }]), q("SELECT :a a", { a: false }), q("SELECT :a a", { a: [1] }),
    q("SELECT :ñ v", { ñ: 1 }), q("SELECT :a v, :b w", { a: 1 }), q("SELECT ? a", null), run("SELECT ?", 1)
  ],
  "bind for good": [
    exec("CREATE TABLE t (a, b)"),
    { op: "bound", sql: "SELECT ? a, ? b", bind: [1, "x"], then: [["all"], ["get"], ["iterate"], ["all", 1], ["bind", 1, 2]] },
    { op: "bound", sql: "INSERT INTO t VALUES (:a, :b)", bind: [{ a: 1, b: 2 }], then: [["run"], ["run"], ["get"], ["run", { a: 1, b: 2 }]] },
    { op: "bound", sql: "SELECT ? a", bind: [], then: [["all", 1]] }, { op: "bound", sql: "SELECT 1 a", bind: [], then: [["all"], ["bind"]] },
    q("SELECT * FROM t")
  ],
  "statement and script errors": [
    q(""), q("  -- nothing\n"), q(";;"), q("SELECT 1; SELECT 2"), q("SELECT 1; x"), q("SELEC 1"), q("SELECT * FROM missing"),
    q("SELECT missing"), q("SELECT \"dqs\""), q("SELECT nofunc(1)"), q("SELECT (1"), q("SELECT 'open"), q("SELECT 1 /* open"),
    q("SELECT 1 - "), q("SELECT 'x\0y'"), q("SELECT 1 FROM (SELECT 1) LIMIT 'x'"), q("SELECT json('{bad')"), q("SELECT abs(-9223372036854775808)"),
    run("CREATE TABLE t (id INTEGER PRIMARY KEY)"), run("CREATE TABLE t (id)"), q("INSERT INTO t VALUES (1)"), get("INSERT INTO t VALUES (1)"),
    iterate("INSERT INTO t VALUES (1)"), run("INSERT INTO t VALUES (1)"), run("SELECT * FROM t"), q("INSERT INTO t VALUES (5) RETURNING id"),
    run("INSERT INTO t VALUES ('text')"), run("INSERT INTO t VALUES (?)", 1.5), run("INSERT INTO t VALUES (?)", 2),
    exec(""), exec("  ;; -- nothing"), exec("INSERT INTO t VALUES (10); INSERT INTO t VALUES (11); INSERT INTO t VALUES (10); INSERT INTO t VALUES (12)"),
    exec("SELECT 1; bad"), exec("SELECT ?"), exec("SELECT * FROM t;"), q("SELECT id FROM t"), run("COMMIT"), run("ROLLBACK"), run("RELEASE x"),
    run("PRAGMA journal_mode"), run("DETACH nope")
  ],
  "constraints": [
    exec(`CREATE TABLE p (id INTEGER PRIMARY KEY, u TEXT UNIQUE, n TEXT NOT NULL, c INTEGER CHECK (c > 0), CONSTRAINT named CHECK (c < 100));
      CREATE TABLE k (a, b, PRIMARY KEY (a, b)) WITHOUT ROWID; CREATE TABLE f (p_id INTEGER REFERENCES p (id));
      CREATE TABLE s (i INTEGER) STRICT; CREATE TRIGGER tr BEFORE DELETE ON p BEGIN SELECT RAISE(ABORT, 'no deletes'); END;
      INSERT INTO p VALUES (1, 'a', 'n', 1); INSERT INTO k VALUES (1, 1)`),
    run("INSERT INTO p VALUES (1, 'b', 'n', 1)"), run("INSERT INTO p VALUES (2, 'a', 'n', 1)"), run("INSERT INTO p VALUES (2, 'b', NULL, 1)"),
    run("INSERT INTO p VALUES (2, 'b', 'n', 0)"), run("INSERT INTO p VALUES (2, 'b', 'n', 100)"), run("INSERT INTO k VALUES (1, 1)"),
    run("INSERT INTO f VALUES (?)", 77), run("INSERT INTO s VALUES ('x')"), run("DELETE FROM p"), exec("INSERT INTO p VALUES (1, 'b', 'n', 1)"),
    run("INSERT OR IGNORE INTO p VALUES (1, 'b', 'n', 1)"), run("INSERT INTO p VALUES (3, 'c', 'n', 1)"), run("UPDATE p SET n = 'm'"),
    run("UPDATE p SET n = 'm' WHERE 0"), run("CREATE TABLE after (x)"), run("INSERT INTO p (n) VALUES ('x') ON CONFLICT DO NOTHING RETURNING id"), pragma("foreign_keys", true)
  ],
  "pragmas and build options": [
    pragma("user_version"), pragma("user_version", true), pragma("user_version = 7"), pragma("user_version", true), pragma("nonexistent"),
    pragma("nonexistent", true), pragma("user_version; SELECT 1"), pragma("quick_check", true), pragma("quick_check"), pragma("table_info(sqlite_master)"),
    pragma("cache_size", true), pragma("synchronous", true), pragma("bad syntax here"), pragma(""), pragma("journal_mode = WAL", true), pragma("busy_timeout", true),
    q("SELECT sqlite_version() v"), q("SELECT 'ab' LIKE x'6162' AS l"), q("SELECT sqrt(16) s, soundex('robert') x, percentile(1, 50) p"),
    run("CREATE VIRTUAL TABLE r USING rtree (id, a, b)"), run("CREATE VIRTUAL TABLE f4 USING fts4 (x)"), run("CREATE VIRTUAL TABLE nope USING nope (x)"),
    q("SELECT name FROM pragma_compile_options LIMIT 0"), run("UPDATE sqlite_master SET name = 'x'")
  ],
  "files": [
    open("{dir}/none/x.sqlite"), open("{dir}/x.sqlite", { fileMustExist: true }), open("{dir}/x.sqlite", { readonly: true }), open("{dir}"),
    open(":memory:", { readonly: true }), open("", { readonly: true }), open("{dir}/x.sqlite", { timeout: -1 }), open("{dir}/x.sqlite", { timeout: 2147483648 }),
    open("", {}, "temp"), on("temp", { op: "db" }), open(" :memory: ", {}, "trimmed"), on("trimmed", { op: "db" }),
    open("{dir}/x.sqlite"), { op: "db" }, pragma("journal_mode = WAL", true), pragma("synchronous", true), pragma("synchronous = NORMAL"), pragma("synchronous", true),
    exec("CREATE TABLE t (x)"), run("INSERT INTO t VALUES (1)"),
    open("{dir}/x.sqlite", { readonly: true }, "ro"), on("ro", { op: "db" }), on("ro", q("SELECT * FROM t")), on("ro", run("INSERT INTO t VALUES (2)")),
    on("ro", pragma("journal_mode", true)), on("ro", exec("CREATE TABLE u (x)")),
    open("{dir}/x.sqlite", { timeout: 0 }, "other"), exec("BEGIN IMMEDIATE"), { op: "db" }, on("other", exec("BEGIN IMMEDIATE")), on("other", run("INSERT INTO t VALUES (3)")),
    on("other", q("SELECT count(*) c FROM t")), exec("ROLLBACK"), on("other", run("INSERT INTO t VALUES (3)")),
    on("other", exec("BEGIN")), on("other", q("SELECT count(*) c FROM t")), run("INSERT INTO t VALUES (4)"), on("other", run("INSERT INTO t VALUES (5)")),
    { op: "close" }, { op: "close" }, { op: "db" }, q("SELECT 1"), exec("SELECT 1"), pragma("user_version"),
    { op: "garbage", file: "{dir}/bad.sqlite", text: "this is not a database, at all; it is only some text that is long enough\n".repeat(20) },
    open("{dir}/bad.sqlite", {}, "bad"), on("bad", pragma("journal_mode = WAL")), on("bad", q("SELECT * FROM sqlite_master")), on("bad", pragma("quick_check", true)),
    { op: "garbage", file: "{dir}/empty.sqlite", text: "" }, open("{dir}/empty.sqlite", {}, "empty"), on("empty", pragma("quick_check", true)),
    open("file:{dir}/uri.sqlite?mode=memory", {}, "uri"), open("{dir}/ñandú 日本.sqlite", {}, "unicode"), on("unicode", { op: "db" }), on("unicode", exec("CREATE TABLE t (x)"))
  ],
  "the thread index's schema and its kinds of query": [
    ...SCHEMA_STATEMENTS.map(exec),
    run("INSERT INTO meta (key, value) VALUES (?, ?)", "schema_version", "5"), get("SELECT value FROM meta WHERE key = ?", "schema_version"),
    q("SELECT name FROM sqlite_master WHERE type = 'table'"),
    run("INSERT INTO threads (thread_id, project_path, title, last_seq, last_byte, updated_at) VALUES (?, ?, ?, ?, ?, ?)", "t1", "/p", "Título", 12, 3456, "2026-01-01T00:00:00.000Z"),
    q("SELECT * FROM threads"),
    run("INSERT INTO message_docs (thread_id, message_id, seq, first_seq, first_byte, first_length, role, agent_id, turn_id, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)", "t1", "m1", 3, 3, 0, 10, "user", null, null, "x"),
    run("INSERT INTO messages_fts (rowid, text, thread_id, message_id, turn_id, role, seq, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", 1, "Un café con leche, por favor", "t1", "m1", null, "user", 3, "x"),
    run("INSERT INTO messages_fts (rowid, text, thread_id, message_id, turn_id, role, seq, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)", 2, "The quick brown fox", "t1", "m2", "turn", "assistant", 4, "y"),
    q("SELECT rowid, *, typeof(seq) ts FROM messages_fts ORDER BY rowid"),
    q("SELECT message_id, snippet(messages_fts, 0, '«', '»', '…', 3) AS s, bm25(messages_fts) < 0 AS ranked FROM messages_fts WHERE messages_fts MATCH ? ORDER BY rank LIMIT ?", '"cafe"', 50),
    q("SELECT message_id FROM messages_fts WHERE messages_fts MATCH ?", '"unbalanced'), q("SELECT message_id FROM messages_fts WHERE messages_fts MATCH ?", ""),
    q("SELECT value FROM json_each(?)", '["a","b",3]'), run("DELETE FROM messages_fts WHERE rowid = ?", 1), run("DELETE FROM messages_fts WHERE rowid IN (SELECT rowid FROM messages_fts WHERE seq >= ?)", 4),
    run("INSERT INTO turns VALUES ('t1', 'a', 1, NULL, 'x', NULL, NULL, 1, 2, 3, 4) ON CONFLICT (thread_id, turn_id) DO UPDATE SET ordinal = excluded.ordinal"),
    run("INSERT INTO turns VALUES ('t1', 'a', 9, NULL, 'x', NULL, NULL, 1, 2, 3, 4) ON CONFLICT (thread_id, turn_id) DO UPDATE SET ordinal = excluded.ordinal"),
    get("SELECT COUNT(*) AS total, max(ordinal) o FROM turns WHERE thread_id = ?", "t1"), get("SELECT max(ordinal) o FROM turns WHERE thread_id = ?", "none")
  ]
};

const golden = {};
for (const [title, steps] of Object.entries(scenarios)) {
  const dir = mkdtempSync(join(tmpdir(), "sqlite-oracle-"));
  const here = (s) => s.replaceAll("{dir}", dir);
  const dbs = { main: title === "files" ? null : new Database(":memory:") };
  golden[title] = steps.map((step) => {
    const name = step.db ?? "main";
    const db = dbs[name];
    const params = decode(step.params ?? []);
    const prepared = () => {
      const stmt = db.prepare(step.sql);
      for (const [method, value] of step.modes ?? []) stmt[method](value);
      return stmt;
    };
    const attempt = (f) => {
      try {
        return { value: encode(f()) };
      } catch (e) {
        return { error: { name: e.name, message: e.message.replaceAll(dir, "{dir}"), ...(e.code ? { code: e.code } : {}) } };
      }
    };
    const outcome = attempt(() => {
      switch (step.op) {
        case "all": case "get": case "run": return prepared()[step.op](...params);
        case "iterate": return [...prepared().iterate(...params)];
        case "exec": db.exec(step.sql); return null;
        case "pragma": return db.pragma(step.source, { simple: step.simple });
        case "columns": return prepared().columns();
        case "info": { const s = prepared(); return { reader: s.reader, readonly: s.readonly, source: s.source, busy: s.busy }; }
        case "bound": {
          const s = prepared().bind(...decode(step.bind));
          return step.then.map(([m, ...p]) => attempt(() => {
            const r = s[m](...decode(p));
            return m === "iterate" ? [...r] : m === "bind" ? null : r;
          }));
        }
        case "open": dbs[name] = new Database(here(step.file), step.options); return null;
        case "db": return { name: db.name.replaceAll(dir, "{dir}"), open: db.open, inTransaction: db.inTransaction, readonly: db.readonly, memory: db.memory };
        case "close": db.close(); return null;
        case "garbage": writeFileSync(here(step.file), step.text); return null;
      }
      throw new Error(`unknown op ${step.op}`);
    });
    return { step, ...outcome };
  });
  for (const db of Object.values(dbs)) db?.close();
  rmSync(dir, { recursive: true, force: true });
}
writeFileSync(new URL("../golden/scenarios.json", import.meta.url), JSON.stringify(golden, null, 1) + "\n");
console.log(Object.values(golden).flat().length, "steps");
