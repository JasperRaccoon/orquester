import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";
import { KNOWLEDGE_GRAPH_UPDATE_LIST_MAX, type KnowledgeEntryMeta } from "@orquester/api";
import type { KnowledgeGraphBaselineRecord } from "@orquester/config";

import { serializeEntryFile } from "../store/entry-file.ts";
import { baselineOf, readGraphEntryBody } from "./baseline.ts";
import type { UnpackedGraphFile } from "./graph-file.ts";
import { collectionIdForCopy, computeUpdatePreview, type ComputeUpdatePreviewOptions } from "./update-preview.ts";

const NOW = "2026-12-01T10:00:00.000Z";
const eid = (name: string): string => `ke_${name.padEnd(12, "0")}`;
const cid = (name: string): string => `kc_${name.padEnd(10, "0")}`;

interface Doc {
  id: string;
  title?: string;
  body?: string;
  kind?: string;
  author?: string | null;
  collections?: string[];
}

interface Collection {
  id: string;
  name: string;
}

function metaOf(doc: Doc, body: string): KnowledgeEntryMeta {
  return {
    id: doc.id,
    title: doc.title ?? `Title of ${doc.id}`,
    kind: doc.kind ?? "note",
    author: doc.author ?? null,
    handle: null,
    url: null,
    postedAt: null,
    savedAt: NOW,
    updatedAt: NOW,
    savedFrom: { by: "user" },
    collections: doc.collections ?? [],
    contentHash: createHash("sha256").update(body).digest("hex"),
    linkState: "linked"
  };
}

/** A graph directory holding exactly these entries and collections. */
async function writeGraph(dir: string, docs: Doc[], collections: Collection[]): Promise<void> {
  await rm(dir, { recursive: true, force: true });
  await mkdir(join(dir, "entries"), { recursive: true });
  for (const doc of docs) {
    const body = doc.body ?? `Body of ${doc.id}.\n`;
    await writeFile(join(dir, "entries", `${doc.id}.md`), serializeEntryFile(metaOf(doc, body), {}, body));
  }
  const records = collections.map((c) => ({ ...c, description: "", color: "chart-1", createdAt: NOW, updatedAt: NOW }));
  await writeFile(join(dir, "collections.json"), JSON.stringify({ version: 1, collections: records }));
}

async function tempRoot(t: TestContext): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), "kg-update-preview-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  return root;
}

/** The baseline a copy got when it received `received` (entries and collections under the copy's ids). */
async function baselineFor(root: string, received: Doc[], receivedCollections: Collection[], collections: Record<string, string>, exportedAt: string): Promise<KnowledgeGraphBaselineRecord> {
  const dir = join(root, "received");
  await writeGraph(dir, received, receivedCollections);
  return baselineOf({
    appdir: root,
    graphDir: dir,
    fileEntryIds: new Set(received.map((doc) => doc.id)),
    collections: new Map(Object.entries(collections)),
    sourceLineageId: "kl_sourcesourcesour",
    exportedAt,
    receivedAt: new Date("2026-12-01T12:00:00.000Z")
  });
}

interface Scenario {
  baseline: KnowledgeGraphBaselineRecord | null;
  copy: Doc[];
  copyCollections: Collection[];
  /** The file's entries, under the ids its collections take in the unpacked directory. */
  file: Doc[];
  /** The file's collections by their source ids. */
  fileCollections: { sourceId: string; name: string }[];
  lineageId?: string | null;
  exportedAt?: string | null;
  profiles?: Record<string, { id: string; name: string }[]>;
  /** An entry of the copy that is there and cannot be read. */
  unreadable?: string;
}

