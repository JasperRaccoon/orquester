import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import { test, type TestContext } from "node:test";
import type { KnowledgeEntryMeta } from "@orquester/api";
import {
  emptyKnowledgeLinkingState,
  parseKnowledgeCollectionsConfig,
  parseKnowledgeConceptMergesFile,
  parseKnowledgeLinkingState,
  serializeKnowledgeLinkingState
} from "@orquester/config";

import { parseEntryFile, serializeEntryFile } from "../store/entry-file.ts";
import { fingerprintKnowledgeEntry, readGraphBaseline } from "./baseline.ts";
import { buildUpdatedGraph } from "./update-build.ts";
import type { KnowledgeGraphUpdatePlan } from "./update-plan.ts";

const NOW = new Date("2026-12-12T10:00:00.000Z");
const SESSION = "2026-12-01T03-33-47";

// The file's entries, the copy's own ones, one the file removed and one the plan names that is gone.
const FILE_A = "ke_fileaaaaaaaa";
const FILE_B = "ke_filebbbbbbbb";
const OWN_A = "ke_ownaaaaaaaaa";
const OWN_B = "ke_ownbbbbbbbbb";
const REMOVED = "ke_removedaaaaa";
const VANISHED = "ke_vanishedaaaa";

// The file's collections under the copy's ids (one the copy had, one the file adds), the copy's own,
// and two the file removed: one an own entry is in, one only the file's entries are in.
const CONTRACTS = "kc_contractsa";
const FILE_NOTES = "kc_filenotesa";
const HERE_NOTES = "kc_herenotesa";
const HERE_MINE = "kc_heremineaa";
const REMOVED_KEPT = "kc_removedkpt";
const REMOVED_GONE = "kc_removedgon";
const SOURCE_CONTRACTS = "kc_srccontrac";
const SOURCE_NOTES = "kc_srcnotesaa";

function collection(id: string, name: string, color = "chart-2"): Record<string, unknown> {
  return { id, name, description: `About ${name}`, color, createdAt: "2026-11-01T08:00:00.000Z", updatedAt: "2026-11-02T08:00:00.000Z" };
}

function meta(id: string, overrides: Partial<KnowledgeEntryMeta> = {}): KnowledgeEntryMeta {
  return {
    id,
    title: `Title of ${id}`,
    kind: "contract",
    author: null,
    handle: null,
    url: null,
    postedAt: null,
    savedAt: "2026-11-01T08:00:00.000Z",
    updatedAt: "2026-11-01T08:00:00.000Z",
    savedFrom: { by: "user" },
    collections: [],
    contentHash: "ab".repeat(32),
    linkState: "linked",
    ...overrides
  };
}

/** Private, as the unpack and the store leave a graph directory. */
async function put(path: string, content: string): Promise<void> {
  await mkdir(dirname(path), { recursive: true, mode: 0o700 });
  await writeFile(path, content, { mode: 0o600 });
}

async function putEntry(graphDir: string, entry: KnowledgeEntryMeta, body: string, extra: Record<string, unknown> = {}): Promise<void> {
  await put(join(graphDir, "entries", `${entry.id}.md`), serializeEntryFile(entry, extra, body));
}

/** Every file under `root`, by relative path: its bytes and mode. */
async function snapshot(root: string): Promise<Map<string, { text: string; mode: number }>> {
  const out = new Map<string, { text: string; mode: number }>();
  const visit = async (dir: string): Promise<void> => {
    for (const item of await readdir(dir, { withFileTypes: true })) {
      const path = join(dir, item.name);
      if (item.isDirectory()) await visit(path);
      else out.set(relative(root, path), { text: await readFile(path, "utf8"), mode: (await stat(path)).mode & 0o777 });
    }
  };
  await visit(root);
  return out;
}

const readEntry = async (graphDir: string, id: string) => parseEntryFile(await readFile(join(graphDir, "entries", `${id}.md`), "utf8"), id);
const readJson = async (path: string): Promise<unknown> => JSON.parse(await readFile(path, "utf8"));

/**
 * A copy (its own entries and collections, merges it undid) and a newer file unpacked for it (the
 * copy's collection ids applied), with the plan a preview would make for them.
 */
