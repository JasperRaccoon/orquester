/**
 * Knowledge Graph plugin — the graph file (spec
 * docs/superpowers/specs/2026-12-03-knowledge-graph-export-import-design.md): one graph, complete,
 * as a `.zip` another Orquester imports as a new graph without linking anything again.
 *
 * ## The format (`KNOWLEDGE_GRAPH_EXPORT_FORMAT`, version 1)
 *
 *   orquester-export.json     the marker: format, version, the graph's name, description, subject
 *                             and prompt set, what the file holds, the myKG session
 *   entries/<entryId>.md      as stored, without the chat that saved it
 *   collections.json          as stored
 *   state.json                the linking state reduced to what the copy needs ({@link reducedState})
 *   concept-merges.json, pair-checks.json, cluster-labels.json,
 *   concept-summaries.json, concept-families.json     as stored
 *   mykg/mykg_sessions/<session>/…   the concept graph (myKG's session), see below
 *
 * **Built from this list.** A file a later build adds to a graph directory does not travel until it
 * is added here on purpose.
 *
 * ## What never travels
 * - Which chat saved an entry (`savedFrom.sessionId` and any other key of that mapping but `by`).
 * - `graph.json` (the id, the visibility, the dates) and anything about Agent Profiles.
 * - Runs, workers, tokens, pauses, errors, a rebuild request, a session an interrupted full run left
 *   ({@link reducedState}); `run.log`.
 * - The search index (`index/`, rebuilt by the importing daemon with its own embedder), `mykg-home/`,
 *   `pair-checks/` (a round's inbox), `mykg/mykg_config.yaml` (rewritten before every run) and
 *   `mykg/input/` (the store writes it again from the entries, byte for byte).
 * - **The exporting server's paths.** myKG keeps two files of them in a session's `intermediate/`:
 *   `raw_input_folder.json`, its registry of input folders, and `working_directory.json`. Neither is
 *   written to the file, and an import removes them if it finds them: myKG 0.4.10 then registers the
 *   importing graph's input folder as the session's FIRST one, with the empty prefix the session's
 *   files were mirrored under (`folder_registry.py` `load`/`register`). Carried along, the registry
 *   would name a folder that is not the importing graph's, the real one would be registered as a
 *   SECOND folder under a prefix, and every entry would read as new and be extracted again.
 *
 * ## What an import changes in what it reads
 * - **Collection ids are minted again.** They live only in `collections.json` and the entries'
 *   frontmatter (never in the concept graph), and Agent Profiles keep the ids they ticked after a
 *   collection is gone: a graph that arrived under ids a profile on this server still ticks (the
 *   same graph imported before and deleted, a profile brought from the other server) would be seen
 *   by that profile's chats at once. Under new ids no profile selects anything of it.
 * - **Entry ids are kept**: the concept graph names its entries by them.
 * - **What waits to be linked is read from the entries too**, not only from the state: an entry
 *   saved or edited while its graph was being exported is in the file as `pending` whether or not
 *   the state read a moment earlier lists it.
 * - **An entry marked `failed` that the concept graph holds is `linked`** (a rebuild that failed
 *   marks every entry failed and asks for another rebuild, which does not travel); one the concept
 *   graph does not hold waits to be linked; one myKG gave up on stays `failed`.
 *
 * ## Reading one back — strictly
 * The zip is extracted with the importer's rules (`agent-profile/import/zip.ts`: no absolute paths,
 * `..`, symlinks or encrypted entries; counted sizes). Then anything unexpected refuses the WHOLE
 * file (`KNOWLEDGE_INVALID`): a top-level entry not listed above, a missing or foreign marker, a
 * later format version, an entry file that does not read, a collections, state or derived file that
 * does not parse, a state from a newer Orquester, a concept graph other than the session the state
 * names, or one without its nodes and edges.
 */

