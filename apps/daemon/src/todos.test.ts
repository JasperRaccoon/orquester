/**
 * TodoListManager persistence: a file this build cannot use, wholly or in part, is never written
 * over, and overlapping changes are written one after another through the one
 * tmp file, so none fails and the file on disk ends with every change (the shared
 * `${indexPath}.tmp` race).
 */
import assert from "node:assert/strict";
import { mkdir, mkdtemp, readdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { TodoListManager } from "./todos.ts";

test("overlapping persists never share the tmp file: every change reaches the file, nothing fails, no tmp is left", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-persist-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const indexPath = join(dir, "todos.json");
  const errors: unknown[] = [];
  const original = console.error;
  console.error = (...args: unknown[]) => void errors.push(args);
  t.after(() => {
    console.error = original;
  });
  const todos = new TodoListManager(indexPath);
  const created = await Promise.all(Array.from({ length: 25 }, (_, i) => todos.create("project", "/w/acme/api", `T${i}`)));
  await Promise.all(created.map((record, i) => todos.update(record.id, { body: `- [x] item ${i}` })));
  assert.deepEqual(errors, [], "no write failed (a shared tmp renamed twice fails ENOENT)");
  const reloaded = new TodoListManager(indexPath);
  await reloaded.load();
  const listed = reloaded.list("project", "/w/acme/api");
  assert.equal(listed.length, 25);
  assert.ok(listed.every((record) => /^- \[x\] item \d+$/.test(record.body)), "the newest state is on disk");
  assert.deepEqual((await readdir(dir)).sort(), ["todos.json"]);
});

const record = (id: string, over: Record<string, unknown> = {}) => ({
  id, name: id, scope: "project", refKey: "/w/acme/api", body: "", createdAt: "2026-01-01T00:00:00.000Z", updatedAt: "2026-01-01T00:00:00.000Z", ...over
});

test("a list this build cannot read does not hide the others, and every rewrite puts it back", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-tolerant-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const indexPath = join(dir, "todos.json");
  const newer = record("newer", { scope: "organization", colour: "red" });
  const a = record("a", { colour: "blue" }); // it reads, with a field this build does not know
  await writeFile(indexPath, JSON.stringify({ version: 1, todos: [a, newer, record("b")], theme: "kept" }));
  const todos = new TodoListManager(indexPath, { warn() {} });
  await todos.load();
  assert.deepEqual(todos.list("project", "/w/acme/api").map((todo) => todo.id), ["a", "b"]);
  await todos.delete("b");
  assert.deepEqual(JSON.parse(await readFile(indexPath, "utf8")), { version: 1, todos: [a, newer], theme: "kept" });
});

test("a list whose project or name is no text is refused and not created", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-odd-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const todos = new TodoListManager(join(dir, "todos.json"), { warn() {} });
  const five = 5 as unknown as string;
  await assert.rejects(todos.create("project", five), { name: "TodoError", status: 400, message: "refKey required" });
  await assert.rejects(todos.create("project", "/w/acme/api", five), { name: "TodoError", status: 400, message: "name must be a string" });
  assert.deepEqual(await readdir(dir), []);
});

test("a change whose name or body is no text is refused and changes nothing", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-odd-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const todos = new TodoListManager(join(dir, "todos.json"), { warn() {} });
  const made = await todos.create("project", "/w/acme/api", "plan");
  const before = { ...made };
  for (const key of ["name", "body"]) {
    await assert.rejects(todos.update(made.id, { [key]: 5 }), { name: "TodoError", status: 400, message: `${key} must be a string` });
  }
  assert.deepEqual(todos.get(made.id), before);
});

test("an index that does not parse is moved aside before the first change is written", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-corrupt-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const indexPath = join(dir, "todos.json");
  await writeFile(indexPath, "{ not json");
  const todos = new TodoListManager(indexPath, { warn() {} });
  await todos.load();
  await todos.create("project", "/w/acme/api", "new");
  const aside = (await readdir(dir)).filter((name) => name.startsWith("todos.json.corrupt-"));
  assert.equal(aside.length, 1);
  assert.equal(await readFile(join(dir, aside[0]!), "utf8"), "{ not json");
  assert.equal(JSON.parse(await readFile(indexPath, "utf8")).todos.length, 1);
});

test("an index that cannot be read refuses every change until the next start", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "todos-unreadable-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  // A directory in the file's place: every read fails, for root too.
  const indexPath = join(dir, "todos.json");
  await mkdir(indexPath);
  const todos = new TodoListManager(indexPath, { warn() {} });
  await todos.load();
  for (const change of [
    () => todos.create("project", "/w/acme/api", "new"),
    () => todos.create("project", "/w/acme/api", 5 as unknown as string),
    () => todos.update("a", { name: "x" }),
    () => todos.delete("a")
  ]) {
    await assert.rejects(change, { name: "TodoError", status: 503 });
  }
  assert.deepEqual(todos.list("project", "/w/acme/api"), []);
});
