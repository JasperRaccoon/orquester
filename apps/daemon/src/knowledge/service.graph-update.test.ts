/**
 * Which graph a graph file updates, as the service decides it on import: lineage ids minted by an
 * export and kept, a copy's record and baseline written by its import, and the refusals that never
 * offer an update (the source's own graph, a graph made here, a copy of another lineage, a file
 * two graphs could be the copy of). The preview and the update themselves are tested with
 * `update-preview.ts` and `update-build.ts`.
 */

import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import { KNOWLEDGE_ROOT_GRAPH_ID, knowledgeCollectionsPath, knowledgeEntriesDir, knowledgeGraphDir, knowledgeGraphPluginDir, knowledgeGraphRecordPath, knowledgeGraphsDir, knowledgeStatePath } from "@orquester/config";

import { KnowledgeGraphRegistry } from "./graphs.ts";
import { silentLogger } from "./search/test-fakes.ts";
import { KnowledgeService } from "./service.ts";
import { KnowledgeError } from "./store/errors.ts";
import { FakeKnowledgePlugins, FakeRuntime, fakeEmbedders } from "./test-fakes.ts";
import { FAKE_RUNTIME } from "./linking/testing.ts";
import { baselineOf, readGraphBaseline } from "./transfer/baseline.ts";
import { peekGraphFile, writeGraphFile } from "./transfer/graph-file.ts";

const A = "ke_aaaaaaaaaaaa";
const B = "ke_bbbbbbbbbbbb";
const C = "ke_cccccccccccc";
const SOURCE = "kl_aaaaaaaaaaaaaaaa";
const OTHER = "kl_bbbbbbbbbbbbbbbb";
const CONTRACTS = "kc_aaaaaaaaaa";

function entryFile(id: string, collections: string[] = []): string {
  const listed = collections.length > 0 ? `collections:\n${collections.map((collection) => `  - ${collection}`).join("\n")}\n` : "";
  return `---\nid: ${id}\ntitle: Document ${id}\nkind: contract\nsavedAt: 2026-11-01T08:00:00.000Z\n${listed}contentHash: ${"ab".repeat(32)}\n---\nThe text of ${id}.\n`;
}

async function putEntries(appdir: string, graphDir: string, ids: string[]): Promise<void> {
  await mkdir(knowledgeEntriesDir(appdir, graphDir), { recursive: true });
  for (const id of ids) await writeFile(join(knowledgeEntriesDir(appdir, graphDir), `${id}.md`), entryFile(id));
}

async function setup(t: TestContext) {
  const appdir = await mkdtemp(join(tmpdir(), "kg-update-"));
  const elsewhere = await mkdtemp(join(tmpdir(), "kg-update-source-"));
  const runtime = new FakeRuntime();
  runtime.set(FAKE_RUNTIME);
  const knowledge = new KnowledgeService({
    appdir,
    plugins: new FakeKnowledgePlugins(true),
    accounts: { list: () => ({ accounts: [] }) },
    session: () => null,
    profiles: { list: async () => ({ profiles: [], errors: [] }), read: async () => Promise.reject(new Error("no profiles")) },
    publisher: { publish: () => undefined },
    runtime,
    embedders: fakeEmbedders().factory,
    logger: silentLogger()
  });
  t.after(async () => {
    await knowledge.stop();
    await rm(appdir, { recursive: true, force: true });
    await rm(elsewhere, { recursive: true, force: true });
  });
  /** The graphs on disk before the service reads them. */
  const registry = () => KnowledgeGraphRegistry.open({ appdir, logger: silentLogger() });
  const start = async () => {
    await knowledge.start();
    await knowledge.settled();
  };
  /** A graph file another server exported: these entries (all in one collection), under this lineage id (none: from before updates). */
  const fileOf = async (name: string, ids: string[], lineageId?: string, sourceLineageId?: string): Promise<string> => {
    const graphDir = join(elsewhere, name);
    await mkdir(knowledgeEntriesDir(elsewhere, graphDir), { recursive: true });
    for (const id of ids) await writeFile(join(knowledgeEntriesDir(elsewhere, graphDir), `${id}.md`), entryFile(id, [CONTRACTS]));
    const at = "2026-12-01T00:00:00.000Z";
    await writeFile(knowledgeCollectionsPath(elsewhere, graphDir), JSON.stringify({ version: 1, collections: [{ id: CONTRACTS, name: "Contracts", description: "", color: "chart-1", createdAt: at, updatedAt: at }] }));
    const path = join(elsewhere, `${name}.orquester-graph.zip`);
    await writeGraphFile({
      path,
      appdir: elsewhere,
      graphDir,
      graph: { name: "Legal", description: "Company legal documents.", subject: "Contracts.", prompts: "neutral", ...(lineageId ? { lineageId } : {}), ...(sourceLineageId ? { sourceLineageId } : {}) },
      concepts: 0,
      mykgVersion: null,
      exclusive: (task) => task(),
      maxBytes: 10 * 1024 * 1024,
      now: new Date("2026-12-10T10:00:00.000Z")
    });
    return path;
  };
  const record = async (graphId: string): Promise<Record<string, unknown>> => JSON.parse(await readFile(knowledgeGraphRecordPath(knowledgeGraphDir(appdir, graphId)), "utf8")) as Record<string, unknown>;
  return { appdir, knowledge, registry, start, fileOf, record };
}

