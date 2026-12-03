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
 * ## Reading one back — strictly
 * The zip is extracted with the importer's rules (`agent-profile/import/zip.ts`: no absolute paths,
 * `..`, symlinks or encrypted entries; counted sizes). Then anything unexpected refuses the WHOLE
 * file (`KNOWLEDGE_INVALID`): a top-level entry not listed above, a missing or foreign marker, a
 * later format version, an entry file that does not read, a collections, state or derived file that
 * does not parse, a state from a newer Orquester, a concept graph other than the session the state
 * names, or one without its nodes and edges.
 */

import { chmod, lstat, mkdir, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { KNOWLEDGE_GRAPH_DESCRIPTION_MAX, KNOWLEDGE_GRAPH_NAME_MAX, KNOWLEDGE_GRAPH_SUBJECT_MAX, type KnowledgeGraphPrompts } from "@orquester/api";
import {
  KNOWLEDGE_COLLECTION_ID_PATTERN,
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
  serializeKnowledgeLinkingState,
  type KnowledgeGraphExportMarker,
  type KnowledgeLinkingStateRecord
} from "@orquester/config";

import { AgentProfileError } from "../../agent-profile/errors.ts";
import { extractZip } from "../../agent-profile/import/zip.ts";
import { MYKG_SESSIONS_DIR, isMykgSessionName, mykgSessionPaths } from "../linking/mykg-files.ts";
import { parseEntryFile, serializeEntryFile } from "../store/entry-file.ts";
import { KnowledgeError } from "../store/errors.ts";
import { isTempName, readTextOrNull } from "../store/fs.ts";
import { ZipFileWriter, ZipTooLargeError } from "./zip-writer.ts";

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
  graph: { name: string; description: string; subject: string; prompts: KnowledgeGraphPrompts };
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
      let entries = 0;
      const dir = knowledgeEntriesDir(appdir, graphDir);
      for (const name of (await readdir(dir).catch(() => [] as string[])).sort()) {
        const id = name.endsWith(".md") ? name.slice(0, -3) : "";
        if (!isKnowledgeEntryId(id)) continue;
        const text = await readTextOrNull(join(dir, name));
        if (text === null) continue;
        let portable: string;
        try {
          portable = portableEntry(text, id);
        } catch {
          // A file this build cannot read is not the store's entry either (it lists none for it).
          continue;
        }
        await zip.add(`${ENTRIES_DIR}/${name}`, Buffer.from(portable, "utf8"));
        entries += 1;
      }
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
      await addTree(zip, root, `${MYKG_DIR}/${MYKG_SESSIONS_DIR}/${session}`, (rel) => rel !== SESSION_LOG_FILE && !SESSION_PATH_FILES.some((name) => rel === `intermediate/${name}`));
    }
    const marker: KnowledgeGraphExportMarker = {
      format: KNOWLEDGE_GRAPH_EXPORT_FORMAT,
      version: KNOWLEDGE_GRAPH_EXPORT_VERSION,
      exportedAt: options.now.toISOString(),
      graph: { name: options.graph.name, description: options.graph.description, subject: options.graph.subject, prompts: options.graph.prompts },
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

/** The entry file without the chat that saved it: `savedFrom` keeps `by` only. */
function portableEntry(text: string, id: string): string {
  const parsed = parseEntryFile(text, id);
  const stored = parsed.extra.savedFrom;
  const extra = { ...parsed.extra };
  // A `by` a newer build wrote is kept as written; nothing else of the stored mapping is.
  if (isRecord(stored) && typeof stored.by === "string") extra.savedFrom = { by: stored.by };
  else delete extra.savedFrom;
  return serializeEntryFile({ ...parsed.meta, savedFrom: { by: parsed.meta.savedFrom.by } }, extra, parsed.body);
}

/** Every regular file under `root` (never a symlink, never a temp file), as `prefix/<relative path>`. */
async function addTree(zip: ZipFileWriter, root: string, prefix: string, keep: (rel: string) => boolean): Promise<void> {
  const visit = async (dir: string, rel: string): Promise<void> => {
    for (const name of (await readdir(dir)).sort()) {
      const path = join(dir, name);
      const childRel = rel === "" ? name : `${rel}/${name}`;
      const found = await lstat(path);
      if (found.isDirectory()) {
        await visit(path, childRel);
      } else if (found.isFile() && !isTempName(name) && keep(childRel)) {
        await zip.add(`${prefix}/${childRel}`, await readFile(path));
      }
    }
  };
  await visit(root, "");
}

// ---------------------------------------------------------------------------
// Import
// ---------------------------------------------------------------------------

export interface UnpackedGraphFile {
  /** What the new graph's record takes from the file (already within this build's limits). */
  graph: { name: string; description: string; subject: string; prompts: KnowledgeGraphPrompts };
  /** Every entry id and collection id the graph holds: they must be free on this server. */
  ids: string[];
  counts: { entries: number; collections: number; concepts: number };
}

/**
 * Unpacks a graph file into `dir` (which must not exist) and leaves it as a graph directory ready
 * for its record: checked, without the exporting server's leftovers, its files private. Throws
 * `KNOWLEDGE_INVALID` (and removes `dir`) for anything that is not a graph file this build reads.
 */
export async function unpackGraphFile(options: { file: string; dir: string; now: Date }): Promise<UnpackedGraphFile> {
  const { dir } = options;
  await mkdir(dir, { recursive: false, mode: 0o700 });
  try {
    try {
      await extractZip(options.file, dir, GRAPH_FILE_LIMITS);
    } catch (error) {
      if (error instanceof AgentProfileError) refuse(error.message.replace(/^The (zip file|upload) /, "it ").replace(/^it was refused: /, ""));
      throw error;
    }
    for (const name of await readdir(dir)) {
      if (!TOP_LEVEL.has(name)) refuse(`it holds "${name.slice(0, 80)}", which is not part of a graph file.`);
    }
    const marker = await readMarker(dir);
    const entryIds = await checkEntries(join(dir, ENTRIES_DIR));
    const collectionIds = await checkCollections(join(dir, COLLECTIONS_FILE));
    for (const file of DERIVED_FILES) await checkJson(join(dir, file.name), file.name);
    const state = await checkState(join(dir, STATE_FILE));
    const session = await checkConceptGraph(join(dir, MYKG_DIR), state.session);
    const reduced = reducedState(state, session);
    const known = new Set(entryIds);
    // Without a concept graph every entry is still to be linked; with one, what the file says waits.
    reduced.pendingEntryIds = session === null ? [...entryIds] : reduced.pendingEntryIds.filter((id) => known.has(id));
    reduced.pendingSince = reduced.pendingEntryIds.length > 0 ? (reduced.pendingSince ?? options.now.toISOString()) : null;
    await writeFile(join(dir, STATE_FILE), serializeKnowledgeLinkingState(reduced), { mode: 0o600 });
    await rm(join(dir, KNOWLEDGE_GRAPH_EXPORT_MARKER_FILE), { force: true });
    await makePrivate(dir);
    return {
      graph: graphOf(marker),
      ids: [...entryIds, ...collectionIds],
      counts: { entries: entryIds.length, collections: collectionIds.length, concepts: session === null ? 0 : marker.counts.concepts }
    };
  } catch (error) {
    await rm(dir, { recursive: true, force: true }).catch(() => undefined);
    throw error;
  }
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

/** Every entry file reads and is written back without the chat that saved it; answers the ids. */
async function checkEntries(dir: string): Promise<string[]> {
  const names = await readdir(dir).catch((error: NodeJS.ErrnoException) => {
    if (error.code === "ENOENT") return [] as string[];
    if (error.code === "ENOTDIR") refuse(`"${ENTRIES_DIR}" is not a folder.`);
    throw error;
  });
  const ids: string[] = [];
  for (const name of names.sort()) {
    const id = name.endsWith(".md") ? name.slice(0, -3) : "";
    if (!isKnowledgeEntryId(id) || !(await isFile(join(dir, name)))) refuse(`"${ENTRIES_DIR}/${name.slice(0, 80)}" is not an entry.`);
    let portable: string;
    try {
      portable = portableEntry(await readFile(join(dir, name), "utf8"), id);
    } catch (error) {
      refuse(`the entry ${id} does not read (${(error as Error).message}).`);
    }
    await writeFile(join(dir, name), portable, { mode: 0o600 });
    ids.push(id);
  }
  return ids;
}

async function checkCollections(path: string): Promise<string[]> {
  const raw = await checkJson(path, COLLECTIONS_FILE);
  if (raw === undefined) return [];
  try {
    const ids = parseKnowledgeCollectionsConfig(raw).collections.map((collection) => collection.id);
    return ids.filter((id) => KNOWLEDGE_COLLECTION_ID_PATTERN.test(id));
  } catch (error) {
    refuse(`${COLLECTIONS_FILE} does not read (${(error as Error).message}).`);
  }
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

/** The extracted tree as a graph directory keeps its own: directories 0700, files 0600. */
async function makePrivate(root: string): Promise<void> {
  const visit = async (path: string): Promise<void> => {
    const found = await lstat(path);
    if (found.isDirectory()) {
      await chmod(path, 0o700);
      for (const name of await readdir(path)) await visit(join(path, name));
    } else if (found.isFile()) {
      await chmod(path, 0o600);
    }
  };
  await visit(root);
}