import { chmod, lstat, mkdir, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";
import yauzl from "yauzl";
import {
  KNOWLEDGE_GRAPH_DESCRIPTION_MAX,
  KNOWLEDGE_GRAPH_NAME_MAX,
  KNOWLEDGE_GRAPH_SUBJECT_MAX,
  type KnowledgeGraphPrompts,
  type KnowledgeLinkState
} from "@orquester/api";
import {
  KNOWLEDGE_GRAPH_EXPORT_FORMAT,
  KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE,
  KNOWLEDGE_GRAPH_EXPORT_VERSION,
  KNOWLEDGE_GRAPH_ID_PATTERN,
  KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS,
  emptyKnowledgeLinkingState,
  isKnowledgeEntryId,
  knowledgeClusterLabelsPath,
  knowledgeCollectionsPath,
  knowledgeConceptFamiliesPath,
  knowledgeConceptMergesPath,
  knowledgeConceptSummariesPath,
  knowledgeEntriesDir,
  knowledgeMykgDir,
  knowledgePairChecksPath,
  knowledgeStatePath,
  parseKnowledgeCollectionsConfig,
  readKnowledgeGraphExportMarker,
  readKnowledgeLinkingState,
  serializeKnowledgeCollectionsFile,
  serializeKnowledgeLinkingState,
  type KnowledgeGraphExportMarker,
  type KnowledgeLinkingStateRecord
} from "@orquester/config";

import { AgentProfileError } from "../../agent-profile/errors.ts";
import { startTsWorker } from "../../ts-worker.ts";
import type { UnpackJob, UnpackReply } from "./unpack-worker.ts";
import {
  COMMITTED_MANIFEST_FILE,
  GOOD_GRAPH_DIR,
  MYKG_MANIFEST_FILE,
  MYKG_SESSIONS_DIR,
  isMykgSessionName,
  mykgSessionPaths,
  readFailedEntryIds,
  type MykgSessionPaths
} from "../linking/mykg-files.ts";
import { parseEntryFile, serializeEntryFile } from "../store/entry-file.ts";
import { KnowledgeError, type KnowledgeLogger } from "../store/errors.ts";
import { isTempName, readTextOrNull } from "../store/fs.ts";
import { newKnowledgeCollectionId } from "../store/ids.ts";
import { ZipFileWriter, ZipTooLargeError, type ZipItem } from "./zip-writer.ts";

/** The graph's derived files, by name in the file: what Orquester computed over the concept graph. */
const DERIVED_FILES: readonly { name: string; path: (appdir: string, graphDir: string) => string }[] = [
  { name: "concept-merges.json", path: knowledgeConceptMergesPath },
  { name: "pair-checks.json", path: knowledgePairChecksPath },
  { name: "cluster-labels.json", path: knowledgeClusterLabelsPath },
  { name: "concept-summaries.json", path: knowledgeConceptSummariesPath },
  { name: "concept-families.json", path: knowledgeConceptFamiliesPath }
];

const ENTRIES_DIR = "entries";
const COLLECTIONS_FILE = "collections.json";
const STATE_FILE = "state.json";
const MYKG_DIR = "mykg";

const TOP_LEVEL: ReadonlySet<string> = new Set([
  KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE,
  ENTRIES_DIR,
  COLLECTIONS_FILE,
  STATE_FILE,
  MYKG_DIR,
  ...DERIVED_FILES.map((file) => file.name)
]);

/** myKG's own record of the exporting server's paths (see the header), and its log. */
const SESSION_PATH_FILES: readonly string[] = ["raw_input_folder.json", "working_directory.json"];
const SESSION_LOG_FILE = "run.log";

/**
 * What an unpacked graph file may hold. The upload is at most the shared upload limit; this bounds
 * what it inflates to (text compresses about tenfold) and how many files that is.
 */
/** Entry files read at once while exporting. */
const ENTRY_READ_BATCH = 64;

export const GRAPH_FILE_LIMITS = { maxEntries: 2_000_000, maxBytes: 8 * 1024 * 1024 * 1024 };

function refuse(message: string): never {
  throw new KnowledgeError("KNOWLEDGE_INVALID", `The graph file was refused: ${message}`);
}

const isRecord = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);

async function isFile(path: string): Promise<boolean> {
  return stat(path).then(
    (found) => found.isFile(),
    () => false
  );
}

/**
 * The linking state a copy carries: where the concept graph is, the schema growth counters, what
 * still waits to be linked and the re-link bookkeeping (so nothing is re-linked twice). Never a run,
 * a rebuild request, a session an interrupted full run left, a pause, an error, workers or tokens:
 * the importing server starts from the last completed concept graph and never by extracting it again.
 */
export function reducedState(state: KnowledgeLinkingStateRecord, session: string | null): KnowledgeLinkingStateRecord {
  const reduced = emptyKnowledgeLinkingState();
  reduced.session = session;
  reduced.pendingEntryIds = [...state.pendingEntryIds];
  reduced.pendingSince = state.pendingSince;
  if (session !== null) {
    reduced.schema = { entriesAtChange: state.schema.entriesAtChange, changedSince: state.schema.changedSince };
    reduced.relink = {
      done: state.relink.done,
      gapQueue: [...state.relink.gapQueue],
      gapPairs: { ...state.relink.gapPairs },
      prepared: [...state.relink.prepared],
      attempts: Object.fromEntries(
        Object.entries(state.relink.attempts).map(([id, attempt]) => [id, { version: attempt.version, contentHash: attempt.contentHash, failures: attempt.failures }])
      )
    };
  }
  return reduced;
}

