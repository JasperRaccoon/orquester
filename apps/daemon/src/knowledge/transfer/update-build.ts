/**
 * Knowledge Graph plugin — building an updated copy: the unpacked file,
 * made into the copy's new graph directory, in place. The service then
 * swaps it with the copy's directory (`graphs.ts`) and writes the record.
 */

import { mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { KNOWLEDGE_COLLECTION_NAME_MAX, type KnowledgeGraphUpdateMode } from "@orquester/api";
import { headChars } from "@orquester/api/agent-chat";
import {
  emptyKnowledgeConceptMergesFile,
  emptyKnowledgeLinkingState,
  isKnowledgeEntryId,
  knowledgeCollectionsPath,
  knowledgeConceptMergesPath,
  knowledgeEntriesDir,
  knowledgeMykgDir,
  knowledgeStatePath,
  parseKnowledgeCollectionsConfig,
  parseKnowledgeConceptMergesFile,
  readKnowledgeLinkingState,
  serializeKnowledgeCollectionsFile,
  serializeKnowledgeConceptMergesFile,
  serializeKnowledgeLinkingState,
  type KnowledgeCollectionRecordConfig,
  type KnowledgeCollectionsFile,
  type KnowledgeConceptMergeRejection,
  type KnowledgeConceptMergesFile,
  type KnowledgeLinkingStateRead
} from "@orquester/config";
import { isRecord } from "@orquester/config/json";

import { mykgSessionPaths } from "../linking/mykg-files.ts";
import { attributeText, conceptNameKey } from "../search/text.ts";
import { parseEntryFile, serializeEntryFile, type ParsedEntryFile } from "../store/entry-file.ts";
import { jsonOrUndefined, readTextOrNull, writeFileAtomic } from "../store/fs.ts";
import { baselineOf, entryFileNames, writeGraphBaseline } from "./baseline.ts";
import type { KnowledgeGraphUpdatePlan } from "./update-plan.ts";

/** Entry files read or written at once. */
const ENTRY_BATCH = 64;

export interface BuildUpdatedGraphOptions {
  appdir: string;
  /** The copy's graph directory (read only: the copy stays as it is until the swap). */
  copyDir: string;
  /** The unpacked file (`unpackGraphFile` with the copy's collection ids): made into the new directory in place. */
  dir: string;
  plan: KnowledgeGraphUpdatePlan;
  mode: KnowledgeGraphUpdateMode;
  now: Date;
}

/**
 * Makes `dir` the copy's new graph directory, without its record (`graph.json`, the service's):
 * - both choices: the new baseline (`baseline.ts` `baselineOf`, over the file's entries as they
 *   now are in `dir`, with the plan's collections mapping, lineage id and export date);
 * - keep-own: the copy's own entries copied in unchanged but `pending` (and listed pending in
 *   `state.json`), the collections created here and the removed ones that hold an own entry added
 *   to `collections.json`, every file entry's memberships in those collections carried over from
 *   the copy, and the merges undone in the copy kept undone in `concept-merges.json`;
 * - mirror: nothing more.
 * Answers how many entries it left to be linked.
 */
export async function buildUpdatedGraph(options: BuildUpdatedGraphOptions): Promise<{ linking: number }> {
  const { appdir, copyDir, dir, plan } = options;
  const fileEntryIds = new Set(plan.fileEntryIds);
  // Before the own entries come in: the baseline reads only the file's, and fewer files this way.
  const baseline = await baselineOf({
    appdir,
    graphDir: dir,
    fileEntryIds,
    collections: new Map(Object.entries(plan.collections)),
    sourceLineageId: plan.sourceLineageId,
    exportedAt: plan.exportedAt,
    receivedAt: options.now
  });
  await writeGraphBaseline(dir, baseline);
  if (options.mode === "mirror") return { linking: 0 };

  const copyEntries = knowledgeEntriesDir(appdir, copyDir);
  const dirEntries = knowledgeEntriesDir(appdir, dir);

  // a. The own entries, unchanged but waiting to be linked.
  const ownIds = [...new Set(plan.ownEntryIds)].filter((id) => isKnowledgeEntryId(id) && !fileEntryIds.has(id));
  const copied: string[] = [];
  /** Every collection id an own entry is in. */
  const ownCollections = new Set<string>();
  if (ownIds.length > 0) await mkdir(dirEntries, { recursive: true, mode: 0o700 });
  await inBatches(ownIds, async (id) => {
    const parsed = await readEntry(copyEntries, id);
    if (parsed === null) return;
    for (const collection of parsed.meta.collections) ownCollections.add(collection);
    await writeFile(join(dirEntries, `${id}.md`), serializeEntryFile({ ...parsed.meta, linkState: "pending" }, parsed.extra, parsed.body), { mode: 0o600 });
    copied.push(id);
  });
  // In the plan's order (the batches finish in any order).
  const order = new Map(ownIds.map((id, i) => [id, i]));
  copied.sort((a, b) => order.get(a)! - order.get(b)!);

  // b. Listed pending: myKG's next update run extracts exactly them against the file's concept graph.
  if (copied.length > 0) await listPending(knowledgeStatePath(appdir, dir), copied, options.now);

  // c. The collections created here, and the removed ones an own entry is in, as the copy has them.
  const keep = new Set([...plan.hereCollectionIds, ...plan.removedCollectionIds.filter((id) => ownCollections.has(id))]);
  const keptIds = await keepCollections(knowledgeCollectionsPath(appdir, copyDir), knowledgeCollectionsPath(appdir, dir), (id) => keep.has(id));

  // d. The file's entries keep their memberships in those collections (bodies and hashes untouched).
  if (keptIds.size > 0) await carryMemberships(copyEntries, dirEntries, fileEntryIds, keptIds);

  // e. What was undone here stays undone.
  await keepUndoneMerges(appdir, copyDir, dir);

  return { linking: copied.length };
}

async function inBatches<T>(items: readonly T[], task: (item: T) => Promise<void>): Promise<void> {
  for (let start = 0; start < items.length; start += ENTRY_BATCH) {
    await Promise.all(items.slice(start, start + ENTRY_BATCH).map(task));
  }
}

/** The entry file in `entriesDir`, or null when it is not there. One that does not read throws: skipped, the swap would lose it. */
async function readEntry(entriesDir: string, id: string): Promise<ParsedEntryFile | null> {
  const text = await readTextOrNull(join(entriesDir, `${id}.md`));
  return text === null ? null : parseEntryFile(text, id);
}

async function listPending(path: string, ids: readonly string[], now: Date): Promise<void> {
  const text = await readTextOrNull(path);
  // The unpack always writes a state it reads; the empty state stands in for a missing one.
  const read: KnowledgeLinkingStateRead = text === null ? { kind: "current", state: emptyKnowledgeLinkingState() } : readKnowledgeLinkingState(JSON.parse(text));
  const state = read.state;
  const listed = new Set(state.pendingEntryIds);
  for (const id of ids) {
    if (listed.has(id)) continue;
    listed.add(id);
    state.pendingEntryIds.push(id);
  }
  state.pendingSince ??= now.toISOString();
  await writeFileAtomic(path, serializeKnowledgeLinkingState(state, read.kind === "newer" ? read.version : undefined));
}

async function readCollections(path: string): Promise<KnowledgeCollectionsFile | null> {
  const text = await readTextOrNull(path);
  if (text === null) return null;
  try {
    return parseKnowledgeCollectionsConfig(JSON.parse(text));
  } catch {
    return null;
  }
}

const nameKey = (name: string): string => name.trim().toLowerCase();

/** `name`, numbered until no name in `taken` is it (case-insensitive), within the collection name limit. */
function freeName(name: string, taken: ReadonlySet<string>): string {
  if (!taken.has(nameKey(name))) return name;
  for (let n = 2; ; n += 1) {
    const suffix = ` (${n})`;
    const candidate = `${headChars(name.trim(), KNOWLEDGE_COLLECTION_NAME_MAX - suffix.length)}${suffix}`;
    if (!taken.has(nameKey(candidate))) return candidate;
  }
}

/**
 * Appends the copy's collections `keep` takes to the new directory's collections file, ids, names,
 * colours and dates as the copy has them; a name the file's collections already use is numbered
 * ("Notes (2)"). Answers the ids added.
 */
async function keepCollections(copyPath: string, dirPath: string, keep: (id: string) => boolean): Promise<Set<string>> {
  const kept = new Set<string>();
  const copy = await readCollections(copyPath);
  const wanted = copy?.collections.filter((collection) => keep(collection.id)) ?? [];
  if (wanted.length === 0) return kept;
  const text = await readTextOrNull(dirPath);
  // A file without collections: a new collections file. One that does not read is the unpack's to refuse; left alone here.
  const file = text === null ? parseKnowledgeCollectionsConfig({ version: 1, collections: [] }) : await readCollections(dirPath);
  if (file === null) return kept;
  const ids = new Set(file.collections.map((collection) => collection.id));
  const names = new Set(file.collections.map((collection) => nameKey(collection.name)));
  const added: KnowledgeCollectionRecordConfig[] = [];
  for (const collection of wanted) {
    if (ids.has(collection.id)) continue;
    const name = freeName(collection.name, names);
    ids.add(collection.id);
    names.add(nameKey(name));
    added.push({ ...collection, name });
    kept.add(collection.id);
  }
  if (added.length === 0) return kept;
  await writeFileAtomic(dirPath, `${JSON.stringify(serializeKnowledgeCollectionsFile({ ...file, collections: [...file.collections, ...added] }), null, 2)}\n`);
  return kept;
}

/** For every file entry the copy also has: its memberships in `keptIds`, added to the entry in the new directory. */
async function carryMemberships(copyEntries: string, dirEntries: string, fileEntryIds: ReadonlySet<string>, keptIds: ReadonlySet<string>): Promise<void> {
  const shared = (await entryFileNames(copyEntries)).map((name) => name.slice(0, -3)).filter((id) => fileEntryIds.has(id));
  await inBatches(shared, async (id) => {
    const inCopy = await readEntry(copyEntries, id);
    const memberships = inCopy?.meta.collections.filter((collection) => keptIds.has(collection)) ?? [];
    if (memberships.length === 0) return;
    const entry = await readEntry(dirEntries, id);
    if (entry === null) return;
    const missing = memberships.filter((collection) => !entry.meta.collections.includes(collection));
    if (missing.length === 0) return;
    // Only the frontmatter's collections change: the body, its hash and myKG's input stay the file's.
    await writeFile(join(dirEntries, `${id}.md`), serializeEntryFile({ ...entry.meta, collections: [...entry.meta.collections, ...missing] }, entry.extra, entry.body), {
      mode: 0o600
    });
  });
}

/** The file as this build reads it; null when it is not there or is not this build's to rewrite. */
async function readMerges(path: string): Promise<KnowledgeConceptMergesFile | null> {
  const text = await readTextOrNull(path);
  if (text === null) return null;
  try {
    return parseKnowledgeConceptMergesFile(JSON.parse(text));
  } catch {
    return null;
  }
}

/** The type and name of every concept of the graph in `dir`, by id; none before its first link. */
async function readConcepts(appdir: string, dir: string): Promise<Map<string, { type: string; name: string }>> {
  const concepts = new Map<string, { type: string; name: string }>();
  const state = await readTextOrNull(knowledgeStatePath(appdir, dir));
  const session = state === null ? null : readKnowledgeLinkingState(JSON.parse(state)).state.session;
  if (session === null) return concepts;
  const nodes = await readTextOrNull(mykgSessionPaths(knowledgeMykgDir(appdir, dir), session).nodes);
  for (const line of nodes?.split("\n") ?? []) {
    const node = jsonOrUndefined(line);
    if (!isRecord(node) || typeof node.id !== "string" || typeof node.type !== "string" || concepts.has(node.id)) continue;
    const name = isRecord(node.attributes) ? attributeText(node.attributes.name) : null;
    concepts.set(node.id, { type: node.type, name: name ?? node.id });
  }
  return concepts;
}

/**
 * The copy's undone merges. One stored without its concepts' names (an older build's) gets them from
 * the copy's graph or checks, which the update replaces: only the names find the concepts again
 * under other ids.
 */
async function readUndoneMerges(appdir: string, copyDir: string): Promise<KnowledgeConceptMergeRejection[]> {
  const copy = await readMerges(knowledgeConceptMergesPath(appdir, copyDir));
  if (copy === null || copy.rejected.every(({ concepts, names }) => concepts.every((_, i) => names?.[i]))) return copy?.rejected ?? [];
  const nameOf = new Map<string, string>();
  for (const { a, b, nameA, nameB } of copy.checks) nameOf.set(a, nameA).set(b, nameB);
  for (const [id, { name }] of await readConcepts(appdir, copyDir)) nameOf.set(id, name);
  return copy.rejected.map((rejection) => {
    const names = rejection.concepts.map((id, i) => rejection.names?.[i] || (nameOf.get(id) ?? ""));
    return names.some(Boolean) ? { ...rejection, names } : rejection;
  });
}

/**
 * The copy's undone merges kept undone: its rejections the file lacks are added, those the file has
 * without their concepts' names get the copy's, and the file's merges one of them forbids (two of
 * the merge's concepts in one rejection, one whose id the file's graph lacks found by its name, as
 * `search/concept-merges.ts` reads them) are dropped, so they are not applied again.
 */
async function keepUndoneMerges(appdir: string, copyDir: string, dir: string): Promise<void> {
  const dirPath = knowledgeConceptMergesPath(appdir, dir);
  const rejected = await readUndoneMerges(appdir, copyDir);
  if (rejected.length === 0) return;
  const exists = (await readTextOrNull(dirPath)) !== null;
  const file = exists ? await readMerges(dirPath) : emptyKnowledgeConceptMergesFile();
  // A file a newer build wrote is not this build's to rewrite (the daemon then applies no merges).
  if (file === null) return;
  const named = file.merges.length > 0 && rejected.some((rejection) => rejection.names?.some(Boolean));
  const inFile = named ? await readConcepts(appdir, dir) : new Map<string, { type: string; name: string }>();
  const idsOfKey = new Map<string, string[]>();
  for (const [id, { type, name }] of inFile) {
    const key = conceptNameKey(type, name);
    idsOfKey.set(key, [...(idsOfKey.get(key) ?? []), id]);
  }
  // Per undone concept, the ids it has in the file's graph (concepts that share its name all stand for it).
  const undone = rejected.map(({ type, concepts, names }) =>
    concepts.map((id, i) => {
      const name = names?.[i];
      return inFile.has(id) || !name ? [id] : (idsOfKey.get(conceptNameKey(type, name)) ?? [id]);
    })
  );
  const merges = file.merges.filter((merge) => {
    const concepts = new Set([merge.into, ...merge.merged]);
    return !undone.some((rejection) => {
      const held = rejection.map((ids) => ids.filter((id) => concepts.has(id)));
      return held.some((ids, i) => held.slice(i + 1).some((others) => ids.some((a) => others.some((b) => a !== b))));
    });
  });
  const known = new Set(file.rejected.map((rejection) => rejection.id));
  const added = rejected.filter((rejection) => !known.has(rejection.id));
  let filled = false;
  const inBoth = file.rejected.map((rejection) => {
    const copy = rejected.find((own) => own.id === rejection.id);
    const names = rejection.concepts.map((id, i) => rejection.names?.[i] || (copy?.names?.[copy.concepts.indexOf(id)] ?? ""));
    if (names.every((name, i) => name === (rejection.names?.[i] ?? ""))) return rejection;
    filled = true;
    return { ...rejection, names };
  });
  if (added.length === 0 && !filled && merges.length === file.merges.length) return;
  await writeFileAtomic(dirPath, serializeKnowledgeConceptMergesFile({ ...file, merges, rejected: [...inBoth, ...added] }));
}
