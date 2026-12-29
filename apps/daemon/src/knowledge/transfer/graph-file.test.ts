import assert from "node:assert/strict";
import { mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import yauzl from "yauzl";
import { KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX } from "@orquester/api";
import {
  KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE,
  emptyKnowledgeLinkingState,
  knowledgeGraphDir,
  knowledgeStatePath,
  parseKnowledgeLinkingState,
  serializeKnowledgeLinkingState,
  type KnowledgeLinkingStateRecord
} from "@orquester/config";

import { parseKnowledgeCollectionsConfig } from "@orquester/config";
import { write as put } from "../../fs-testing.ts";
import { exists } from "../../path-probes.ts";
import { parseEntryFile } from "../store/entry-file.ts";
import { KnowledgeError } from "../store/errors.ts";
import { peekGraphFile, unpackGraphFile, writeGraphFile } from "./graph-file.ts";
import { ZipFileWriter } from "./zip-writer.ts";

const SESSION = "2026-10-27T03-33-47";
const ENTRY_A = "ke_aaaaaaaaaaaa";
const ENTRY_B = "ke_bbbbbbbbbbbb";
const COLLECTION = "kc_aaaaaaaaaa";
const CHAT = "chat-7f3a2c";
const NOW = new Date("2026-12-03T10:00:00.000Z");

function entryText(id: string, savedFrom: string, linkState = "linked"): string {
  return [
    "---",
    `id: ${id}`,
    "title: Supplier agreement",
    "kind: contract",
    "author: null",
    "handle: null",
    "url: null",
    "postedAt: null",
    "savedAt: 2026-11-01T08:00:00.000Z",
    "updatedAt: 2026-11-01T08:00:00.000Z",
    savedFrom,
    `collections:\n  - ${COLLECTION}`,
    `contentHash: ${"ab".repeat(32)}`,
    `linkState: ${linkState}`,
    "linkContext: 2",
    "---",
    "The supplier shall deliver the service.\n"
  ].join("\n");
}

/** A linked graph as its server keeps it: a finished concept graph, and everything of that server around it. */
async function sourceGraph(t: TestContext, state: Partial<KnowledgeLinkingStateRecord> = {}): Promise<{ appdir: string; graphDir: string; root: string }> {
  const root = await mkdtemp(join(tmpdir(), "kg-file-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const appdir = join(root, "source-appdir");
  const graphDir = knowledgeGraphDir(appdir, "kg_aaaaaaaaaa");
  await put(join(graphDir, "graph.json"), JSON.stringify({ version: 1, id: "kg_aaaaaaaaaa", name: "Legal", globalChats: true }));
  await put(join(graphDir, "entries", `${ENTRY_A}.md`), entryText(ENTRY_A, `savedFrom:\n  by: agent\n  sessionId: ${CHAT}\n  account: acct-9`));
  await put(join(graphDir, "entries", `${ENTRY_B}.md`), entryText(ENTRY_B, "savedFrom:\n  by: user"));
  await put(join(graphDir, "collections.json"), JSON.stringify({ version: 1, collections: [{ id: COLLECTION, name: "Contracts", description: "", color: "chart-1", createdAt: NOW.toISOString(), updatedAt: NOW.toISOString() }] }));
  for (const name of ["concept-merges.json", "pair-checks.json", "cluster-labels.json", "concept-summaries.json", "concept-families.json"]) {
    await put(join(graphDir, name), JSON.stringify({ version: 1, name }));
  }
  const session = join(graphDir, "mykg", "mykg_sessions", SESSION);
  await put(join(session, "output", "nodes.jsonl"), '{"id":"party-acme"}\n');
  await put(join(session, "output", "edges.jsonl"), "");
  await put(join(session, "intermediate", "file_manifest.json"), JSON.stringify({ [`${ENTRY_A}.md`]: { sha256: "x" } }));
  await put(join(session, "intermediate", "agent_outbox", "t1.answer.json"), JSON.stringify({ task_id: "t1", answer: "{}" }));
  await put(join(session, "intermediate", "raw_input_folder.json"), JSON.stringify({ original_input_dir: join(graphDir, "mykg", "input"), folders: [{ path: join(graphDir, "mykg", "input"), mirror_prefix: "" }] }));
  await put(join(session, "intermediate", "working_directory.json"), JSON.stringify({ working_directory: join(graphDir, "mykg") }));
  await put(join(session, "run.log"), `Command: mykg extract-graph ${join(graphDir, "mykg", "input")}\n`);
  await put(join(session, "orquester-committed-manifest.json"), JSON.stringify({ [`${ENTRY_A}.md`]: { sha256: "x" } }));
  // A session an interrupted rebuild left, and what never belongs to a copy.
  await put(join(graphDir, "mykg", "mykg_sessions", "2026-11-30T00-00-00", "intermediate", "pipeline_state.json"), "{}");
  await put(join(graphDir, "mykg", "input", `${ENTRY_A}.md`), "# Supplier agreement\n");
  await put(join(graphDir, "mykg", "mykg_config.yaml"), "profile: x\n");
  await put(join(graphDir, "index", "vectors.json"), "{}");
  await put(join(graphDir, "pair-checks", "agent_inbox", "p1.task.json"), "{}");
  const full: KnowledgeLinkingStateRecord = {
    ...emptyKnowledgeLinkingState(),
    session: SESSION,
    pendingEntryIds: [ENTRY_B, "ke_gonegonegone"],
    pendingSince: "2026-12-01T00:00:00.000Z",
    rebuildRequested: true,
    resumeSession: "2026-11-30T00-00-00",
    schema: { entriesAtChange: 2, changedSince: 1 },
    pause: { reason: "error", message: `myKG failed in ${graphDir}`, resumesAt: "2026-12-03T11:00:00.000Z" },
    recentRuns: [{ id: "kr_1", mode: "full", startedAt: NOW.toISOString(), durationMs: 5, outcome: "failed" } as never],
    workers: [{ sessionId: CHAT, accountId: "acct-9", runId: "kr_1", state: "done", startedAt: NOW.toISOString() } as never],
    tokens: { total: { in: 145_000_000, out: 6_000_000 }, byDay: { "2026-12-01": { in: 5, out: 6 } } },
    lastError: { message: `myKG failed in ${graphDir}`, at: NOW.toISOString() },
    relink: { done: 1, gapQueue: [ENTRY_A], gapPairs: { [`${ENTRY_A} ${ENTRY_B}`]: "h1 h2" }, prepared: [], attempts: { [ENTRY_A]: { version: 2, contentHash: "ab".repeat(32), failures: 0 } } },
    ...state
  };
  await put(knowledgeStatePath(appdir, graphDir), serializeKnowledgeLinkingState(full));
  return { appdir, graphDir, root };
}

async function exported(source: { appdir: string; graphDir: string; root: string }, name = "legal.zip", lineageId?: string): Promise<string> {
  const path = join(source.root, name);
  await writeGraphFile({
    path,
    appdir: source.appdir,
    graphDir: source.graphDir,
    graph: { name: "Legal", description: "Company legal documents.", subject: "Contracts of my company.", prompts: "neutral", ...(lineageId ? { lineageId } : {}) },
    concepts: 1,
    mykgVersion: "0.4.10",
    exclusive: (task) => task(),
    maxBytes: 50 * 1024 * 1024,
    now: NOW
  });
  return path;
}

async function unzip(path: string): Promise<Map<string, string>> {
  const zip = await yauzl.openPromise(path, { lazyEntries: true, autoClose: true });
  const files = new Map<string, string>();
  try {
    for await (const entry of zip.eachEntry()) {
      const chunks: Buffer[] = [];
      for await (const chunk of await zip.openReadStreamPromise(entry)) chunks.push(chunk as Buffer);
      files.set(entry.fileName, Buffer.concat(chunks).toString("utf8"));
    }
  } finally {
    zip.close();
  }
  return files;
}

async function zipOf(path: string, files: Record<string, string>): Promise<string> {
  const zip = await ZipFileWriter.create(path, { maxBytes: 10 * 1024 * 1024 });
  for (const [name, content] of Object.entries(files)) await zip.add(name, Buffer.from(content, "utf8"));
  await zip.finish();
  return path;
}

async function tree(dir: string, rel = ""): Promise<string[]> {
  const out: string[] = [];
  for (const name of (await readdir(join(dir, rel))).sort()) {
    const child = rel === "" ? name : `${rel}/${name}`;
    if ((await stat(join(dir, child))).isDirectory()) out.push(...(await tree(dir, child)));
    else out.push(child);
  }
  return out;
}

const refusal = (pattern: RegExp) => (error: unknown) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_INVALID" && pattern.test(error.message);

test("a graph's file holds the graph and nothing of its server: no chat, run, worker, token, path, index or other session", async (t) => {
  const source = await sourceGraph(t);
  const files = await unzip(await exported(source));
  const session = `mykg/mykg_sessions/${SESSION}`;
  assert.deepEqual(
    [...files.keys()].sort(),
    [
      "cluster-labels.json",
      "collections.json",
      "concept-families.json",
      "concept-merges.json",
      "concept-summaries.json",
      `entries/${ENTRY_A}.md`,
      `entries/${ENTRY_B}.md`,
      `${session}/intermediate/agent_outbox/t1.answer.json`,
      `${session}/intermediate/file_manifest.json`,
      `${session}/orquester-committed-manifest.json`,
      `${session}/output/edges.jsonl`,
      `${session}/output/nodes.jsonl`,
      KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE,
      "pair-checks.json",
      "state.json"
    ].sort()
  );
  for (const [name, content] of files) {
    assert.ok(!content.includes(source.appdir), `${name} names the server's directory`);
    assert.ok(!content.includes(CHAT) && !content.includes("acct-9"), `${name} names a chat or an account`);
  }
  // The entry is the same entry, saved "by an agent" still, its linking context kept.
  const entry = parseEntryFile(files.get(`entries/${ENTRY_A}.md`)!, ENTRY_A);
  assert.deepEqual(entry.meta.savedFrom, { by: "agent" });
  assert.deepEqual({ title: entry.meta.title, collections: entry.meta.collections, linkState: entry.meta.linkState, linkContext: entry.extra.linkContext, body: entry.body }, {
    title: "Supplier agreement",
    collections: [COLLECTION],
    linkState: "linked",
    linkContext: 2,
    body: "The supplier shall deliver the service.\n"
  });
  // The state: where the concept graph is and what still waits; never what would make the copy link again from zero.
  const state = parseKnowledgeLinkingState(JSON.parse(files.get("state.json")!));
  assert.deepEqual(
    { ...state, relink: undefined },
    { ...emptyKnowledgeLinkingState(), session: SESSION, pendingEntryIds: [ENTRY_B, "ke_gonegonegone"], pendingSince: "2026-12-01T00:00:00.000Z", schema: { entriesAtChange: 2, changedSince: 1 }, relink: undefined }
  );
  assert.deepEqual(state.relink, { done: 1, gapQueue: [ENTRY_A], gapPairs: { [`${ENTRY_A} ${ENTRY_B}`]: "h1 h2" }, prepared: [], attempts: { [ENTRY_A]: { version: 2, contentHash: "ab".repeat(32), failures: 0 } } });
  const marker = JSON.parse(files.get(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE)!) as Record<string, unknown>;
  assert.deepEqual(marker, {
    format: "orquester-knowledge-graph",
    version: 1,
    exportedAt: NOW.toISOString(),
    graph: { name: "Legal", description: "Company legal documents.", subject: "Contracts of my company.", prompts: "neutral" },
    counts: { entries: 2, collections: 1, concepts: 1 },
    mykg: { version: "0.4.10", session: SESSION }
  });
});

test("a graph with a linking run recorded is not exported; one whose concept graph was never finished exports its documents only", async (t) => {
  const busy = await sourceGraph(t, { currentRun: { id: "kr_2", mode: "update", startedAt: NOW.toISOString(), session: SESSION, entryIds: [ENTRY_B], entryHashes: {}, tasks: 0, tokensIn: 0, tokensOut: 0, pid: null, pidStartTime: null } });
  await assert.rejects(exported(busy), (error) => error instanceof KnowledgeError && error.code === "KNOWLEDGE_BUSY" && /once linking has finished/.test(error.message));
  assert.equal(await exists(join(busy.root, "legal.zip")), false, "no half-written file is left");

  const unlinked = await sourceGraph(t, { session: null, pendingEntryIds: [ENTRY_B] });
  // As a rebuild that failed before any concept graph was finished left it.
  await put(join(unlinked.graphDir, "entries", `${ENTRY_A}.md`), entryText(ENTRY_A, "savedFrom:\n  by: user", "failed"));
  const files = await unzip(await exported(unlinked));
  assert.ok(![...files.keys()].some((name) => name.startsWith("mykg/")), "an unfinished session is not a concept graph");
  assert.equal(parseKnowledgeLinkingState(JSON.parse(files.get("state.json")!)).session, null);
  const marker = JSON.parse(files.get(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE)!) as { counts: unknown; mykg: unknown };
  assert.deepEqual({ counts: marker.counts, mykg: marker.mykg }, { counts: { entries: 2, collections: 1, concepts: 0 }, mykg: { version: null, session: null } });
  // Imported, every document waits to be linked there.
  const dir = join(unlinked.root, "unpacked");
  const unpacked = await unpackGraphFile({ file: join(unlinked.root, "legal.zip"), dir, now: NOW });
  assert.equal(unpacked.counts.concepts, 0);
  const state = parseKnowledgeLinkingState(JSON.parse(await readFile(join(dir, "state.json"), "utf8")));
  assert.deepEqual({ session: state.session, pending: state.pendingEntryIds, since: state.pendingSince }, { session: null, pending: [ENTRY_A, ENTRY_B], since: "2026-12-01T00:00:00.000Z" });
  for (const id of [ENTRY_A, ENTRY_B]) assert.equal(parseEntryFile(await readFile(join(dir, "entries", `${id}.md`), "utf8"), id).meta.linkState, "pending", id);
});

test("a graph whose entries cannot be listed is not exported", async (t) => {
  const source = await sourceGraph(t);
  await rm(join(source.graphDir, "entries"), { recursive: true });
  await writeFile(join(source.graphDir, "entries"), "not a directory");
  await assert.rejects(exported(source), { code: "ENOTDIR" });
  assert.equal(await exists(join(source.root, "legal.zip")), false, "no file without its documents is left");
});

test("a graph file unpacks into a graph directory ready for its record: the same documents and concept graph, private files, nothing that ties it to another server", async (t) => {
  const source = await sourceGraph(t);
  const file = await exported(source);
  const dir = join(source.root, "unpacked");
  const { collections, ...unpacked } = await unpackGraphFile({ file, dir, now: NOW });
  assert.deepEqual(unpacked, {
    graph: { name: "Legal", description: "Company legal documents.", subject: "Contracts of my company.", prompts: "neutral" },
    entryIds: [ENTRY_A, ENTRY_B],
    counts: { entries: 2, collections: 1, concepts: 1 },
    lineageId: null,
    sourceLineageId: null,
    exportedAt: NOW.toISOString()
  });
  assert.deepEqual(collections.map((collection) => [collection.sourceId, collection.name, collection.id !== COLLECTION]), [[COLLECTION, "Contracts", true]]);
  const session = `mykg/mykg_sessions/${SESSION}`;
  assert.deepEqual(await tree(dir), [
    "cluster-labels.json",
    "collections.json",
    "concept-families.json",
    "concept-merges.json",
    "concept-summaries.json",
    `entries/${ENTRY_A}.md`,
    `entries/${ENTRY_B}.md`,
    `${session}/intermediate/agent_outbox/t1.answer.json`,
    `${session}/intermediate/file_manifest.json`,
    `${session}/orquester-committed-manifest.json`,
    `${session}/output/edges.jsonl`,
    `${session}/output/nodes.jsonl`,
    "pair-checks.json",
    "state.json"
  ]);
  assert.equal(await readFile(join(dir, session, "output", "nodes.jsonl"), "utf8"), '{"id":"party-acme"}\n');
  assert.equal((await stat(join(dir, "entries", `${ENTRY_A}.md`))).mode & 0o777, 0o600);
  assert.equal((await stat(join(dir, session, "output"))).mode & 0o777, 0o700);
  // An entry the file says waits but does not hold is dropped from what waits.
  const state = parseKnowledgeLinkingState(JSON.parse(await readFile(join(dir, "state.json"), "utf8")));
  assert.deepEqual({ session: state.session, pending: state.pendingEntryIds, rebuild: state.rebuildRequested, run: state.currentRun }, { session: SESSION, pending: [ENTRY_B], rebuild: false, run: null });
  // The collection is the same collection under a new id, and its entries name it by that id: no
  // Agent Profile of this server that ticked the old id selects anything of the new graph.
  const [collection, ...others] = parseKnowledgeCollectionsConfig(JSON.parse(await readFile(join(dir, "collections.json"), "utf8"))).collections;
  assert.equal(others.length, 0);
  assert.deepEqual({ name: collection!.name, color: collection!.color, kept: collection!.id === COLLECTION, shape: /^kc_[a-z0-9]{10}$/.test(collection!.id) }, { name: "Contracts", color: "chart-1", kept: false, shape: true });
  for (const id of [ENTRY_A, ENTRY_B]) {
    assert.deepEqual(parseEntryFile(await readFile(join(dir, "entries", `${id}.md`), "utf8"), id).meta.collections, [collection!.id]);
  }
  // A new id that is in use on this server is not taken.
  const second = join(source.root, "unpacked-again");
  const taken: string[] = [];
  await unpackGraphFile({ file, dir: second, now: NOW, idTaken: (id) => taken.length < 3 && (taken.push(id), true) });
  const minted = parseKnowledgeCollectionsConfig(JSON.parse(await readFile(join(second, "collections.json"), "utf8"))).collections[0]!.id;
  assert.equal(taken.length, 3);
  assert.ok(!taken.includes(minted));
});

test("what waits to be linked is read from the entries themselves, and an entry marked failed that the concept graph holds arrives linked", async (t) => {
  const source = await sourceGraph(t, { pendingEntryIds: [], pendingSince: null });
  const files = Object.fromEntries(await unzip(await exported(source)));
  const session = `mykg/mykg_sessions/${SESSION}`;
  const SAVED = "ke_cccccccccccc"; // saved while the graph was being exported: in the file, not in its state
  const NEVER = "ke_dddddddddddd"; // marked failed, and never in the concept graph
  const GAVE_UP = "ke_eeeeeeeeeeee"; // myKG could not extract it
  const file = await zipOf(join(source.root, "states.zip"), {
    ...files,
    // A rebuild that failed marked every entry failed; A is in the concept graph all the same.
    [`entries/${ENTRY_A}.md`]: entryText(ENTRY_A, "savedFrom:\n  by: user", "failed"),
    [`entries/${SAVED}.md`]: entryText(SAVED, "savedFrom:\n  by: user", "pending"),
    [`entries/${NEVER}.md`]: entryText(NEVER, "savedFrom:\n  by: user", "failed"),
    [`entries/${GAVE_UP}.md`]: entryText(GAVE_UP, "savedFrom:\n  by: user", "failed"),
    [`${session}/orquester-committed-manifest.json`]: JSON.stringify({ [`${ENTRY_A}.md`]: {}, [`${ENTRY_B}.md`]: {}, [`${GAVE_UP}.md`]: {} }),
    [`${session}/intermediate/failed_chunks.json`]: JSON.stringify([{ filename: `${GAVE_UP}.md` }])
  });
  const dir = join(source.root, "unpacked");
  await unpackGraphFile({ file, dir, now: NOW });
  const linkState = async (id: string) => parseEntryFile(await readFile(join(dir, "entries", `${id}.md`), "utf8"), id).meta.linkState;
  assert.deepEqual(
    { a: await linkState(ENTRY_A), b: await linkState(ENTRY_B), saved: await linkState(SAVED), never: await linkState(NEVER), gaveUp: await linkState(GAVE_UP) },
    { a: "linked", b: "linked", saved: "pending", never: "pending", gaveUp: "failed" }
  );
  const state = parseKnowledgeLinkingState(JSON.parse(await readFile(join(dir, "state.json"), "utf8")));
  assert.deepEqual({ pending: state.pendingEntryIds, since: state.pendingSince, session: state.session }, { pending: [SAVED, NEVER], since: NOW.toISOString(), session: SESSION });
});

test("a file made by hand cannot carry what an export leaves out: the saving chat, runs and tokens, the other server's input folder, or a prompt set this build does not know", async (t) => {
  const source = await sourceGraph(t);
  const files = await unzip(await exported(source));
  const session = `mykg/mykg_sessions/${SESSION}`;
  const state = { ...emptyKnowledgeLinkingState(), session: SESSION, rebuildRequested: true, resumeSession: "other", tokens: { total: { in: 9, out: 9 }, byDay: {} }, workers: [{ sessionId: CHAT, accountId: "a", runId: "r", state: "done", startedAt: NOW.toISOString() }] };
  const marker = { ...(JSON.parse(files.get(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE)!) as Record<string, unknown>), graph: { name: "  kg_abcdefghij ", description: "x".repeat(500), subject: "s", prompts: "something-else" } };
  const file = await zipOf(join(source.root, "handmade.zip"), {
    ...Object.fromEntries(files),
    [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify(marker),
    [`entries/${ENTRY_A}.md`]: entryText(ENTRY_A, `savedFrom:\n  by: agent\n  sessionId: ${CHAT}`),
    "state.json": JSON.stringify(state),
    [`${session}/intermediate/raw_input_folder.json`]: JSON.stringify({ original_input_dir: "/srv/other/mykg/input" }),
    [`${session}/intermediate/working_directory.json`]: JSON.stringify({ working_directory: "/srv/other/mykg" }),
    [`${session}/run.log`]: "Command: mykg extract-graph /srv/other/mykg/input\n"
  });
  const dir = join(source.root, "unpacked");
  const unpacked = await unpackGraphFile({ file, dir, now: NOW });
  assert.deepEqual(unpacked.graph, { name: "Imported graph", description: "x".repeat(200), subject: "s", prompts: "neutral" });
  for (const name of await tree(dir)) {
    const content = await readFile(join(dir, name), "utf8");
    assert.ok(!content.includes(CHAT) && !content.includes("/srv/other"), name);
  }
  const read = parseKnowledgeLinkingState(JSON.parse(await readFile(join(dir, "state.json"), "utf8")));
  assert.deepEqual({ rebuild: read.rebuildRequested, resume: read.resumeSession, tokens: read.tokens.total, workers: read.workers }, { rebuild: false, resume: null, tokens: { in: 0, out: 0 }, workers: [] });
});

test("a graph's name, description and subject cut to this build's limits do not end in half an emoji", async (t) => {
  const source = await sourceGraph(t);
  const files = await unzip(await exported(source));
  const cut = (max: number): string => "x".repeat(max - 1);
  const long = (max: number): string => `${cut(max)}\u{1F600} and more`;
  const graph = { name: long(KNOWLEDGE_GRAPH_NAME_MAX), description: long(KNOWLEDGE_GRAPH_DESCRIPTION_MAX), subject: long(KNOWLEDGE_GRAPH_SUBJECT_MAX), prompts: "neutral" };
  const marker = { ...(JSON.parse(files.get(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE)!) as Record<string, unknown>), graph };
  const file = await zipOf(join(source.root, "long.zip"), { ...Object.fromEntries(files), [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify(marker) });
  const unpacked = await unpackGraphFile({ file, dir: join(source.root, "unpacked"), now: NOW });
  assert.deepEqual(unpacked.graph, {
    name: cut(KNOWLEDGE_GRAPH_NAME_MAX),
    description: cut(KNOWLEDGE_GRAPH_DESCRIPTION_MAX),
    subject: cut(KNOWLEDGE_GRAPH_SUBJECT_MAX),
    prompts: "neutral"
  });
});

test("anything that is not a graph file this build reads refuses the whole file and leaves nothing unpacked", async (t) => {
  const source = await sourceGraph(t);
  const files = Object.fromEntries(await unzip(await exported(source)));
  const session = `mykg/mykg_sessions/${SESSION}`;
  const marker = JSON.parse(files[KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]!) as Record<string, unknown>;
  const without = (name: string): Record<string, string> => Object.fromEntries(Object.entries(files).filter(([key]) => key !== name));
  const cases: { name: string; files: Record<string, string>; says: RegExp }[] = [
    { name: "no marker", files: without(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE), says: /not a graph exported from Orquester/ },
    { name: "an Agent Profile export", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ format: "orquester-session-profile", version: 1 }) }, says: /not a graph exported from Orquester/ },
    { name: "a later format", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ ...marker, version: 2 }) }, says: /newer Orquester made it\. Update this Orquester/ },
    { name: "a foreign top-level file", files: { ...files, "graph.json": "{}" }, says: /"graph\.json", which is not part of a graph file/ },
    { name: "a file among the entries that is no entry", files: { ...files, "entries/notes.txt": "x" }, says: /"entries\/notes\.txt" is not an entry/ },
    { name: "an entry that does not read", files: { ...files, [`entries/${ENTRY_A}.md`]: "no frontmatter here" }, says: new RegExp(`the entry ${ENTRY_A} does not read`) },
    { name: "an entry under another id", files: { ...files, "entries/ke_cccccccccccc.md": files[`entries/${ENTRY_A}.md`]! }, says: /the entry ke_cccccccccccc does not read/ },
    { name: "collections that do not parse", files: { ...files, "collections.json": "{" }, says: /collections\.json does not read/ },
    { name: "a derived file that does not parse", files: { ...files, "concept-merges.json": "nope" }, says: /concept-merges\.json does not read/ },
    { name: "a newer Orquester's state", files: { ...files, "state.json": JSON.stringify({ ...emptyKnowledgeLinkingState(), version: 2 }) }, says: /newer Orquester made it/ },
    { name: "a concept graph without its nodes", files: without(`${session}/output/nodes.jsonl`), says: /concept graph is incomplete/ },
    { name: "a second session", files: { ...files, "mykg/mykg_sessions/other/output/nodes.jsonl": "" }, says: /a concept graph its linking state does not name/ },
    { name: "something else beside the concept graph", files: { ...files, "mykg/mykg_config.yaml": "x" }, says: /"mykg" holds more than the concept graph/ },
    { name: "a concept graph the state does not name", files: { ...files, "state.json": JSON.stringify(emptyKnowledgeLinkingState()) }, says: /a concept graph its linking state does not name/ }
  ];
  for (const [index, item] of cases.entries()) {
    const dir = join(source.root, `refused-${index}`);
    const file = await zipOf(join(source.root, `refused-${index}.zip`), item.files);
    await assert.rejects(unpackGraphFile({ file, dir, now: NOW }), refusal(item.says), item.name);
    assert.equal(await exists(dir), false, `${item.name}: nothing is left unpacked`);
  }
  const notZip = join(source.root, "notes.zip");
  await writeFile(notZip, "these are my notes");
  await assert.rejects(unpackGraphFile({ file: notZip, dir: join(source.root, "refused-notzip"), now: NOW }), refusal(/not a readable zip file/));
});

