/**
 * Knowledge Graph plugin — an update's preview (update-from-file spec, "The comparison"): what a
 * newer graph file changes in a copy and what was changed in the copy, per choice, and the plan the
 * update applies (`update-plan.ts`).
 *
 * Every entry id falls in one row of the spec's table: in the file only (new in the file, or with a
 * baseline that has it, deleted here), in both (changed in the file, here, or both, by fingerprint
 * against the baseline; `unknown` without one), in the copy only (removed in the file when the
 * baseline has it, else the copy's own). Lists carry at most {@link KNOWLEDGE_GRAPH_UPDATE_LIST_MAX}
 * items by title; body diffs are computed for the listed items only.
 */

import { setImmediate as yieldToLoop } from "node:timers/promises";
import {
  KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS,
  KNOWLEDGE_GRAPH_UPDATE_LIST_MAX,
  type KnowledgeEntryMeta,
  type KnowledgeGraphUpdateChangedDoc,
  type KnowledgeGraphUpdateCollection,
  type KnowledgeGraphUpdateDoc,
  type KnowledgeGraphUpdateField,
  type KnowledgeGraphUpdateList,
  type KnowledgeGraphUpdateOutcome,
  type KnowledgeGraphUpdatePreview
} from "@orquester/api";
import { knowledgeCollectionsPath, parseKnowledgeCollectionsConfig, type KnowledgeGraphBaselineRecord } from "@orquester/config";

import { readTextOrNull } from "../store/fs.ts";
import { fingerprintKnowledgeEntry, readGraphEntryBody, readGraphEntryMetas } from "./baseline.ts";
import type { UnpackedGraphFile } from "./graph-file.ts";
import { paragraphDiff } from "./text-diff.ts";
import type { KnowledgeGraphUpdatePlan } from "./update-plan.ts";

/** The rebuild estimate's rule (`linking/service.ts`): about 4 characters a token, one myKG task per ~16k tokens of an entry. */
const CHARS_PER_TOKEN = 4;
const TOKENS_PER_TASK = 16_000;

/**
 * The id a file's collection takes when the file is unpacked for an update of a copy (`unpackGraphFile`'s
 * `collectionIdFor`): with a baseline, the copy's id the baseline maps the source id to, while the
 * copy still has that collection; without one, the copy's collection of the same name
 * (case-insensitive, trimmed); else undefined (a new id is minted: a collection the file adds).
 * `copyCollections`: the copy's collections now.
 */
export function collectionIdForCopy(
  baseline: KnowledgeGraphBaselineRecord | null,
  copyCollections: readonly { id: string; name: string }[]
): (source: { id: string; name: string }) => string | undefined {
  if (baseline !== null) {
    const here = new Set(copyCollections.map((collection) => collection.id));
    return (source) => {
      const id = Object.hasOwn(baseline.collections, source.id) ? baseline.collections[source.id] : undefined;
      return id !== undefined && here.has(id) ? id : undefined;
    };
  }
  const byName = new Map<string, string>();
  for (const collection of copyCollections) {
    const key = nameKey(collection.name);
    if (!byName.has(key)) byName.set(key, collection.id);
  }
  return (source) => byName.get(nameKey(source.name));
}

export interface ComputeUpdatePreviewOptions {
  appdir: string;
  /** The copy's graph directory (read only). */
  copyDir: string;
  /** The file, unpacked with {@link collectionIdForCopy} (read only). */
  unpackedDir: string;
  unpacked: UnpackedGraphFile;
  /** The copy's baseline; null for a copy without one (imported before updates). */
  baseline: KnowledgeGraphBaselineRecord | null;
  /** The Agent Profiles that select a collection of the copy (by its id). */
  profilesFor(collectionId: string): { id: string; name: string }[];
  /** The concepts the copy shows now. */
  conceptsBefore: number;
}

type Entry = { meta: KnowledgeEntryMeta; body: string; size: number };