// ---------------------------------------------------------------------------
// Export
// ---------------------------------------------------------------------------

export interface WriteGraphFileOptions {
  /** The zip to create (it must not exist). */
  path: string;
  appdir: string;
  graphDir: string;
  graph: { name: string; description: string; subject: string; prompts: KnowledgeGraphPrompts; lineageId?: string; sourceLineageId?: string };
  /** The concepts the graph shows now (the marker's count, for the import's notice). */
  concepts: number;
  /** The installed myKG's version, when one is installed. */
  mykgVersion: string | null;
  /** Runs its task while nothing writes the graph's entries or collections (`KnowledgeStore.exclusive`). */
  exclusive<T>(task: () => Promise<T>): Promise<T>;
  /** The most the file may weigh: what an import accepts. */
  maxBytes: number;
  now: Date;
}

/**
 * Writes the graph's file. The caller holds linking runs off the graph for as long as this takes;
 * a run that is recorded all the same (a resumable one of a stopped linking module) is refused here.
 */
export async function writeGraphFile(options: WriteGraphFileOptions): Promise<{ bytes: number; entries: number; collections: number }> {
  const { appdir, graphDir } = options;
  const state = await readState(knowledgeStatePath(appdir, graphDir));
  if (state.currentRun !== null) {
    throw new KnowledgeError("KNOWLEDGE_BUSY", "This graph is being linked. Export it once linking has finished.");
  }
  const session = await completedSession(knowledgeMykgDir(appdir, graphDir), state.session);
  const zip = await ZipFileWriter.create(options.path, { maxBytes: options.maxBytes, when: options.now });
  try {
    // Entries and collections in one turn of the store's chain: a save, edit or delete is fully in or fully out.
    const counts = await options.exclusive(async () => {
      const dir = knowledgeEntriesDir(appdir, graphDir);
      const names = (await readdir(dir).catch(() => [] as string[])).sort().filter((name) => isKnowledgeEntryId(name.endsWith(".md") ? name.slice(0, -3) : ""));
      // Read several at a time (one turn of the event loop each would take long on a busy daemon), packed at once.
      const items: ZipItem[] = [];
      for (let start = 0; start < names.length; start += ENTRY_READ_BATCH) {
        const texts = await Promise.all(names.slice(start, start + ENTRY_READ_BATCH).map((name) => readTextOrNull(join(dir, name))));
        texts.forEach((text, i) => {
          const name = names[start + i]!;
          if (text === null) return;
          try {
            items.push({ name: `${ENTRIES_DIR}/${name}`, data: Buffer.from(portableEntry(text, name.slice(0, -3)), "utf8") });
          } catch {
            // A file this build cannot read is not the store's entry either (it lists none for it).
          }
        });
      }
      await zip.addMany(items);
      const entries = items.length;
      let collections = 0;
      const collectionsText = await readTextOrNull(knowledgeCollectionsPath(appdir, graphDir));
      if (collectionsText !== null) {
        collections = parseKnowledgeCollectionsConfig(JSON.parse(collectionsText)).collections.length;
        await zip.add(COLLECTIONS_FILE, Buffer.from(collectionsText, "utf8"));
      }
      return { entries, collections };
    });
    await zip.add(STATE_FILE, Buffer.from(serializeKnowledgeLinkingState(reducedState(state, session)), "utf8"));
    for (const file of DERIVED_FILES) {
      const data = await readFile(file.path(appdir, graphDir)).catch((error: NodeJS.ErrnoException) => {
        if (error.code === "ENOENT") return null;
        throw error;
      });
      if (data !== null) await zip.add(file.name, data);
    }
    if (session !== null) {
      const root = mykgSessionPaths(knowledgeMykgDir(appdir, graphDir), session).root;
      // Not the daemon's copy of the good graph: `output/` is that graph here (no run is going on).
      await zip.addMany(
        await listTree(
          root,
          `${MYKG_DIR}/${MYKG_SESSIONS_DIR}/${session}`,
          (rel) => rel !== SESSION_LOG_FILE && !rel.startsWith(`${GOOD_GRAPH_DIR}/`) && !SESSION_PATH_FILES.some((name) => rel === `intermediate/${name}`)
        )
      );
    }
    const marker: KnowledgeGraphExportMarker = {
      format: KNOWLEDGE_GRAPH_EXPORT_FORMAT,
      version: KNOWLEDGE_GRAPH_EXPORT_VERSION,
      exportedAt: options.now.toISOString(),
      graph: {
        name: options.graph.name,
        description: options.graph.description,
        subject: options.graph.subject,
        prompts: options.graph.prompts,
        ...(options.graph.lineageId ? { lineageId: options.graph.lineageId } : {}),
        ...(options.graph.sourceLineageId ? { sourceLineageId: options.graph.sourceLineageId } : {})
      },
      counts: { entries: counts.entries, collections: counts.collections, concepts: session === null ? 0 : options.concepts },
      mykg: { version: session === null ? null : options.mykgVersion, session }
    };
    await zip.add(KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE, Buffer.from(`${JSON.stringify(marker, null, 2)}\n`, "utf8"));
    const bytes = await zip.finish();
    return { bytes, ...counts };
  } catch (error) {
    await zip.abort();
    await rm(options.path, { force: true }).catch(() => undefined);
    if (error instanceof ZipTooLargeError) {
      throw new KnowledgeError("KNOWLEDGE_TOO_LARGE", `This graph's file would be larger than ${Math.floor(options.maxBytes / (1024 * 1024))} MB, the most an import accepts.`);
    }
    throw error;
  }
}