/** Unpacks the scenario's file as an update would (collection ids from `collectionIdForCopy`, else minted), then previews it. */
async function preview(root: string, scenario: Scenario): Promise<Awaited<ReturnType<typeof computeUpdatePreview>>> {
  const idFor = collectionIdForCopy(scenario.baseline, scenario.copyCollections);
  const collections = scenario.fileCollections.map((c) => ({ sourceId: c.sourceId, id: idFor({ id: c.sourceId, name: c.name }) ?? cid(`new${c.sourceId.slice(3, 9)}`), name: c.name }));
  const copyDir = join(root, "copy");
  const unpackedDir = join(root, "unpacked");
  await writeGraph(copyDir, scenario.copy, scenario.copyCollections);
  if (scenario.unreadable) await mkdir(join(copyDir, "entries", `${scenario.unreadable}.md`));
  await writeGraph(unpackedDir, scenario.file, collections.map(({ id, name }) => ({ id, name })));
  const unpacked: UnpackedGraphFile = {
    graph: { name: "Legal", description: "", subject: "", prompts: "neutral" },
    entryIds: scenario.file.map((doc) => doc.id).sort(),
    counts: { entries: scenario.file.length, collections: collections.length, concepts: 420 },
    sourceLineageId: null,
    lineageId: scenario.lineageId === undefined ? "kl_sourcesourcesour" : scenario.lineageId,
    exportedAt: scenario.exportedAt === undefined ? "2026-12-10T09:00:00.000Z" : scenario.exportedAt,
    collections
  };
  const options: ComputeUpdatePreviewOptions = {
    appdir: root,
    copyDir,
    unpackedDir,
    unpacked,
    baseline: scenario.baseline,
    profilesFor: (id) => scenario.profiles?.[id] ?? [],
    conceptsBefore: 300
  };
  return computeUpdatePreview(options);
}

const ids = (list: { items: { id: string | null }[] }): (string | null)[] => list.items.map((item) => item.id);

// Source collection ids (in the file) and the copy's ids for them.
const SRC_CONTRACTS = cid("srccontr");
const SRC_CUSTOMERS = cid("srccustom");
const SRC_SUPPLIERS = cid("srcsuppl");
const SRC_DRAFTS = cid("srcdrafts");
const SRC_EVIDENCE = cid("srcevid");
const CONTRACTS = cid("contracts");
const CUSTOMERS = cid("customers");
const DRAFTS = cid("drafts");
const EVIDENCE = cid("evidence");
const MINE = cid("mine");
const SALES = { id: "sp_sales", name: "Sales" };
const PERSONAL = { id: "sp_personal", name: "Personal" };