interface Changed {
  id: string;
  title: string;
  changedIn: KnowledgeGraphUpdateChangedDoc["changedIn"];
  file: Entry;
  copy: Entry;
}

/** The preview without what the service adds (`previewId`, `expiresAt`, `graph`), and the plan. */
export async function computeUpdatePreview(
  options: ComputeUpdatePreviewOptions
): Promise<{ preview: Omit<KnowledgeGraphUpdatePreview, "previewId" | "expiresAt" | "graph">; plan: KnowledgeGraphUpdatePlan }> {
  const { baseline, unpacked } = options;
  const exact = baseline !== null;
  // Without their bodies: those of the listed changed documents are read one at a time, for their diffs.
  const fileEntries = await readGraphEntryMetas(options.appdir, options.unpackedDir, { bodies: false });
  const copyEntries = await readGraphEntryMetas(options.appdir, options.copyDir, { bodies: false });
  const copyCollections = await readCollections(options.appdir, options.copyDir);

  // Collection ids: the unpacked file already uses the copy's ids where they matched.
  const planCollections: Record<string, string> = Object.fromEntries(unpacked.collections.map((collection) => [collection.sourceId, collection.id]));
  const fileSourceIdOf = new Map(unpacked.collections.map((collection) => [collection.id, collection.sourceId]));
  const copySourceIdOf = baseline === null ? fileSourceIdOf : new Map(Object.entries(baseline.collections).map(([source, local]) => [local, source]));
  const inBaseline = (id: string): boolean => baseline !== null && Object.hasOwn(baseline.entries, id);

  // The table.
  const added: KnowledgeGraphUpdateDoc[] = [];
  const deleted: KnowledgeGraphUpdateDoc[] = [];
  const updated: Changed[] = [];
  const edited: Changed[] = [];
  for (const [id, file] of fileEntries) {
    const copy = copyEntries.get(id);
    if (copy === undefined) {
      (inBaseline(id) ? deleted : added).push({ id, title: file.meta.title });
      continue;
    }
    const fpFile = fingerprintKnowledgeEntry(file.meta, (local) => fileSourceIdOf.get(local));
    const fpCopy = fingerprintKnowledgeEntry(copy.meta, (local) => copySourceIdOf.get(local));
    if (fpFile === fpCopy) continue;
    let changedIn: Changed["changedIn"] = "unknown";
    if (inBaseline(id)) {
      const received = baseline!.entries[id];
      const inFile = fpFile !== received;
      const here = fpCopy !== received;
      changedIn = inFile && here ? "both" : inFile ? "file" : "here";
    }
    (changedIn === "here" ? edited : updated).push({ id, title: file.meta.title, changedIn, file, copy });
  }
  const removed: KnowledgeGraphUpdateDoc[] = [];
  const own: KnowledgeGraphUpdateDoc[] = [];
  const ownEntries: Entry[] = [];
  for (const [id, copy] of copyEntries) {
    if (fileEntries.has(id)) continue;
    if (inBaseline(id)) {
      removed.push({ id, title: copy.meta.title });
    } else {
      own.push({ id, title: copy.meta.title });
      ownEntries.push(copy);
    }
  }

  // Collections, by the copy's ids.
  const copyIds = new Set(copyCollections.map((collection) => collection.id));
  const copyName = new Map(copyCollections.map((collection) => [collection.id, collection.name]));
  const fileIds = new Set(unpacked.collections.map((collection) => collection.id));
  const fileSourceIds = new Set(unpacked.collections.map((collection) => collection.sourceId));
  const baselineIds = new Set(baseline === null ? [] : Object.values(baseline.collections));
  const collection = (id: string | null, name: string, nameHere?: string): KnowledgeGraphUpdateCollection => ({
    id,
    name,
    ...(nameHere === undefined ? {} : { nameHere }),
    profiles: id === null ? [] : options.profilesFor(id)
  });
  const collectionsAdded = unpacked.collections.filter((c) => !copyIds.has(c.id)).map((c) => collection(null, c.name));
  const collectionsRenamed = unpacked.collections
    .filter((c) => copyIds.has(c.id) && copyName.get(c.id) !== c.name)
    .map((c) => collection(c.id, c.name, copyName.get(c.id)));
  const collectionsRemoved =
    baseline === null
      ? []
      : Object.entries(baseline.collections)
          .filter(([source, local]) => copyIds.has(local) && !fileSourceIds.has(source))
          .map(([, local]) => collection(local, copyName.get(local)!));
  const collectionsHere = copyCollections.filter((c) => !baselineIds.has(c.id) && !fileIds.has(c.id)).map((c) => collection(c.id, c.name));
  for (const list of [collectionsAdded, collectionsRenamed, collectionsRemoved, collectionsHere]) list.sort(byName);

  // What each choice leaves.
  const ownCollectionIds = new Set(ownEntries.flatMap((entry) => entry.meta.collections));
  const tasks = ownEntries.reduce((sum, { meta, size }) => {
    const tokens = Math.ceil((meta.title.length + size) / CHARS_PER_TOKEN);
    return sum + Math.max(1, Math.ceil(tokens / TOKENS_PER_TASK));
  }, 0);
  const concepts = { before: options.conceptsBefore, after: unpacked.counts.concepts };
  const keepOwn: KnowledgeGraphUpdateOutcome = {
    entries: { before: copyEntries.size, after: fileEntries.size + own.length },
    concepts,
    linking: { entries: own.length, tasks },
    collectionsRemoved: collectionsRemoved.filter((c) => !ownCollectionIds.has(c.id!)),
    entriesRemoved: removed.length
  };
  const mirror: KnowledgeGraphUpdateOutcome = {
    entries: { before: copyEntries.size, after: fileEntries.size },
    concepts: { ...concepts },
    linking: { entries: 0, tasks: 0 },
    collectionsRemoved: [...collectionsRemoved, ...collectionsHere].sort(byName),
    entriesRemoved: removed.length + own.length
  };

  const fileChanged = added.length + updated.length + removed.length + collectionsAdded.length + collectionsRenamed.length + collectionsRemoved.length > 0;
  const fileExportedAt = unpacked.exportedAt;
  const lastExportedAt = baseline === null || baseline.exportedAt === "" ? null : baseline.exportedAt;
  const bodies = {
    file: (id: string) => readGraphEntryBody(options.appdir, options.unpackedDir, id),
    copy: (id: string) => readGraphEntryBody(options.appdir, options.copyDir, id)
  };
  const preview: Omit<KnowledgeGraphUpdatePreview, "previewId" | "expiresAt" | "graph"> = {
    file: { graphName: unpacked.graph.name, exportedAt: fileExportedAt },
    lastReceived: baseline === null ? null : { exportedAt: lastExportedAt, at: baseline.receivedAt },
    exact,
    older: fileExportedAt !== null && lastExportedAt !== null && Date.parse(fileExportedAt) < Date.parse(lastExportedAt),
    nothingToUpdate: !fileChanged && edited.length === 0 && deleted.length === 0,
    fileChanges: {
      added: listOf(added),
      updated: await changedListOf(updated, fileSourceIdOf, copySourceIdOf, bodies),
      removed: listOf(removed),
      collections: { added: collectionsAdded, renamed: collectionsRenamed, removed: collectionsRemoved }
    },
    localChanges: {
      own: listOf(own),
      edited: await changedListOf(edited, fileSourceIdOf, copySourceIdOf, bodies),
      deleted: listOf(deleted),
      collections: collectionsHere
    },
    outcomes: { "keep-own": keepOwn, mirror }
  };
  const plan: KnowledgeGraphUpdatePlan = {
    fileEntryIds: [...fileEntries.keys()],
    ownEntryIds: own.map((doc) => doc.id),
    removedEntryIds: removed.map((doc) => doc.id),
    hereCollectionIds: collectionsHere.map((c) => c.id!),
    removedCollectionIds: collectionsRemoved.map((c) => c.id!),
    collections: planCollections,
    sourceLineageId: unpacked.lineageId ?? baseline?.sourceLineageId ?? null,
    exportedAt: fileExportedAt,
    counts: { added: added.length, updated: updated.length, removed: removed.length }
  };
  return { preview, plan };
}