/** The state on disk; a missing one is the empty state, a newer Orquester's or an unreadable one refuses the export. */
async function readState(path: string): Promise<KnowledgeLinkingStateRecord> {
  const text = await readTextOrNull(path);
  if (text === null) return emptyKnowledgeLinkingState();
  let read: ReturnType<typeof readKnowledgeLinkingState>;
  try {
    read = readKnowledgeLinkingState(JSON.parse(text));
  } catch {
    throw new KnowledgeError("KNOWLEDGE_INVALID", "This graph's linking state does not read, so it cannot be exported.");
  }
  if (read.kind === "newer") {
    throw new KnowledgeError("KNOWLEDGE_INVALID", "This graph's linking state was written by a newer Orquester. Update Orquester to export it.");
  }
  return read.state;
}

/** The session the state names when it holds a completed concept graph (its nodes and edges), else null. */
async function completedSession(mykgDir: string, session: string | null): Promise<string | null> {
  if (session === null || !isMykgSessionName(session)) return null;
  const paths = mykgSessionPaths(mykgDir, session);
  return (await isFile(paths.nodes)) && (await isFile(paths.edges)) ? session : null;
}

/**
 * The entry file without the chat that saved it: `savedFrom` keeps `by` only. An import also names
 * its collections by their new ids (`collectionIds`) and may set the link state it found
 * ({@link importedLinkState}).
 */
function portableEntry(text: string, id: string, change: { collectionIds?: ReadonlyMap<string, string>; linkState?: KnowledgeLinkState } = {}): string {
  const parsed = parseEntryFile(text, id);
  const stored = parsed.extra.savedFrom;
  const extra = { ...parsed.extra };
  // A `by` a newer build wrote is kept as written; nothing else of the stored mapping is.
  if (isRecord(stored) && typeof stored.by === "string") extra.savedFrom = { by: stored.by };
  else delete extra.savedFrom;
  const ids = change.collectionIds;
  return serializeEntryFile(
    {
      ...parsed.meta,
      savedFrom: { by: parsed.meta.savedFrom.by },
      // A collection the file does not hold keeps the id it had: it names nothing here either.
      ...(ids ? { collections: parsed.meta.collections.map((collection) => ids.get(collection) ?? collection) } : {}),
      ...(change.linkState ? { linkState: change.linkState } : {})
    },
    extra,
    parsed.body
  );
}

/** The regular files under `root` that `keep` takes, as zip items named `<prefix>/<path>`, sorted (no temp files, no symlinks). */
async function listTree(root: string, prefix: string, keep: (rel: string) => boolean): Promise<ZipItem[]> {
  const items: ZipItem[] = [];
  const visit = async (dir: string, rel: string): Promise<void> => {
    for (const entry of (await readdir(dir, { withFileTypes: true })).sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0))) {
      const childRel = rel === "" ? entry.name : `${rel}/${entry.name}`;
      const path = join(dir, entry.name);
      if (entry.isDirectory()) await visit(path, childRel);
      else if (entry.isFile() && !isTempName(entry.name) && keep(childRel)) items.push({ name: `${prefix}/${childRel}`, path });
    }
  };
  await visit(root, "");
  return items;
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

/** The most a marker may weigh for {@link peekGraphFile} (an export writes well under 2 KB). */
const PEEK_MARKER_MAX_BYTES = 64 * 1024;

/**
 * What a graph file says of itself before it is unpacked: the exporting graph's lineage id (null for
 * a file from before updates) and its entry ids, from the zip's central directory and its marker
 * alone — nothing is written to disk. Null for anything that is not a graph file this build reads
 * (not a zip, no marker, a name `extractZip` would refuse, too many entries, an encrypted or
 * oversized marker): the unpack then refuses it with the proper reason.
 */