test("an exact copy: every row of the comparison table, with collections, profiles and both choices' outcomes", async (t) => {
  const root = await tempRoot(t);
  const received: Doc[] = [
    { id: eid("same"), title: "Same", collections: [CONTRACTS] },
    { id: eid("filechg"), title: "Changed in file", body: "Intro.\n\nOld clause.\n\nOutro.\n" },
    { id: eid("herechg"), title: "Edited here" },
    { id: eid("bothchg"), title: "Both changed", kind: "note", author: null },
    { id: eid("alike"), title: "Changed alike", body: "v1\n" },
    { id: eid("moved"), title: "Moved", collections: [CONTRACTS] },
    { id: eid("filed"), title: "Filed here", collections: [CONTRACTS] },
    { id: eid("deleted"), title: "Deleted here" },
    { id: eid("removed"), title: "Removed in file", collections: [DRAFTS] },
    { id: eid("gone"), title: "Gone from both" }
  ];
  const receivedCollections = [
    { id: CONTRACTS, name: "Contracts" },
    { id: CUSTOMERS, name: "Customers" },
    { id: DRAFTS, name: "Drafts" },
    { id: EVIDENCE, name: "Evidence" }
  ];
  const baseline = await baselineFor(
    root,
    received,
    receivedCollections,
    { [SRC_CONTRACTS]: CONTRACTS, [SRC_CUSTOMERS]: CUSTOMERS, [SRC_DRAFTS]: DRAFTS, [SRC_EVIDENCE]: EVIDENCE },
    "2026-12-01T09:00:00.000Z"
  );
  const bigBody = "x".repeat(130_000);
  const { preview: result, plan } = await preview(root, {
    baseline,
    copyCollections: [...receivedCollections, { id: MINE, name: "Mine" }],
    copy: [
      received[0]!,
      received[1]!,
      { ...received[2]!, title: "Edited here (my title)" },
      { ...received[3]!, author: "Partner" },
      { ...received[4]!, body: "v2\n" },
      received[5]!,
      { ...received[6]!, collections: [CONTRACTS, MINE] },
      received[8]!,
      { id: eid("own"), title: "Own note", body: bigBody, collections: [EVIDENCE, MINE] },
      { id: eid("ownsmall"), title: "Another own note" }
    ],
    fileCollections: [
      { sourceId: SRC_CONTRACTS, name: "Contracts" },
      { sourceId: SRC_CUSTOMERS, name: "Clients" },
      { sourceId: SRC_SUPPLIERS, name: "Suppliers" }
    ],
    file: [
      received[0]!,
      { ...received[1]!, body: "Intro.\n\nNew clause.\n\nOutro.\n" },
      received[2]!,
      { ...received[3]!, kind: "contract" },
      { ...received[4]!, body: "v2\n" },
      { ...received[5]!, collections: [CUSTOMERS] },
      received[6]!,
      received[7]!,
      { id: eid("added"), title: "Added in file" }
    ],
    profiles: { [DRAFTS]: [SALES], [MINE]: [PERSONAL], [CUSTOMERS]: [SALES] }
  });

  assert.equal(result.exact, true);
  assert.equal(result.older, false);
  assert.equal(result.nothingToUpdate, false);
  assert.deepEqual(result.file, { graphName: "Legal", exportedAt: "2026-12-10T09:00:00.000Z" });
  assert.deepEqual(result.lastReceived, { exportedAt: "2026-12-01T09:00:00.000Z", at: "2026-12-01T12:00:00.000Z" });

  assert.deepEqual(result.fileChanges.added, { count: 1, items: [{ id: eid("added"), title: "Added in file" }] });
  assert.deepEqual(result.fileChanges.removed, { count: 1, items: [{ id: eid("removed"), title: "Removed in file" }] });
  assert.deepEqual(result.fileChanges.updated, {
    count: 3,
    items: [
      { id: eid("bothchg"), title: "Both changed", changedIn: "both", fields: ["kind", "author"], body: null },
      {
        id: eid("filechg"),
        title: "Changed in file",
        changedIn: "file",
        fields: ["body"],
        body: {
          parts: [
            { kind: "same", paragraphs: 1 },
            { kind: "removed", text: "Old clause." },
            { kind: "added", text: "New clause." },
            { kind: "same", paragraphs: 1 }
          ],
          truncated: false
        }
      },
      { id: eid("moved"), title: "Moved", changedIn: "file", fields: ["collections"], body: null }
    ]
  });
  assert.deepEqual(result.localChanges.edited, {
    count: 1,
    items: [{ id: eid("herechg"), title: "Edited here", changedIn: "here", fields: ["title"], titleHere: "Edited here (my title)", body: null }]
  });
  assert.deepEqual(result.localChanges.deleted, { count: 1, items: [{ id: eid("deleted"), title: "Deleted here" }] });
  assert.deepEqual(result.localChanges.own, {
    count: 2,
    items: [
      { id: eid("ownsmall"), title: "Another own note" },
      { id: eid("own"), title: "Own note" }
    ]
  });

  const suppliersId = plan.collections[SRC_SUPPLIERS]!;
  assert.deepEqual(result.fileChanges.collections, {
    added: [{ id: null, name: "Suppliers", profiles: [] }],
    renamed: [{ id: CUSTOMERS, name: "Clients", nameHere: "Customers", profiles: [SALES] }],
    removed: [
      { id: DRAFTS, name: "Drafts", profiles: [SALES] },
      { id: EVIDENCE, name: "Evidence", profiles: [] }
    ]
  });
  assert.deepEqual(result.localChanges.collections, [{ id: MINE, name: "Mine", profiles: [PERSONAL] }]);

  // 10 entries here; the file has 9; 2 of them are the copy's own (the big one is 3 myKG tasks).
  assert.deepEqual(result.outcomes["keep-own"], {
    entries: { before: 10, after: 11 },
    concepts: { before: 300, after: 420 },
    linking: { entries: 2, tasks: 4 },
    collectionsRemoved: [{ id: DRAFTS, name: "Drafts", profiles: [SALES] }],
    entriesRemoved: 1
  });
  assert.deepEqual(result.outcomes.mirror, {
    entries: { before: 10, after: 9 },
    concepts: { before: 300, after: 420 },
    linking: { entries: 0, tasks: 0 },
    collectionsRemoved: [
      { id: DRAFTS, name: "Drafts", profiles: [SALES] },
      { id: EVIDENCE, name: "Evidence", profiles: [] },
      { id: MINE, name: "Mine", profiles: [PERSONAL] }
    ],
    entriesRemoved: 3
  });

  assert.deepEqual(plan, {
    fileEntryIds: [eid("added"), eid("alike"), eid("bothchg"), eid("deleted"), eid("filechg"), eid("filed"), eid("herechg"), eid("moved"), eid("same")],
    ownEntryIds: [eid("own"), eid("ownsmall")],
    hereCollectionIds: [MINE],
    removedCollectionIds: [DRAFTS, EVIDENCE],
    collections: { [SRC_CONTRACTS]: CONTRACTS, [SRC_CUSTOMERS]: CUSTOMERS, [SRC_SUPPLIERS]: suppliersId },
    sourceLineageId: "kl_sourcesourcesour",
    exportedAt: "2026-12-10T09:00:00.000Z",
    counts: { added: 1, updated: 3, removed: 1 }
  });
});