async function readCollections(appdir: string, graphDir: string): Promise<{ id: string; name: string }[]> {
  const text = await readTextOrNull(knowledgeCollectionsPath(appdir, graphDir));
  if (text === null) return [];
  try {
    return parseKnowledgeCollectionsConfig(JSON.parse(text)).collections.map(({ id, name }) => ({ id, name }));
  } catch {
    // The store reads an unreadable file as no collections (and moves it aside).
    return [];
  }
}

function nameKey(name: string): string {
  return name.trim().toLowerCase();
}

/** By title (case-folded, then as written), then id: the same order on every server. */
function byTitle(a: { title: string; id: string }, b: { title: string; id: string }): number {
  return compare(a.title.toLowerCase(), b.title.toLowerCase()) || compare(a.title, b.title) || compare(a.id, b.id);
}

function byName(a: KnowledgeGraphUpdateCollection, b: KnowledgeGraphUpdateCollection): number {
  return compare(a.name.toLowerCase(), b.name.toLowerCase()) || compare(a.name, b.name) || compare(a.id ?? "", b.id ?? "");
}

function compare(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function listOf(docs: KnowledgeGraphUpdateDoc[]): KnowledgeGraphUpdateList<KnowledgeGraphUpdateDoc> {
  return { count: docs.length, items: [...docs].sort(byTitle).slice(0, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX) };
}

/** The listed documents with what differs; the body diffed (from the copy's text to the file's) for these only. */
async function changedListOf(
  docs: Changed[],
  fileSourceIdOf: ReadonlyMap<string, string>,
  copySourceIdOf: ReadonlyMap<string, string>,
  bodies: { file(id: string): Promise<string>; copy(id: string): Promise<string> }
): Promise<KnowledgeGraphUpdateList<KnowledgeGraphUpdateChangedDoc>> {
  const listed = [...docs].sort(byTitle).slice(0, KNOWLEDGE_GRAPH_UPDATE_LIST_MAX);
  const items: KnowledgeGraphUpdateChangedDoc[] = [];
  for (const [i, doc] of listed.entries()) {
    // Every diff may take a while on a long document: the event loop gets a turn between two.
    if (i > 0) await yieldToLoop();
    const file = doc.file.meta;
    const copy = doc.copy.meta;
    const fields: KnowledgeGraphUpdateField[] = [];
    for (const field of ["title", "kind", "author", "handle", "url", "postedAt"] as const) {
      if (file[field] !== copy[field]) fields.push(field);
    }
    if (sourceSet(file.collections, fileSourceIdOf) !== sourceSet(copy.collections, copySourceIdOf)) fields.push("collections");
    const bodyChanged = file.contentHash !== copy.contentHash;
    if (bodyChanged) fields.push("body");
    items.push({
      id: doc.id,
      title: file.title,
      changedIn: doc.changedIn,
      fields,
      ...(copy.title === file.title ? {} : { titleHere: copy.title }),
      body: bodyChanged ? paragraphDiff(await bodies.copy(doc.id), await bodies.file(doc.id), KNOWLEDGE_GRAPH_UPDATE_DIFF_MAX_CHARS) : null
    });
  }
  return { count: docs.length, items };
}

/** An entry's memberships in the source's collections, by source id (those created here left out), as one comparable key. */
function sourceSet(collections: readonly string[], sourceIdOf: ReadonlyMap<string, string>): string {
  return JSON.stringify([...new Set(collections.flatMap((id) => sourceIdOf.get(id) ?? []))].sort());
}