export async function peekGraphFile(file: string): Promise<{ lineageId: string | null; sourceLineageId: string | null; entryIds: string[] } | null> {
  let zip: yauzl.ZipFile;
  try {
    zip = await yauzl.openPromise(file, { lazyEntries: true, autoClose: false, decodeStrings: true, validateEntrySizes: true, strictFileNames: false });
  } catch {
    return null;
  }
  try {
    if (zip.entryCount > GRAPH_FILE_LIMITS.maxEntries) return null;
    const entryIds: string[] = [];
    let markerText: string | null = null;
    for await (const entry of zip.eachEntry()) {
      const name = entry.fileName;
      // `extractZip`'s rules: no NUL or backslash, nothing absolute, no `.` or `..` segment.
      if (name.includes("\0") || name.includes("\\") || name.startsWith("/") || /^[A-Za-z]:/.test(name)) return null;
      const segments = name.split("/").filter((segment) => segment.length > 0);
      if (segments.some((segment) => segment === ".." || segment === ".")) return null;
      if (segments.length === 0 || segments[0] === "__MACOSX" || name.endsWith("/")) continue;
      if (segments.length === 2 && segments[0] === ENTRIES_DIR && segments[1]!.endsWith(".md")) {
        const id = segments[1]!.slice(0, -3);
        if (isKnowledgeEntryId(id)) entryIds.push(id);
        continue;
      }
      if (segments.length !== 1 || segments[0] !== KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE) continue;
      if (markerText !== null || entry.isEncrypted() || entry.uncompressedSize > PEEK_MARKER_MAX_BYTES) return null;
      const chunks: Buffer[] = [];
      let bytes = 0;
      for await (const chunk of await zip.openReadStreamPromise(entry)) {
        bytes += (chunk as Buffer).length;
        if (bytes > PEEK_MARKER_MAX_BYTES) return null;
        chunks.push(chunk as Buffer);
      }
      markerText = Buffer.concat(chunks).toString("utf8");
    }
    if (markerText === null) return null;
    const read = readKnowledgeGraphExportMarker(JSON.parse(markerText));
    if (read.kind !== "marker") return null;
    return { lineageId: read.marker.graph.lineageId ?? null, sourceLineageId: read.marker.graph.sourceLineageId ?? null, entryIds: entryIds.sort() };
  } catch {
    return null;
  } finally {
    zip.close();
  }
}

export interface UnpackedGraphFile {
  /** What the new graph's record takes from the file (already within this build's limits). */
  graph: { name: string; description: string; subject: string; prompts: KnowledgeGraphPrompts };
  /** Every entry id the graph holds: they must be free on this server. (Its collections have new ids.) */
  entryIds: string[];
  counts: { entries: number; collections: number; concepts: number };
  /** The exporting graph's lineage id; null for a file exported before updates. */
  lineageId: string | null;
  /** The lineage id of the exporting graph's own source, when it was a copy; null otherwise. */
  sourceLineageId: string | null;
  /** When the file was exported (ISO); null when it does not say. */
  exportedAt: string | null;
  /** Every collection the file had: its id in the file, its id now (in the unpacked directory), its name. */
  collections: { sourceId: string; id: string; name: string }[];
}

export interface UnpackGraphFileOptions {
  file: string;
  /** Where to unpack: it must not exist. */
  dir: string;
  now: Date;
  /** Whether an id is in use on this server (a collection's new id is minted until it is not). */
  idTaken?(id: string): boolean;
  /**
   * The id a collection of the file takes, when it is to keep one this server already has (an
   * update keeps a copy's collection ids); undefined: a new id is minted.
   */
  collectionIdFor?(source: { id: string; name: string }): string | undefined;
  logger?: KnowledgeLogger;
}

/**
 * Unpacks a graph file into `dir` and leaves it as a graph directory ready for its record: checked,
 * without the exporting server's leftovers, its collections under new ids, its files private.
 * Throws `KNOWLEDGE_INVALID` for anything that is not a graph file this build reads, and
 * `KNOWLEDGE_ERROR` when this server could not unpack it; either way `dir` is removed.
 */