const refusedAsHere = (graph: string) => (error: unknown) =>
  error instanceof KnowledgeError && error.code === "KNOWLEDGE_GRAPH_EXISTS" && error.message.includes(`in the graph "${graph}"`);

test("an export gives the graph a lineage id once and every later file carries the same one; its own file is never an update of it", async (t) => {
  const h = await setup(t);
  await h.registry();
  await putEntries(h.appdir, knowledgeGraphPluginDir(h.appdir), [A]);
  await h.start();

  const first = await h.knowledge.exportGraph(KNOWLEDGE_ROOT_GRAPH_ID);
  const lineageId = (await peekGraphFile(first.path))?.lineageId;
  assert.match(lineageId ?? "", /^kl_[a-z2-7]{16}$/);
  assert.equal((await h.record(KNOWLEDGE_ROOT_GRAPH_ID)).lineageId, lineageId, "kept in the graph's record");
  const second = await h.knowledge.exportGraph(KNOWLEDGE_ROOT_GRAPH_ID);
  assert.equal((await peekGraphFile(second.path))?.lineageId, lineageId);

  // Imported back where it came from, it is refused as today, even by a client that can show an update.
  await assert.rejects(h.knowledge.importGraph(second.path, { offerUpdate: true }), refusedAsHere("Main"));
  await first.discard();
  await second.discard();
});

test("an import records the copy's source lineage and a lineage of its own, and a baseline of exactly what it received", async (t) => {
  const h = await setup(t);
  await h.start();
  const done = await h.knowledge.importGraph(await h.fileOf("legal", [A, B], SOURCE));
  const copyId = done.graph.id;
  const record = await h.record(copyId);
  assert.deepEqual({ imported: record.imported, sourceLineageId: record.sourceLineageId }, { imported: true, sourceLineageId: SOURCE });
  assert.match(String(record.lineageId), /^kl_[a-z2-7]{16}$/);
  assert.notEqual(record.lineageId, SOURCE);

  const copyDir = knowledgeGraphDir(h.appdir, copyId);
  const baseline = await readGraphBaseline(copyDir);
  assert.ok(baseline);
  const collections = (JSON.parse(await readFile(knowledgeCollectionsPath(h.appdir, copyDir), "utf8")) as { collections: { id: string; name: string }[] }).collections;
  assert.deepEqual(baseline.collections, { [CONTRACTS]: collections.find((collection) => collection.name === "Contracts")!.id }, "the source's collection id → the copy's");
  const expected = await baselineOf({
    appdir: h.appdir,
    graphDir: copyDir,
    fileEntryIds: new Set([A, B]),
    collections: new Map(Object.entries(baseline.collections)),
    sourceLineageId: SOURCE,
    exportedAt: "2026-12-10T10:00:00.000Z",
    receivedAt: new Date(baseline.receivedAt)
  });
  assert.deepEqual(baseline, expected);
  assert.deepEqual(Object.keys(baseline.entries).sort(), [A, B]);

  // A file from before updates: a copy that names no source.
  const old = await h.knowledge.importGraph(await h.fileOf("notes", [C]));
  const oldRecord = await h.record(old.graph.id);
  assert.deepEqual({ imported: oldRecord.imported, sourceLineageId: oldRecord.sourceLineageId }, { imported: true, sourceLineageId: undefined });
  assert.equal((await readGraphBaseline(knowledgeGraphDir(h.appdir, old.graph.id)))?.sourceLineageId, null);
});