test("a graph file is peeked at without unpacking it: its lineage id and entry ids, or nothing for what is not a graph file", async (t) => {
  const source = await sourceGraph(t);
  const lineageId = "kl_aaaaaaaaaaaaaaaa";
  assert.deepEqual(await peekGraphFile(await exported(source, "legal.zip", lineageId)), { lineageId, sourceLineageId: null, entryIds: [ENTRY_A, ENTRY_B] });
  assert.deepEqual(await peekGraphFile(await exported(source, "before-updates.zip")), { lineageId: null, sourceLineageId: null, entryIds: [ENTRY_A, ENTRY_B] }, "a file from before updates has no lineage id");
  assert.deepEqual(await readdir(source.root).then((names) => names.sort()), ["before-updates.zip", "legal.zip", "source-appdir"], "nothing was written beside the files");

  const files = Object.fromEntries(await unzip(join(source.root, "legal.zip")));
  const marker = JSON.parse(files[KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]!) as { graph: Record<string, unknown> };
  const without = (name: string): Record<string, string> => Object.fromEntries(Object.entries(files).filter(([key]) => key !== name));
  const cases: { name: string; files: Record<string, string> }[] = [
    { name: "no marker", files: without(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE) },
    { name: "an Agent Profile export", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ format: "orquester-session-profile", version: 1 }) } },
    { name: "a later format", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ ...marker, version: 2 }) } },
    { name: "a marker that is not JSON", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: "{" } },
    { name: "a path out of the file", files: { ...files, "entries/../../escape.md": "x" } },
    { name: "an oversized marker", files: { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ ...marker, padding: "x".repeat(70 * 1024) }) } }
  ];
  for (const [index, item] of cases.entries()) {
    assert.equal(await peekGraphFile(await zipOf(join(source.root, `peek-${index}.zip`), item.files)), null, item.name);
  }
  // A lineage id that is not one reads as none.
  const odd = await zipOf(join(source.root, "odd.zip"), { ...files, [KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE]: JSON.stringify({ ...marker, graph: { ...marker.graph, lineageId: "../kg_root000000" } }) });
  assert.deepEqual(await peekGraphFile(odd), { lineageId: null, sourceLineageId: null, entryIds: [ENTRY_A, ENTRY_B] });
  const notZip = join(source.root, "notes.zip");
  await writeFile(notZip, "these are my notes");
  assert.equal(await peekGraphFile(notZip), null);
  assert.equal(await peekGraphFile(join(source.root, "missing.zip")), null);
});