export async function unpackGraphFile(options: UnpackGraphFileOptions): Promise<UnpackedGraphFile> {
  const { dir } = options;
  await mkdir(dir, { recursive: false, mode: 0o700 });
  try {
    await extract(options);
    for (const name of await readdir(dir)) {
      if (!TOP_LEVEL.has(name)) refuse(`it holds "${name.slice(0, 80)}", which is not part of a graph file.`);
    }
    const marker = await readMarker(dir);
    const entries = await checkEntries(join(dir, ENTRIES_DIR));
    const renamed = await renameCollections(join(dir, COLLECTIONS_FILE), options.idTaken ?? (() => false), options.collectionIdFor);
    const collectionIds = new Map(renamed.map((collection) => [collection.sourceId, collection.id]));
    for (const file of DERIVED_FILES) await checkJson(join(dir, file.name), file.name);
    const state = await checkState(join(dir, STATE_FILE));
    const session = await checkConceptGraph(join(dir, MYKG_DIR), state.session);
    const reduced = reducedState(state, session);
    const listed = new Set(reduced.pendingEntryIds);
    const held = session === null ? null : await conceptGraphEntries(mykgSessionPaths(join(dir, MYKG_DIR), session));
    const pending: string[] = [];
    for (let start = 0; start < entries.length; start += ENTRY_READ_BATCH) {
      // Several at a time: one by one, each takes turns of a busy daemon's event loop.
      await Promise.all(
        entries.slice(start, start + ENTRY_READ_BATCH).map(async (entry) => {
          const linkState = importedLinkState(entry, listed.has(entry.id), held);
          // Without a concept graph every entry is still to be linked.
          if (session === null || linkState === "pending") pending.push(entry.id);
          const path = join(dir, ENTRIES_DIR, `${entry.id}.md`);
          await writeFile(path, portableEntry(await readFile(path, "utf8"), entry.id, { collectionIds, linkState }), { mode: 0o600 });
        })
      );
    }
    // In the entries' order, as written one by one before.
    const order = new Map(entries.map((entry, i) => [entry.id, i]));
    pending.sort((a, b) => order.get(a)! - order.get(b)!);
    reduced.pendingEntryIds = pending;
    reduced.pendingSince = pending.length > 0 ? (reduced.pendingSince ?? options.now.toISOString()) : null;
    await writeFile(join(dir, STATE_FILE), serializeKnowledgeLinkingState(reduced), { mode: 0o600 });
    await rm(join(dir, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE), { force: true });
    await inWorker({ kind: "private", root: dir });
    return {
      graph: graphOf(marker),
      entryIds: entries.map((entry) => entry.id),
      counts: { entries: entries.length, collections: collectionIds.size, concepts: session === null ? 0 : marker.counts.concepts },
      lineageId: marker.graph.lineageId ?? null,
      sourceLineageId: marker.graph.sourceLineageId ?? null,
      exportedAt: marker.exportedAt === "" ? null : marker.exportedAt,
      collections: renamed
    };
  } catch (error) {
    await rm(dir, { recursive: true, force: true }).catch(() => undefined);
    throw error;
  }
}

/**
 * Extracts the zip. A refusal of the zip itself is the import's refusal; a failure of this server
 * (no space, no permission) is said as that, never as a bad file and never with a path.
 */
async function extract(options: UnpackGraphFileOptions): Promise<void> {
  try {
    await inWorker({ kind: "extract", file: options.file, dir: options.dir, limits: GRAPH_FILE_LIMITS });
  } catch (error) {
    if (!(error instanceof AgentProfileError)) throw error;
    // `extractZip` wraps whatever stopped it: `… could not be extracted (<the error's message>)`.
    const inner = /could not be extracted \((.*)\)\.?$/s.exec(error.message)?.[1];
    if (inner === undefined) {
      if (/not a readable zip file/.test(error.message)) refuse("it is not a readable zip file.");
      refuse(error.message.replace(/^The zip file was refused: /, ""));
    }
    const code = /^([A-Z][A-Z0-9]{2,}): /.exec(inner)?.[1];
    if (code === undefined) refuse("it is damaged: it could not be unpacked.");
    options.logger?.error(`knowledge: a graph file could not be unpacked (${inner})`);
    throw new KnowledgeError(
      "KNOWLEDGE_ERROR",
      code === "ENOSPC" || code === "EDQUOT" ? "This server has no space left to unpack the graph file." : "This server could not unpack the graph file. See the daemon log."
    );
  }
}

/**
 * The link state an imported entry starts with (see the header). `listed`: the file's state says
 * it waits. `held`: the entries the concept graph holds and those myKG gave up on; null when there
 * is no concept graph, or its record of them does not read (the entry then keeps its state).
 */
function importedLinkState(entry: { id: string; linkState: KnowledgeLinkState }, listed: boolean, held: { linked: ReadonlySet<string>; failed: ReadonlySet<string> } | null): KnowledgeLinkState {
  if (listed || entry.linkState === "pending") return "pending";
  if (entry.linkState !== "failed" || held === null) return entry.linkState;
  if (held.failed.has(entry.id)) return "failed";
  return held.linked.has(entry.id) ? "linked" : "pending";
}