test("a file is the update of a copy of its lineage only: another graph's file never matches the copy, and one holding the copy's documents is refused", async (t) => {
  const h = await setup(t);
  await h.start();
  const copy = (await h.knowledge.importGraph(await h.fileOf("legal", [A, B], SOURCE))).graph;

  // A client that cannot show an update is refused as today.
  await assert.rejects(h.knowledge.importGraph(await h.fileOf("legal-again", [A, B], SOURCE)), refusedAsHere(copy.name));
  // Another server's graph (another lineage) with documents of its own is a new graph, not an update of the copy.
  const other = await h.knowledge.importGraph(await h.fileOf("other", [C], OTHER), { offerUpdate: true });
  assert.ok("graph" in other && other.graph.id !== copy.id);
  // A file of another lineage holding the copy's documents (a copy of a copy, sent by someone else) is refused, never offered.
  await assert.rejects(h.knowledge.importGraph(await h.fileOf("copy-of-copy", [A], "kl_cccccccccccccccc"), { offerUpdate: true }), refusedAsHere(copy.name));
  // The copy exported here and imported back: the copy's own lineage, not its source's.
  const own = await h.knowledge.exportGraph(copy.id);
  await assert.rejects(h.knowledge.importGraph(own.path, { offerUpdate: true }), refusedAsHere(copy.name));
  await own.discard();
  assert.deepEqual(
    h.knowledge.graphs().map((entry) => entry.info.name),
    ["Main", copy.name, other.graph.name],
    "no refusal made or changed a graph"
  );
});

