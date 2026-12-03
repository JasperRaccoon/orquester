/**
 * Knowledge Graph — the graphs on disk (multiple graphs spec, "Storage"): the knowledge base from
 * before graphs becomes the root graph where it is, every graph directory describes itself, a lost
 * record never hides a graph nor opens a private one, and deleting a graph removes that graph only.
 */

import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import { KNOWLEDGE_GRAPHS_MAX } from "@orquester/api";
import { KNOWLEDGE_ROOT_GRAPH_ID, knowledgeGraphPluginDir, knowledgeGraphRecordPath, knowledgeGraphTransferPath, knowledgeGraphsDir, knowledgeRuntimeDir } from "@orquester/config";

import { KnowledgeGraphRegistry } from "./graphs.ts";
import { silentLogger } from "./search/test-fakes.ts";

async function appdirOf(t: TestContext): Promise<string> {
  const appdir = await mkdtemp(join(tmpdir(), "kg-graphs-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  return appdir;
}

const exists = (path: string): Promise<boolean> => stat(path).then(() => true, () => false);
const open = (appdir: string) => KnowledgeGraphRegistry.open({ appdir, logger: silentLogger() });

/** The single knowledge base as a build from before graphs left it: entries, collections, the runtime. */
async function legacyBase(appdir: string): Promise<{ entry: string; runtime: string }> {
  const dir = knowledgeGraphPluginDir(appdir);
  const entry = join(dir, "entries", "ke_aaaaaaaaaaaa.md");
  const runtime = join(knowledgeRuntimeDir(appdir), "versions", "marker");
  await mkdir(join(dir, "entries"), { recursive: true });
  await mkdir(join(knowledgeRuntimeDir(appdir), "versions"), { recursive: true });
  await writeFile(entry, "---\nid: ke_aaaaaaaaaaaa\n---\nbody\n");
  await writeFile(join(dir, "collections.json"), JSON.stringify({ version: 1, collections: [] }));
  await writeFile(join(dir, "state.json"), "{}");
  await writeFile(runtime, "runtime");
  return { entry, runtime };
}

test("the knowledge base from before graphs opens as the root graph, open to chats without a profile, with no file moved", async (t) => {
  const appdir = await appdirOf(t);
  const { entry } = await legacyBase(appdir);
  const before = (await readdir(knowledgeGraphPluginDir(appdir))).sort();

  const registry = await open(appdir);
  const [main, ...others] = registry.list();
  assert.equal(others.length, 0);
  assert.deepEqual({ id: main!.info.id, name: main!.info.name, root: main!.info.root, globalChats: main!.info.globalChats }, { id: KNOWLEDGE_ROOT_GRAPH_ID, name: "Main", root: true, globalChats: true });
  assert.equal(main!.dir, knowledgeGraphPluginDir(appdir), "its files are the plugin directory itself");
  assert.equal(await readFile(entry, "utf8"), "---\nid: ke_aaaaaaaaaaaa\n---\nbody\n");
  assert.deepEqual((await readdir(knowledgeGraphPluginDir(appdir))).sort(), [...before, "graph.json", "graphs"].sort(), "only the record and graphs/ were added");
  assert.deepEqual(registry.notices(), []);

  // The record is stable: a second start reads it back, switch and name included.
  await registry.update(KNOWLEDGE_ROOT_GRAPH_ID, { name: "Apps and SaaS", globalChats: false });
  const again = await open(appdir);
  assert.deepEqual(again.list().map((graph) => [graph.info.id, graph.info.name, graph.info.globalChats]), [[KNOWLEDGE_ROOT_GRAPH_ID, "Apps and SaaS", false]]);
});

test("a new graph is private, lives in graphs/<id>, and comes back with its record; names are unique and the root graph has no subject", async (t) => {
  const appdir = await appdirOf(t);
  const registry = await open(appdir);
  const legal = await registry.create({ name: "  Legal  ", description: "Company documents", subject: "Contracts.\nBylaws." });
  assert.match(legal.info.id, /^kg_[a-z2-7]{10}$/);
  assert.deepEqual(
    { name: legal.info.name, globalChats: legal.info.globalChats, root: legal.info.root, subject: legal.info.subject },
    { name: "Legal", globalChats: false, root: false, subject: "Contracts.\nBylaws." }
  );
  assert.equal(legal.dir, join(knowledgeGraphsDir(appdir), legal.info.id));
  assert.equal(registry.defaultId(), KNOWLEDGE_ROOT_GRAPH_ID, "the root graph stays the default");
  assert.equal(registry.find("legal")?.info.id, legal.info.id, "found by name, whatever the case");

  await assert.rejects(registry.create({ name: "legal" }), (error: { code?: string }) => error.code === "KNOWLEDGE_GRAPH_EXISTS");
  await assert.rejects(registry.update(KNOWLEDGE_ROOT_GRAPH_ID, { name: "LEGAL" }), (error: { code?: string }) => error.code === "KNOWLEDGE_GRAPH_EXISTS");
  await assert.rejects(registry.create({ name: "" }), (error: { code?: string }) => error.code === "KNOWLEDGE_INVALID");
  // The root graph keeps the prompts written for it.
  assert.equal((await registry.update(KNOWLEDGE_ROOT_GRAPH_ID, { subject: "anything" }))?.info.subject, "");

  const again = await open(appdir);
  assert.deepEqual(again.list().map((graph) => graph.info.name), ["Main", "Legal"]);
  assert.equal(again.get(legal.info.id)?.info.subject, "Contracts.\nBylaws.");
});

test("a graph whose record is lost or unreadable is still a graph, and comes back private", async (t) => {
  const appdir = await appdirOf(t);
  await legacyBase(appdir);
  const first = await open(appdir);
  const legal = await first.create({ name: "Legal", globalChats: true });
  await mkdir(join(legal.dir, "entries"), { recursive: true });
  await writeFile(join(legal.dir, "entries", "ke_bbbbbbbbbbbb.md"), "x");

  // Both records are damaged after graphs existed: Main was open, Legal was open.
  await writeFile(knowledgeGraphRecordPath(knowledgeGraphPluginDir(appdir)), "{ not json");
  await rm(knowledgeGraphRecordPath(legal.dir));

  const registry = await open(appdir);
  assert.deepEqual(
    registry.list().map((graph) => [graph.info.id, graph.info.name, graph.info.globalChats]),
    [
      [KNOWLEDGE_ROOT_GRAPH_ID, "Main", false],
      [legal.info.id, legal.info.id, false]
    ],
    "neither is opened to chats without a profile by a record this build cannot read"
  );
  assert.equal(registry.notices().length, 2);
  assert.ok((await readdir(knowledgeGraphPluginDir(appdir))).some((name) => name.startsWith("graph.json.corrupt-")), "the unreadable record is moved aside, not written over");
  assert.equal(await readFile(join(legal.dir, "entries", "ke_bbbbbbbbbbbb.md"), "utf8"), "x");
});

test("deleting a graph removes that graph only; the root graph's own files go without the runtime or the other graphs; the last graph stays", async (t) => {
  const appdir = await appdirOf(t);
  const { entry, runtime } = await legacyBase(appdir);
  const registry = await open(appdir);
  const legal = await registry.create({ name: "Legal" });
  await mkdir(join(legal.dir, "entries"), { recursive: true });
  await writeFile(join(legal.dir, "entries", "ke_bbbbbbbbbbbb.md"), "x");

  // The root graph goes: its entries, collections and state, never runtime/ or graphs/.
  assert.equal(await registry.remove(KNOWLEDGE_ROOT_GRAPH_ID), true);
  await registry.removeFiles(KNOWLEDGE_ROOT_GRAPH_ID);
  assert.equal(await exists(entry), false);
  assert.deepEqual((await readdir(knowledgeGraphPluginDir(appdir))).sort(), ["graphs", "runtime"]);
  assert.equal(await readFile(runtime, "utf8"), "runtime");
  assert.equal(await readFile(join(legal.dir, "entries", "ke_bbbbbbbbbbbb.md"), "utf8"), "x");
  assert.deepEqual(registry.list().map((graph) => graph.info.name), ["Legal"]);
  assert.equal(registry.defaultId(), legal.info.id);

  await assert.rejects(registry.remove(legal.info.id), (error: { code?: string }) => error.code === "KNOWLEDGE_INVALID");
  // No root graph comes back by itself, and a new graph is never created in the plugin directory.
  const again = await open(appdir);
  assert.deepEqual(again.list().map((graph) => graph.info.id), [legal.info.id]);
  const other = await again.create({ name: "Other" });
  assert.notEqual(other.dir, knowledgeGraphPluginDir(appdir));

  // A non-root graph's directory goes whole.
  assert.equal(await again.remove(legal.info.id), true);
  await again.removeFiles(legal.info.id);
  assert.equal(await exists(legal.dir), false);
});

test("a deletion the daemon did not finish is finished at the next start, not undone", async (t) => {
  const appdir = await appdirOf(t);
  const registry = await open(appdir);
  const legal = await registry.create({ name: "Legal" });
  await mkdir(join(legal.dir, "entries"), { recursive: true });
  await writeFile(join(legal.dir, "entries", "ke_bbbbbbbbbbbb.md"), "x");
  // Marked deleted, then the daemon stops before the files go.
  assert.equal(await registry.remove(legal.info.id), true);
  assert.equal(await exists(legal.dir), true);

  const again = await open(appdir);
  assert.deepEqual(again.list().map((graph) => graph.info.name), ["Main"]);
  assert.equal(await exists(legal.dir), false);
});

test("a graph's files are moved aside in one step before they go: what a removal cut short leaves is never read as a graph", async (t) => {
  const appdir = await appdirOf(t);
  const registry = await open(appdir);
  const legal = await registry.create({ name: "Legal" });
  // The daemon stopped while removing the moved-aside directory: its record is gone, its entries are not.
  const aside = join(knowledgeGraphsDir(appdir), `.deleted-${legal.info.id}-1`);
  await mkdir(join(aside, "entries"), { recursive: true });
  await writeFile(join(aside, "entries", "ke_bbbbbbbbbbbb.md"), "x");
  await registry.remove(legal.info.id);
  await registry.removeFiles(legal.info.id);
  assert.deepEqual((await readdir(knowledgeGraphsDir(appdir))).sort(), [`.deleted-${legal.info.id}-1`], "the graph's own directory is gone whole");

  const again = await open(appdir);
  assert.deepEqual(again.list().map((graph) => graph.info.name), ["Main"]);
  assert.deepEqual(await readdir(knowledgeGraphsDir(appdir)), [], "the leftover is removed, not brought back as a graph");
  assert.deepEqual(again.notices(), []);
});

test(`at most ${KNOWLEDGE_GRAPHS_MAX} graphs`, async (t) => {
  const appdir = await appdirOf(t);
  const registry = await open(appdir);
  for (let n = registry.list().length; n < KNOWLEDGE_GRAPHS_MAX; n += 1) await registry.create({ name: `Graph ${n}` });
  await assert.rejects(registry.create({ name: "One too many" }), (error: { code?: string }) => error.code === "KNOWLEDGE_INVALID");
});

/** A graph file unpacked where an import leaves it: a `graphs/.transfer-…` directory with the graph's own files. */
async function unpackedImport(appdir: string, name: string): Promise<string> {
  const dir = knowledgeGraphTransferPath(appdir, name);
  await mkdir(join(dir, "entries"), { recursive: true });
  await writeFile(join(dir, "entries", "ke_bbbbbbbbbbbb.md"), "---\nid: ke_bbbbbbbbbbbb\n---\nbody\n");
  return dir;
}

test("an imported graph becomes a new private graph in one step, keeps the prompts it was built with, and a taken name is numbered", async (t) => {
  const appdir = await appdirOf(t);
  await legacyBase(appdir);
  const registry = await open(appdir);

  const first = await registry.adoptImported(await unpackedImport(appdir, "one"), { name: "Main", description: "Apps and SaaS.", subject: "", prompts: "original" });
  assert.deepEqual(
    { name: first.info.name, description: first.info.description, root: first.info.root, globalChats: first.info.globalChats, prompts: first.info.prompts },
    { name: "Main (2)", description: "Apps and SaaS.", root: false, globalChats: false, prompts: "original" }
  );
  assert.notEqual(first.info.id, KNOWLEDGE_ROOT_GRAPH_ID);
  assert.equal(first.dir, join(knowledgeGraphsDir(appdir), first.info.id));
  assert.equal(await readFile(join(first.dir, "entries", "ke_bbbbbbbbbbbb.md"), "utf8"), "---\nid: ke_bbbbbbbbbbbb\n---\nbody\n");
  assert.equal(await exists(knowledgeGraphTransferPath(appdir, "one")), false, "the unpacked directory IS the graph now");
  // The original prompts take no subject: one cannot be set on it, as on the root graph.
  assert.equal((await registry.update(first.info.id, { subject: "Legal documents." }))!.info.subject, "");

  const second = await registry.adoptImported(await unpackedImport(appdir, "two"), { name: "Legal", description: "", subject: "Contracts.", prompts: "neutral" });
  assert.deepEqual({ name: second.info.name, subject: second.info.subject, prompts: second.info.prompts }, { name: "Legal", subject: "Contracts.", prompts: "neutral" });
  assert.equal((await registry.update(second.info.id, { subject: "Contracts and bylaws." }))!.info.subject, "Contracts and bylaws.");

  // Each graph says its prompts; a graph made here says them by its place.
  const made = await registry.create({ name: "Notes" });
  const told = (list: ReturnType<typeof registry.list>) => Object.fromEntries(list.map((graph) => [graph.info.name, [graph.info.prompts, graph.info.globalChats]]));
  const expected = { Main: ["original", true], "Main (2)": ["original", false], Legal: ["neutral", false], Notes: ["neutral", false] };
  assert.deepEqual(told(registry.list()), expected);
  // All of it survives a restart.
  const again = await open(appdir);
  assert.deepEqual(told(again.list()), expected);
  assert.equal(again.get(made.info.id)!.info.subject, "");
});

test("an import is refused at the most graphs the plugin keeps, and what an import or export that did not finish left is removed at the next start", async (t) => {
  const appdir = await appdirOf(t);
  const registry = await open(appdir);
  for (let i = 1; i < KNOWLEDGE_GRAPHS_MAX; i += 1) await registry.create({ name: `Graph ${i}` });
  const dir = await unpackedImport(appdir, "over");
  await assert.rejects(registry.adoptImported(dir, { name: "One more", description: "", subject: "", prompts: "neutral" }), /already 20 graphs/);
  assert.equal(registry.list().length, KNOWLEDGE_GRAPHS_MAX);
  assert.equal(await exists(join(dir, "graph.json")), false, "no record was written for it");

  // The daemon stopped with an upload, an unpacked file and an export in flight.
  await writeFile(knowledgeGraphTransferPath(appdir, "abc.upload"), "zip bytes");
  await writeFile(knowledgeGraphTransferPath(appdir, "abc.zip"), "zip bytes");
  const again = await open(appdir);
  assert.equal(again.list().length, KNOWLEDGE_GRAPHS_MAX, "none of them is read as a graph");
  assert.deepEqual((await readdir(knowledgeGraphsDir(appdir))).filter((name) => name.startsWith(".")), []);
  assert.deepEqual(again.notices(), []);
});