test("a copy without a baseline: collections matched by name, differences of unknown origin, the copy's extras its own", async (t) => {
  const root = await tempRoot(t);
  const { preview: result, plan } = await preview(root, {
    baseline: null,
    copyCollections: [
      { id: CONTRACTS, name: " contracts" },
      { id: MINE, name: "Mine" }
    ],
    copy: [
      { id: eid("same"), title: "Same", collections: [CONTRACTS, MINE] },
      { id: eid("differs"), title: "Differs", body: "Old.\n" },
      { id: eid("onlyhere"), title: "Only here" }
    ],
    fileCollections: [
      { sourceId: SRC_CONTRACTS, name: "Contracts" },
      { sourceId: SRC_SUPPLIERS, name: "Suppliers" }
    ],
    file: [
      { id: eid("same"), title: "Same", collections: [CONTRACTS] },
      { id: eid("differs"), title: "Differs", body: "New.\n" },
      { id: eid("onlyfile"), title: "Only in the file" }
    ],
    lineageId: null,
    profiles: { [MINE]: [PERSONAL] }
  });

  assert.equal(result.exact, false);
  assert.equal(result.lastReceived, null);
  assert.equal(result.older, false);
  assert.deepEqual(ids(result.fileChanges.added), [eid("onlyfile")]);
  assert.deepEqual(result.fileChanges.updated.items.map(({ id, changedIn, fields }) => ({ id, changedIn, fields })), [{ id: eid("differs"), changedIn: "unknown", fields: ["body"] }]);
  assert.deepEqual(result.fileChanges.removed, { count: 0, items: [] });
  assert.deepEqual(result.localChanges.edited, { count: 0, items: [] });
  assert.deepEqual(result.localChanges.deleted, { count: 0, items: [] });
  assert.deepEqual(ids(result.localChanges.own), [eid("onlyhere")]);
  assert.deepEqual(result.fileChanges.collections, {
    added: [{ id: null, name: "Suppliers", profiles: [] }],
    renamed: [{ id: CONTRACTS, name: "Contracts", nameHere: " contracts", profiles: [] }],
    removed: []
  });
  assert.deepEqual(result.localChanges.collections, [{ id: MINE, name: "Mine", profiles: [PERSONAL] }]);
  assert.equal(plan.collections[SRC_CONTRACTS], CONTRACTS);
  assert.deepEqual(plan.removedCollectionIds, []);
  assert.deepEqual(plan.ownEntryIds, [eid("onlyhere")]);
  assert.deepEqual(plan.hereCollectionIds, [MINE]);
  assert.equal(plan.sourceLineageId, null);
  assert.deepEqual(result.outcomes["keep-own"].entries, { before: 3, after: 4 });
  assert.deepEqual(result.outcomes.mirror.collectionsRemoved, [{ id: MINE, name: "Mine", profiles: [PERSONAL] }]);
});

test("collectionIdForCopy keeps the baseline's id while the copy has it, and matches by name only without a baseline", async (t) => {
  const root = await tempRoot(t);
  const baseline = await baselineFor(root, [], [], { [SRC_CONTRACTS]: CONTRACTS, [SRC_DRAFTS]: DRAFTS }, "");
  const copy = [
    { id: CONTRACTS, name: "Contracts" },
    { id: MINE, name: "Suppliers" }
  ];
  const exact = collectionIdForCopy(baseline, copy);
  assert.equal(exact({ id: SRC_CONTRACTS, name: "Renamed" }), CONTRACTS);
  assert.equal(exact({ id: SRC_DRAFTS, name: "Drafts" }), undefined, "the copy deleted it");
  assert.equal(exact({ id: SRC_SUPPLIERS, name: "Suppliers" }), undefined, "no name matching with a baseline");
  assert.equal(exact({ id: "constructor", name: "x" }), undefined);

  const inexact = collectionIdForCopy(null, copy);
  assert.equal(inexact({ id: SRC_CONTRACTS, name: "  CONTRACTS " }), CONTRACTS);
  assert.equal(inexact({ id: SRC_DRAFTS, name: "Drafts" }), undefined);
});