/** The entries the concept graph was last built from (the last good run's manifest) and those myKG gave up on; null when no manifest reads. */
async function conceptGraphEntries(paths: MykgSessionPaths): Promise<{ linked: Set<string>; failed: Set<string> } | null> {
  for (const path of [join(paths.root, COMMITTED_MANIFEST_FILE), join(paths.intermediate, MYKG_MANIFEST_FILE)]) {
    let manifest: unknown;
    try {
      manifest = JSON.parse(await readFile(path, "utf8"));
    } catch {
      continue;
    }
    if (!isRecord(manifest)) continue;
    const linked = new Set<string>();
    for (const key of Object.keys(manifest)) {
      const name = basename(key);
      if (name.endsWith(".md")) linked.add(name.slice(0, -3));
    }
    return { linked, failed: new Set(await readFailedEntryIds(paths.intermediate)) };
  }
  return null;
}

async function readMarker(dir: string): Promise<KnowledgeGraphExportMarker> {
  const text = await readTextOrNull(join(dir, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE)).catch(() => null);
  if (text === null) refuse("it is not a graph exported from Orquester's Knowledge tab.");
  let raw: unknown;
  try {
    raw = JSON.parse(text);
  } catch {
    refuse("it is not a graph exported from Orquester's Knowledge tab.");
  }
  const read = readKnowledgeGraphExportMarker(raw);
  if (read.kind === "newer") refuse("a newer Orquester made it. Update this Orquester, then import it again.");
  if (read.kind === "foreign") refuse("it is not a graph exported from Orquester's Knowledge tab.");
  return read.marker;
}

function oneLine(text: string): string {
  return text.replace(/\s+/g, " ").trim();
}

/** The record fields, cut to this build's limits (the registry numbers a name that is taken). */
function graphOf(marker: KnowledgeGraphExportMarker): UnpackedGraphFile["graph"] {
  let name = oneLine(marker.graph.name).slice(0, KNOWLEDGE_GRAPH_NAME_MAX).trim();
  if (name.length === 0 || KNOWLEDGE_GRAPH_ID_PATTERN.test(name)) name = "Imported graph";
  const prompts: KnowledgeGraphPrompts = marker.graph.prompts === KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS ? "original" : "neutral";
  return {
    name,
    description: oneLine(marker.graph.description).slice(0, KNOWLEDGE_GRAPH_DESCRIPTION_MAX).trim(),
    // The original prompts take no subject.
    subject: prompts === "original" ? "" : marker.graph.subject.replace(/\r\n?/g, "\n").trim().slice(0, KNOWLEDGE_GRAPH_SUBJECT_MAX).trim(),
    prompts
  };
}

/** Every file among the entries is an entry that reads; answers each one's id and link state. */
async function checkEntries(dir: string): Promise<{ id: string; linkState: KnowledgeLinkState }[]> {
  const names = await readdir(dir).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return [] as string[];
    if (error.code === "ENOTDIR") refuse(`"${ENTRIES_DIR}" is not a folder.`);
    throw error;
  });
  const entries: { id: string; linkState: KnowledgeLinkState }[] = [];
  for (const name of names.sort()) {
    const id = name.endsWith(".md") ? name.slice(0, -3) : "";
    if (!isKnowledgeEntryId(id) || !(await isFile(join(dir, name)))) refuse(`"${ENTRIES_DIR}/${name.slice(0, 80)}" is not an entry.`);
    try {
      entries.push({ id, linkState: parseEntryFile(await readFile(join(dir, name), "utf8"), id).meta.linkState });
    } catch (error) {
      refuse(`the entry ${id} does not read (${(error as Error).message}).`);
    }
  }
  return entries;
}

/**
 * The collections file is rewritten with a new id for every collection (see the header); answers
 * old id → new id. Records this build cannot read are kept as they are: they name no collection here.
 */