async function fixture(t: TestContext): Promise<{ appdir: string; copyDir: string; dir: string; plan: KnowledgeGraphUpdatePlan }> {
  const root = await mkdtemp(join(tmpdir(), "kg-update-build-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const appdir = join(root, "appdir");
  const copyDir = join(appdir, "graphs", "kg_copyaaaaaa");
  const dir = join(appdir, "graphs", ".transfer-update");

  // The copy.
  await put(
    join(copyDir, "collections.json"),
    JSON.stringify({
      version: 1,
      collections: [
        collection(CONTRACTS, "Contracts"),
        collection(HERE_NOTES, "notes", "chart-5"),
        collection(HERE_MINE, "Mine"),
        collection(REMOVED_KEPT, "Old kept"),
        collection(REMOVED_GONE, "Old gone")
      ]
    })
  );
  await putEntry(copyDir, meta(FILE_A, { collections: [CONTRACTS, HERE_NOTES, REMOVED_GONE], title: "Edited here" }), "A body edited here.\n");
  await putEntry(copyDir, meta(FILE_B, { collections: [HERE_MINE] }), "B body.\n");
  await putEntry(copyDir, meta(OWN_A, { collections: [REMOVED_KEPT, HERE_MINE], savedFrom: { by: "agent", sessionId: "chat-1" } }), "My own note.\n", { linkContext: 3, future: { x: 1 } });
  await putEntry(copyDir, meta(OWN_B, { linkState: "failed" }), "Another own note.\n");
  await putEntry(copyDir, meta(REMOVED, { collections: [CONTRACTS] }), "Removed in the file.\n");
  await put(join(copyDir, "state.json"), serializeKnowledgeLinkingState({ ...emptyKnowledgeLinkingState(), session: "2026-11-01T00-00-00" }));
  await put(
    join(copyDir, "concept-merges.json"),
    JSON.stringify({
      version: 1,
      merges: [],
      rejected: [
        { id: "cm_undone1", type: "Party", concepts: ["party-acme", "party-acme-inc"], rejectedAt: "2026-12-05T00:00:00.000Z" },
        { id: "cm_shared", type: "Party", concepts: ["party-x", "party-y"], rejectedAt: "2026-11-05T00:00:00.000Z" }
      ]
    })
  );

  // The file, as `unpackGraphFile` leaves it.
  await put(
    join(dir, "collections.json"),
    JSON.stringify({ version: 1, collections: [collection(CONTRACTS, "Contracts", "chart-1"), collection(FILE_NOTES, "Notes", "chart-3")], future: true })
  );
  await putEntry(dir, meta(FILE_A, { collections: [CONTRACTS, FILE_NOTES] }), "A body from the file.\n\nSecond paragraph.\n", { linkContext: 2 });
  await putEntry(dir, meta(FILE_B, { contentHash: "cd".repeat(32), linkState: "pending" }), "B body from the file.\n");
  await put(join(dir, "state.json"), serializeKnowledgeLinkingState({ ...emptyKnowledgeLinkingState(), session: SESSION, pendingEntryIds: [FILE_B], pendingSince: null }));
  await put(join(dir, "mykg", "mykg_sessions", SESSION, "output", "nodes.jsonl"), '{"id":"party-acme"}\n');
  await put(join(dir, "mykg", "mykg_sessions", SESSION, "output", "edges.jsonl"), "");
  await put(
    join(dir, "concept-merges.json"),
    JSON.stringify({
      version: 1,
      merges: [
        { id: "cm_again", type: "Party", into: "party-acme", merged: ["party-acme-inc", "party-acme-llc"], similarity: 0.9, createdAt: "", note: "kept field" },
        { id: "cm_fine", type: "Party", into: "party-acme", merged: ["party-acme-llc"], similarity: 0.9, createdAt: "" }
      ],
      rejected: [{ id: "cm_shared", type: "Party", concepts: ["party-x", "party-y"], rejectedAt: "2026-11-05T00:00:00.000Z" }, "unreadable"],
      future: { kept: true }
    })
  );

  const plan: KnowledgeGraphUpdatePlan = {
    fileEntryIds: [FILE_A, FILE_B],
    ownEntryIds: [OWN_B, OWN_A, VANISHED],
    hereCollectionIds: [HERE_NOTES, HERE_MINE],
    removedCollectionIds: [REMOVED_KEPT, REMOVED_GONE],
    collections: { [SOURCE_CONTRACTS]: CONTRACTS, [SOURCE_NOTES]: FILE_NOTES },
    sourceLineageId: "kl_sourceaaaaaa",
    exportedAt: "2026-12-11T09:00:00.000Z",
    counts: { added: 0, updated: 2, removed: 1 }
  };
  return { appdir, copyDir, dir, plan };
}

/** The baseline an update must write: the file's entries as the file has them, fingerprinted over the source's collections. */
async function expectedBaselineEntries(dir: string, plan: KnowledgeGraphUpdatePlan): Promise<Record<string, string>> {
  const sourceOf = new Map(Object.entries(plan.collections).map(([source, local]) => [local, source]));
  const out: Record<string, string> = {};
  for (const id of plan.fileEntryIds) out[id] = fingerprintKnowledgeEntry((await readEntry(dir, id)).meta, (local) => sourceOf.get(local));
  return out;
}

test("keep-own: the copy's own entries come in unchanged but waiting to be linked, and only they are listed to be linked", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);
  const copyBefore = await snapshot(copyDir);

  const result = await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW });

  assert.deepEqual(result, { linking: 2 });
  const [inCopy, built] = [await readEntry(copyDir, OWN_A), await readEntry(dir, OWN_A)];
  assert.deepEqual(built.meta, { ...inCopy.meta, linkState: "pending" });
  assert.deepEqual(built.extra, inCopy.extra);
  assert.equal(built.body, inCopy.body);
  assert.equal((await readEntry(dir, OWN_B)).meta.linkState, "pending");
  assert.deepEqual((await readdir(join(dir, "entries"))).sort(), [`${FILE_A}.md`, `${FILE_B}.md`, `${OWN_A}.md`, `${OWN_B}.md`].sort());

  const state = parseKnowledgeLinkingState(await readJson(join(dir, "state.json")));
  assert.equal(state.session, SESSION);
  assert.deepEqual(state.pendingEntryIds, [FILE_B, OWN_B, OWN_A]);
  assert.equal(state.pendingSince, NOW.toISOString());

  for (const [path, { mode }] of await snapshot(dir)) {
    if (path.startsWith("entries/") || path.endsWith(".json")) assert.equal(mode, 0o600, path);
  }
  assert.deepEqual(await snapshot(copyDir), copyBefore);
});