test("a file as received, with only the copy's own additions: nothing to update; an older file says so", async (t) => {
  const root = await tempRoot(t);
  const received: Doc[] = [
    { id: eid("one"), title: "One", collections: [CONTRACTS] },
    { id: eid("two"), title: "Two" }
  ];
  const collections = [{ id: CONTRACTS, name: "Contracts" }];
  const baseline = await baselineFor(root, received, collections, { [SRC_CONTRACTS]: CONTRACTS }, "2026-12-05T00:00:00.000Z");
  const scenario: Scenario = {
    baseline,
    copyCollections: [...collections, { id: MINE, name: "Mine" }],
    copy: [{ ...received[0]!, collections: [CONTRACTS, MINE] }, received[1]!, { id: eid("own"), title: "Own" }],
    fileCollections: [{ sourceId: SRC_CONTRACTS, name: "Contracts" }],
    file: received,
    lineageId: null,
    exportedAt: "2026-12-04T00:00:00.000Z"
  };
  const { preview: result, plan } = await preview(root, scenario);
  assert.equal(result.nothingToUpdate, true);
  assert.equal(result.older, true);
  assert.equal(plan.sourceLineageId, "kl_sourcesourcesour", "the baseline's lineage when the file has none");

  const deleted = await preview(root, { ...scenario, copy: scenario.copy.filter((doc) => doc.id !== eid("two")) });
  assert.equal(deleted.preview.nothingToUpdate, false, "a file's document deleted here is a change");

  const newer = await preview(root, { ...scenario, exportedAt: "2026-12-06T00:00:00.000Z" });
  assert.equal(newer.preview.older, false);
});

test("a document of the copy that cannot be read refuses the preview: the update would lose it unsaid", async (t) => {
  const scenario: Scenario = { baseline: null, copy: [], copyCollections: [], file: [], fileCollections: [], unreadable: eid("own") };
  await assert.rejects(preview(await tempRoot(t), scenario), { code: "EISDIR" });
});

test("a document's text that cannot be read is an error, not an empty text; one that is gone is empty", async (t) => {
  const root = await tempRoot(t);
  const [malformed, unreadable] = [eid("malformed"), eid("unreadable")];
  await mkdir(join(root, "entries", `${unreadable}.md`), { recursive: true });
  await writeFile(join(root, "entries", `${malformed}.md`), "no frontmatter");
  await assert.rejects(readGraphEntryBody(root, root, unreadable), { code: "EISDIR" });
  await assert.rejects(readGraphEntryBody(root, root, malformed));
  assert.equal(await readGraphEntryBody(root, root, eid("gone")), "");
});

test("lists carry at most the list max, by title, with the whole count", async (t) => {
  const root = await tempRoot(t);
  const n = KNOWLEDGE_GRAPH_UPDATE_LIST_MAX + 5;
  const name = (i: number): string => `doc${String(i).padStart(4, "0")}`;
  const changed = Array.from({ length: n }, (_, i): Doc => ({ id: eid(`c${name(i)}`), title: `Changed ${name(n - 1 - i)}`, body: "Before.\n" }));
  const added = Array.from({ length: n }, (_, i): Doc => ({ id: eid(`a${name(i)}`), title: `Added ${name(n - 1 - i)}` }));
  const { preview: result } = await preview(root, {
    baseline: null,
    copyCollections: [],
    copy: changed,
    fileCollections: [],
    file: [...changed.map((doc) => ({ ...doc, body: "After.\n" })), ...added]
  });
  assert.equal(result.fileChanges.added.count, n);
  assert.equal(result.fileChanges.added.items.length, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
  assert.equal(result.fileChanges.added.items[0]!.title, `Added ${name(0)}`);
  assert.equal(result.fileChanges.updated.count, n);
  assert.equal(result.fileChanges.updated.items.length, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
  assert.equal(result.fileChanges.updated.items.at(-1)!.title, `Changed ${name(KNOWLEDGE_GRAPH_UPDATE_LIST_MAX - 1)}`);
  assert.ok(result.fileChanges.updated.items.every((item) => item.body !== null));
});