async function renameCollections(
  path: string,
  idTaken: (id: string) => boolean,
  idFor?: (source: { id: string; name: string }) => string | undefined
): Promise<{ sourceId: string; id: string; name: string }[]> {
  const ids = new Map<string, string>();
  const raw = await checkJson(path, COLLECTIONS_FILE);
  if (raw === undefined) return [];
  let file: ReturnType<typeof parseKnowledgeCollectionsConfig>;
  try {
    file = parseKnowledgeCollectionsConfig(raw);
  } catch (error) {
    refuse(`${COLLECTIONS_FILE} does not read (${(error as Error).message}).`);
  }
  const minted = new Set<string>();
  // Ids the copy keeps first, so a minted one never takes one of them.
  for (const collection of file.collections) {
    const kept = idFor?.({ id: collection.id, name: collection.name });
    if (kept !== undefined && /^kc_[a-z0-9]{10}$/.test(kept) && !minted.has(kept)) {
      minted.add(kept);
      ids.set(collection.id, kept);
    }
  }
  const collections = file.collections.map((collection) => {
    let id = ids.get(collection.id);
    if (id === undefined) {
      id = newKnowledgeCollectionId();
      while (minted.has(id) || idTaken(id)) id = newKnowledgeCollectionId();
      minted.add(id);
      ids.set(collection.id, id);
    }
    return { ...collection, id };
  });
  await writeFile(path, `${JSON.stringify(serializeKnowledgeCollectionsFile({ ...file, collections }), null, 2)}\n`, { mode: 0o600 });
  return file.collections.map((collection) => ({ sourceId: collection.id, id: ids.get(collection.id)!, name: collection.name }));
}

/** The file's JSON value; undefined when the file is not there. */
async function checkJson(path: string, name: string): Promise<unknown> {
  let text: string;
  try {
    text = await readFile(path, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return undefined;
    refuse(`"${name}" is not a file.`);
  }
  try {
    return JSON.parse(text) as unknown;
  } catch {
    refuse(`${name} does not read.`);
  }
}

async function checkState(path: string): Promise<KnowledgeLinkingStateRecord> {
  const raw = await checkJson(path, STATE_FILE);
  if (raw === undefined) return emptyKnowledgeLinkingState();
  let read: ReturnType<typeof readKnowledgeLinkingState>;
  try {
    read = readKnowledgeLinkingState(raw);
  } catch {
    refuse(`${STATE_FILE} does not read.`);
  }
  if (read.kind === "newer") refuse("a newer Orquester made it. Update this Orquester, then import it again.");
  return read.state;
}

/**
 * The concept graph is exactly the session the state names, with its nodes and edges, and nothing
 * else under `mykg/`; without a session there is no `mykg/` at all. What would tie it to the
 * exporting server is removed. Answers the session.
 */
async function checkConceptGraph(mykgDir: string, session: string | null): Promise<string | null> {
  const names = await readdir(mykgDir).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return null;
    if (error.code === "ENOTDIR") refuse(`"${MYKG_DIR}" is not a folder.`);
    throw error;
  });
  if (session === null) {
    if (names !== null) refuse("it holds a concept graph its linking state does not name.");
    return null;
  }
  if (!isMykgSessionName(session)) refuse("its linking state names a concept graph this Orquester cannot read.");
  if (names === null) refuse("its concept graph is missing.");
  if (names.some((name) => name !== MYKG_SESSIONS_DIR)) refuse(`"${MYKG_DIR}" holds more than the concept graph.`);
  const sessions = await readdir(join(mykgDir, MYKG_SESSIONS_DIR)).catch(() => [] as string[]);
  if (sessions.length !== 1 || sessions[0] !== session) refuse("it holds a concept graph its linking state does not name.");
  const paths = mykgSessionPaths(mykgDir, session);
  if (!(await isFile(paths.nodes)) || !(await isFile(paths.edges))) refuse("its concept graph is incomplete (no nodes or no edges).");
  for (const name of SESSION_PATH_FILES) await rm(join(paths.intermediate, name), { recursive: true, force: true });
  await rm(join(paths.root, SESSION_LOG_FILE), { recursive: true, force: true });
  return session;
}

/**
 * Runs one unpack job in a worker thread (`unpack-worker.ts`), off the event loop; its error comes
 * back as thrown (an `AgentProfileError` with its status and code, an errno error with its code).
 */
function inWorker(job: UnpackJob): Promise<void> {
  return new Promise((resolve, reject) => {
    const worker = startTsWorker(new URL("./unpack-worker.ts", import.meta.url));
    let settled = false;
    const done = (fn: () => void): void => {
      if (settled) return;
      settled = true;
      fn();
      void worker.terminate();
    };
    worker.once("message", (reply: UnpackReply) =>
      done(() => {
        if (reply.ok) return resolve();
        if (reply.profile) return reject(new AgentProfileError(reply.profile.status, reply.profile.code, reply.message));
        reject(Object.assign(new Error(reply.message), reply.errno ? { code: reply.errno } : {}));
      })
    );
    worker.once("error", (error) => done(() => reject(error)));
    worker.once("exit", (code) => done(() => reject(new Error(`The unpack worker stopped (exit ${code}).`))));
    worker.postMessage(job);
  });
}