test("a graph made here, or two graphs a file could update, refuse the file; an import from before updates counts as a copy", async (t) => {
  const h = await setup(t);
  const registry = await h.registry();
  const made = await registry.create({ name: "Made here" });
  await putEntries(h.appdir, made.dir, [A]);
  // Two imports from before this feature (their records name their prompts and nothing more), each with documents of one file.
  const oldOne = await registry.create({ name: "Old copy 1" });
  const oldTwo = await registry.create({ name: "Old copy 2" });
  for (const [entry, ids] of [[oldOne, [B]], [oldTwo, [C]]] as const) {
    const path = knowledgeGraphRecordPath(entry.dir);
    await writeFile(path, JSON.stringify({ ...JSON.parse(await readFile(path, "utf8")), prompts: "neutral" }));
    await putEntries(h.appdir, entry.dir, [...ids]);
  }
  // Two graphs naming one source (a copy's directory copied by hand).
  const twinOne = await registry.create({ name: "Twin 1" });
  const twinTwo = await registry.create({ name: "Twin 2" });
  for (const entry of [twinOne, twinTwo]) {
    const path = knowledgeGraphRecordPath(entry.dir);
    await writeFile(path, JSON.stringify({ ...JSON.parse(await readFile(path, "utf8")), prompts: "neutral", imported: true, sourceLineageId: OTHER }));
  }
  await h.start();

  // The graph made here holds one of the file's documents: refused (the user's own export, or a copy sent back).
  await assert.rejects(h.knowledge.importGraph(await h.fileOf("made", [A, B], SOURCE), { offerUpdate: true }), refusedAsHere("Made here"));
  // Both old copies could be the copy of this file.
  const both = (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_GRAPH_EXISTS" && /more than one graph here \("Old copy 1", "Old copy 2"\)/.test(error.message);
  await assert.rejects(h.knowledge.importGraph(await h.fileOf("old", [B, C], SOURCE), { offerUpdate: true }), both);
  await assert.rejects(h.knowledge.importGraph(await h.fileOf("old-no-lineage", [B, C]), { offerUpdate: true }), both, "a file from before updates too");
  // Two graphs name the file's lineage, though neither holds its documents.
  await assert.rejects(
    h.knowledge.importGraph(await h.fileOf("twins", ["ke_dddddddddddd"], OTHER), { offerUpdate: true }),
    (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_GRAPH_EXISTS" && /"Twin 1", "Twin 2"/.test(error.message)
  );
  assert.equal(h.knowledge.graphs().length, 6, "nothing was imported");
});

test("an update whose preview is not held is refused, and cancelling one that is gone is no error", async (t) => {
  const h = await setup(t);
  await h.start();
  const copy = (await h.knowledge.importGraph(await h.fileOf("legal", [A], SOURCE))).graph;
  await assert.rejects(
    h.knowledge.applyGraphUpdate(copy.id, { previewId: "0b9a1f3e-0000-4000-8000-000000000000", mode: "keep-own" }),
    (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_NOT_FOUND" && error.message === "This update is no longer available. Import the file again."
  );
  await h.knowledge.cancelGraphUpdate(copy.id, "0b9a1f3e-0000-4000-8000-000000000000");
  assert.deepEqual(h.knowledge.graphs().map((entry) => entry.info.id), [KNOWLEDGE_ROOT_GRAPH_ID, copy.id]);
});

test("an update asked while the copy is being linked is refused and its preview kept; a newer preview replaces it, and a cancelled one is gone", async (t) => {
  const h = await setup(t);
  await h.start();
  const copy = (await h.knowledge.importGraph(await h.fileOf("legal", [A], SOURCE))).graph;
  const copyDir = knowledgeGraphDir(h.appdir, copy.id);
  const newer = await h.fileOf("legal-2", [A, B], SOURCE);
  const offer = async () => {
    const answer = await h.knowledge.importGraph(newer, { offerUpdate: true });
    assert.ok("update" in answer, JSON.stringify(answer));
    return answer.update;
  };
  const scratch = async () => (await readdir(knowledgeGraphsDir(h.appdir))).filter((name) => name.startsWith(".transfer-"));
  const first = await offer();
  assert.equal((await scratch()).length, 1);
  // A newer preview of the same copy replaces the first, whose unpacked file goes.
  const preview = await offer();
  assert.equal((await scratch()).length, 1);
  await assert.rejects(h.knowledge.applyGraphUpdate(copy.id, { previewId: first.previewId, mode: "keep-own" }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_NOT_FOUND");

  // A linking run is recorded on the copy.
  const statePath = knowledgeStatePath(h.appdir, copyDir);
  const idle = await readFile(statePath, "utf8");
  const running = { ...JSON.parse(idle), currentRun: { id: "kr_1", mode: "update", startedAt: "2026-12-12T10:00:00.000Z", session: null, entryIds: [], entryHashes: {}, tasks: 0, tokensIn: 0, tokensOut: 0, pid: null, pidStartTime: null } };
  await writeFile(statePath, JSON.stringify(running));
  await assert.rejects(h.knowledge.applyGraphUpdate(copy.id, { previewId: preview.previewId, mode: "keep-own" }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_BUSY");
  assert.deepEqual((await h.knowledge.listGraphs()).graphs.find((graph) => graph.id === copy.id)?.entries, 1, "the copy is as it was");
  // A state that cannot be read may record one too.
  await rm(statePath);
  await mkdir(statePath);
  await assert.rejects(h.knowledge.applyGraphUpdate(copy.id, { previewId: preview.previewId, mode: "keep-own" }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_BUSY" && /could not be read \(EISDIR\)/.test(error.message));
  await rm(statePath, { recursive: true });
  // Linking finished: the same preview is applied.
  await writeFile(statePath, idle);
  const done = await h.knowledge.applyGraphUpdate(copy.id, { previewId: preview.previewId, mode: "keep-own" });
  assert.deepEqual({ id: done.graph.id, entries: done.graph.entries, applied: done.applied }, { id: copy.id, entries: 2, applied: { added: 1, updated: 0, removed: 0, linking: 0 } });
  assert.deepEqual(await scratch(), [], "the unpacked file became the copy");

  // A cancelled preview is gone, its unpacked file too.
  const cancelled = await offer();
  await h.knowledge.cancelGraphUpdate(copy.id, cancelled.previewId);
  assert.deepEqual(await scratch(), []);
  await assert.rejects(h.knowledge.applyGraphUpdate(copy.id, { previewId: cancelled.previewId, mode: "mirror" }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_NOT_FOUND");
});

test("a copy's file sent back to a graph that is itself an import from before updates is refused, not offered as an update of it", async (t) => {
  const h = await setup(t);
  const registry = await h.registry();
  // "Original" here is an import made before updates: it counts as a copy, with no source known.
  const original = await registry.create({ name: "Original" });
  const path = knowledgeGraphRecordPath(original.dir);
  await writeFile(path, JSON.stringify({ ...JSON.parse(await readFile(path, "utf8")), prompts: "neutral" }));
  await putEntries(h.appdir, original.dir, [A, B]);
  await h.start();
  // It is exported (it gets a lineage id), a partner imports it, and exports their copy back.
  const exported = await h.knowledge.exportGraph(original.info.id);
  const lineage = (await peekGraphFile(exported.path))!.lineageId!;
  await exported.discard();
  const sentBack = await h.fileOf("partner-copy", [A, B], OTHER, lineage);
  await assert.rejects(h.knowledge.importGraph(sentBack, { offerUpdate: true }), refusedAsHere("Original"));
  // The same documents from an original's file (no source of its own) are still an update of it.
  const answer = await h.knowledge.importGraph(await h.fileOf("original-again", [A, B], OTHER), { offerUpdate: true });
  assert.ok("update" in answer && answer.update.graph.id === original.info.id);
  await h.knowledge.cancelGraphUpdate(original.info.id, answer.update.previewId);
});

test("an update is never built from an unpacked file that went away, and a copy holding what this build cannot read is not offered one", async (t) => {
  const h = await setup(t);
  await h.start();
  const copy = (await h.knowledge.importGraph(await h.fileOf("legal", [A, B], SOURCE))).graph;
  const copyDir = knowledgeGraphDir(h.appdir, copy.id);
  const newer = await h.fileOf("legal-2", [A, B, C], SOURCE);
  const answer = await h.knowledge.importGraph(newer, { offerUpdate: true });
  assert.ok("update" in answer);
  // The unpacked file loses its documents (what a drop racing with the update would do).
  const [unpacked] = (await readdir(knowledgeGraphsDir(h.appdir))).filter((name) => name.startsWith(".transfer-"));
  await rm(join(knowledgeGraphsDir(h.appdir), unpacked!, "entries"), { recursive: true, force: true });
  await assert.rejects(h.knowledge.applyGraphUpdate(copy.id, { previewId: answer.update.previewId, mode: "mirror" }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_NOT_FOUND");
  assert.deepEqual((await readdir(knowledgeEntriesDir(h.appdir, copyDir))).sort(), [`${A}.md`, `${B}.md`], "the copy is as it was");

  // A document of the copy that this build cannot read.
  await writeFile(join(knowledgeEntriesDir(h.appdir, copyDir), "ke_zzzzzzzzzzzz.md"), "---\nid: ke_zzzzzzzzzzzz\nlinkState: [newer]\n---\n");
  await assert.rejects(h.knowledge.importGraph(newer, { offerUpdate: true }), (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_INVALID" && /cannot read/.test(error.message));
  assert.deepEqual((await readdir(knowledgeGraphsDir(h.appdir))).filter((name) => name.startsWith(".")), [], "nothing left unpacked");
});