test("keep-own: collections created here keep their memberships on the file's entries, a clashing name is numbered, a removed one stays only while an own entry is in it", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);
  const fileEntriesBefore = { a: await readEntry(dir, FILE_A), b: await readEntry(dir, FILE_B) };
  const copyBefore = await snapshot(copyDir);

  await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW });

  const raw = (await readJson(join(dir, "collections.json"))) as Record<string, unknown>;
  assert.equal(raw.future, true);
  const file = parseKnowledgeCollectionsConfig(raw);
  assert.deepEqual(file.rejected, []);
  assert.deepEqual(
    file.collections.map((c) => [c.id, c.name, c.color]),
    [
      [CONTRACTS, "Contracts", "chart-1"],
      [FILE_NOTES, "Notes", "chart-3"],
      [HERE_NOTES, "notes (2)", "chart-5"],
      [HERE_MINE, "Mine", "chart-2"],
      [REMOVED_KEPT, "Old kept", "chart-2"]
    ]
  );
  const mine = file.collections.find((c) => c.id === HERE_MINE)!;
  assert.deepEqual({ ...mine }, collection(HERE_MINE, "Mine"));

  // The file's entries gain the copy's memberships in kept collections, nothing else of theirs changes.
  const a = await readEntry(dir, FILE_A);
  assert.deepEqual(a.meta, { ...fileEntriesBefore.a.meta, collections: [CONTRACTS, FILE_NOTES, HERE_NOTES] });
  assert.deepEqual(a.extra, fileEntriesBefore.a.extra);
  assert.equal(a.body, fileEntriesBefore.a.body);
  const b = await readEntry(dir, FILE_B);
  assert.deepEqual(b.meta, { ...fileEntriesBefore.b.meta, collections: [HERE_MINE] });
  assert.equal(b.body, fileEntriesBefore.b.body);

  assert.deepEqual(await snapshot(copyDir), copyBefore);
});

test("keep-own: merges undone in the copy stay undone, and the file's merges they forbid are dropped", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);

  await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW });

  const raw = (await readJson(join(dir, "concept-merges.json"))) as Record<string, unknown>;
  assert.deepEqual(raw.future, { kept: true });
  const merges = parseKnowledgeConceptMergesFile(raw);
  assert.deepEqual(
    merges.merges.map((m) => m.id),
    ["cm_fine"]
  );
  assert.deepEqual(
    merges.rejected.map((r) => [r.id, r.concepts]),
    [
      ["cm_shared", ["party-x", "party-y"]],
      ["cm_undone1", ["party-acme", "party-acme-inc"]]
    ]
  );
  assert.deepEqual(merges.unreadable.rejected, ["unreadable"]);
});

test("keep-own: a merge undone in the copy stays undone when the file's concepts have other ids", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);
  await put(join(copyDir, "state.json"), serializeKnowledgeLinkingState({ ...emptyKnowledgeLinkingState(), session: SESSION }));
  const undone = { id: "cm_undone2", type: "Party", concepts: ["party-globex", "party-globexltd"], names: ["Globex", "Globex Ltd."], rejectedAt: "" };
  // Undone by a build that stored no names: one is in the copy's graph, the other only in a check.
  const unnamed = { id: "cm_undone3", type: "Party", concepts: ["party-initech", "party-initechinc"], rejectedAt: "" };
  const check = { a: "party-initechinc", b: "party-other", type: "Party", nameA: "Initech Inc.", nameB: "Other", same: false, keep: null, reason: "", similarity: 0.9, checkedAt: "" };
  await put(join(copyDir, "concept-merges.json"), JSON.stringify({ version: 1, merges: [], rejected: [undone, unnamed], checks: [check] }));
  const putNodes = (graphDir: string, nodes: [id: string, type: string, name: string][]): Promise<void> =>
    put(
      join(graphDir, "mykg", "mykg_sessions", SESSION, "output", "nodes.jsonl"),
      nodes.map(([id, type, name]) => JSON.stringify({ id, type, attributes: { name: { value: name, confidence: 1 } } })).join("\n")
    );
  await putNodes(copyDir, [["party-initech", "Party", "Initech"]]);
  await putNodes(dir, [
    ["party-1", "Party", "GLOBEX"],
    ["party-2", "Party", "Globex Ltd"],
    ["party-3", "Party", "Globex Group"],
    ["brand-1", "Brand", "Globex Ltd"],
    ["party-4", "Party", "Initech"],
    ["party-5", "Party", "Initech Inc"]
  ]);
  const merge = (id: string, type: string, into: string, merged: string[]): object => ({ id, type, into, merged, similarity: 0.9, createdAt: "" });
  await put(
    join(dir, "concept-merges.json"),
    JSON.stringify({
      version: 1,
      merges: [
        merge("cm_again", "Party", "party-2", ["party-3", "party-1"]),
        merge("cm_again_unnamed", "Party", "party-4", ["party-5"]),
        merge("cm_fine", "Party", "party-1", ["party-3", "brand-1"])
      ]
    })
  );

  await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW });

  const { merges, rejected } = parseKnowledgeConceptMergesFile(await readJson(join(dir, "concept-merges.json")));
  assert.deepEqual(merges.map((m) => m.id), ["cm_fine"]);
  assert.deepEqual(rejected, [undone, { ...unnamed, names: ["Initech", "Initech Inc."] }]);
});

test("keep-own: a merge undone in the copy that the file lists without its concepts' names gets the copy's names", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);
  const undone = { id: "cm_shared", type: "Party", concepts: ["party-x", "party-y"], rejectedAt: "2026-11-05T00:00:00.000Z" };
  await put(join(copyDir, "concept-merges.json"), JSON.stringify({ version: 1, merges: [], rejected: [{ ...undone, names: ["X", "Y"] }] }));

  await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW });

  const { rejected } = parseKnowledgeConceptMergesFile(await readJson(join(dir, "concept-merges.json")));
  assert.deepEqual(rejected, [{ ...undone, names: ["X", "Y"] }]);
});

test("both choices write a baseline of exactly the file's entries as the file has them, over the source's collections", async (t) => {
  for (const mode of ["keep-own", "mirror"] as const) {
    const { appdir, copyDir, dir, plan } = await fixture(t);
    const expected = await expectedBaselineEntries(dir, plan);

    await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode, now: NOW });

    const baseline = await readGraphBaseline(dir);
    assert.ok(baseline, mode);
    assert.deepEqual(baseline.entries, expected, mode);
    assert.deepEqual(baseline.collections, plan.collections, mode);
    assert.equal(baseline.sourceLineageId, plan.sourceLineageId, mode);
    assert.equal(baseline.exportedAt, plan.exportedAt, mode);
    assert.equal(baseline.receivedAt, NOW.toISOString(), mode);
    assert.equal((await stat(join(dir, "origin.json"))).mode & 0o777, 0o600, mode);
  }
});

test("keep-own: something of the copy that cannot be read refuses the update instead of losing it", async (t) => {
  for (const unreadable of [`entries/${OWN_A}.md`, `entries/${FILE_A}.md`, "collections.json", "concept-merges.json"]) {
    const { appdir, copyDir, dir, plan } = await fixture(t);
    // A directory in the file's place: it is there, and reading it fails.
    await rm(join(copyDir, unreadable));
    await mkdir(join(copyDir, unreadable));

    await assert.rejects(buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "keep-own", now: NOW }), { code: "EISDIR" }, unreadable);
  }
});

test("mirror: the new directory is the file as unpacked, plus the baseline", async (t) => {
  const { appdir, copyDir, dir, plan } = await fixture(t);
  const copyBefore = await snapshot(copyDir);
  const fileBefore = await snapshot(dir);

  const result = await buildUpdatedGraph({ appdir, copyDir, dir, plan, mode: "mirror", now: NOW });

  assert.deepEqual(result, { linking: 0 });
  const after = await snapshot(dir);
  assert.ok(after.delete("origin.json"));
  assert.deepEqual(after, fileBefore);
  assert.deepEqual(await snapshot(copyDir), copyBefore);
});
