/**
 * Knowledge Graph plugin — the graphs:
 * several independent knowledge bases side
 * by side.
 *
 * - Every graph directory describes itself: its record is `graph.json` inside it. There is no
 *   central list to lose; the graphs are the directories that hold a record or data.
 * - The **root graph** is the knowledge base from before graphs existed. Its files are the plugin
 *   directory itself and are never moved; its id is fixed ({@link KNOWLEDGE_ROOT_GRAPH_ID}).
 *   Every other graph lives in `graphs/<graphId>/` with the same layout.
 * - First start of a build with graphs (no `graphs/` directory yet): `graphs/` is created and the
 *   root record written, named "Main" and open to chats without a profile, exactly as the single
 *   knowledge base behaved.
 * - A graph whose record is missing or unreadable is still a graph, and comes back **private** (it
 *   fails closed): a directory under `graphs/` named like a graph id, named after its id; the
 *   plugin directory when it holds entries or collections, had an unreadable record, or no other
 *   graph is left. An unreadable record is copied aside before a new one replaces it. A directory with no
 *   record at all and nothing saved is no graph. {@link KnowledgeGraphRegistry.notices} says what
 *   happened.
 * - Deleting a graph is permanent. Its record is marked first (`deletedAt`), and a graph in
 *   `graphs/` is moved aside in one step (`graphs/.deleted-…`) before its files go, so a daemon
 *   that stops half-way finishes the deletion at its next start instead of bringing the graph
 *   back. What an update of it left aside goes first. Deleting the root graph removes only that
 *   graph's own files (never `runtime/` or `graphs/`), its record last.
 * - At least one graph always exists; at most {@link KNOWLEDGE_GRAPHS_MAX}.
 * - A graph made from a graph file (`transfer/graph-file.ts`) is unpacked in `graphs/.transfer-…`,
 *   which is never read as a graph, and becomes one in a single rename ({@link
 *   KnowledgeGraphRegistry.adoptImported}). What an import or export that did not finish left there
 *   is removed at the next start.
 * - A graph is linked with the prompts its record names (`prompts`), else by its place: the root
 *   graph with the original prompts, every other graph with the subject-neutral ones. An imported
 *   graph's record names them, so it keeps the set it was built with.
 * - Lineage: a graph's `lineageId` is minted the first time it is exported
 *   ({@link KnowledgeGraphRegistry.ensureLineageId}) or imported; a copy also records its source's
 *   (`sourceLineageId`) and that it came from an import.
 * - An update of a copy replaces its directory in two renames ({@link
 *   KnowledgeGraphRegistry.replaceGraphDir}): the copy's directory goes aside to
 *   `graphs/.replaced-<graphId>-<ms>`, the new one takes its place, the aside one is removed. A
 *   daemon that stopped between the renames finds the aside directory and no graph directory at its
 *   next start, and puts the copy back; one that stopped after them removes the aside directory.
 *
 * Order: the root graph first, then oldest first. The first is the default graph.
 */

import { copyFile, mkdir, readdir, rename, rm, stat } from "node:fs/promises";
import { join } from "node:path";
import {
  KNOWLEDGE_GRAPHS_MAX,
  KNOWLEDGE_GRAPH_DESCRIPTION_MAX,
  KNOWLEDGE_GRAPH_NAME_MAX,
  KNOWLEDGE_GRAPH_SUBJECT_MAX,
  type CreateKnowledgeGraphRequest,
  type KnowledgeGraphInfo,
  type KnowledgeGraphPrompts,
  type UpdateKnowledgeGraphRequest
} from "@orquester/api";
import {
  KNOWLEDGE_GRAPH_ID_PATTERN,
  KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS,
  KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS,
  KNOWLEDGE_GRAPH_TRANSFER_PREFIX,
  KNOWLEDGE_ROOT_GRAPH_ID,
  isKnowledgeGraphId,
  knowledgeGraphDir,
  knowledgeGraphPluginDir,
  knowledgeGraphRecordPath,
  knowledgeGraphsDir,
  parseKnowledgeGraphRecord,
  type KnowledgeGraphRecordConfig
} from "@orquester/config";

import { oneLine } from "./search/text.ts";
import { KnowledgeError, type KnowledgeLogger } from "./store/errors.ts";
import { readTextOrNull, writeFileAtomic } from "./store/fs.ts";
import { newKnowledgeGraphId, newKnowledgeLineageId } from "./store/ids.ts";
import { headUnits } from "./store/validate.ts";

/** The root graph's name when its record is first written. */
export const KNOWLEDGE_ROOT_GRAPH_NAME = "Main";

/**
 * A graph's own files and directories, as they sit in its directory (the plugin directory for the
 * root graph): what deleting the root graph removes. `graph.json` goes last.
 */
export const KNOWLEDGE_GRAPH_OWN_FILES: readonly string[] = [
  "entries",
  "collections.json",
  "index",
  "mykg",
  "mykg-home",
  "state.json",
  "concept-merges.json",
  "pair-checks.json",
  "pair-checks",
  "cluster-labels.json",
  "concept-summaries.json",
  "concept-families.json",
  "origin.json"
];

/** A graph directory moved aside to be deleted: never read as a graph, removed at the next start if it is still there. */
const DELETED_PREFIX = ".deleted-";
/** A copy's directory moved aside while an update swaps the new one in (see the header). */
const REPLACED_PREFIX = ".replaced-";
const REPLACED_NAME = /^\.replaced-(kg_[a-z0-9]{10})-(\d+)$/;

export interface KnowledgeGraphRegistryOptions {
  /** The appdir: paths come from the `packages/config` helpers. */
  appdir: string;
  now?: () => Date;
  logger?: KnowledgeLogger;
}

/** One graph as the registry holds it. */
export interface KnowledgeGraphEntry {
  info: KnowledgeGraphInfo;
  /** Its own directory. */
  dir: string;
  /** Its lineage id; null until it is first exported or imported. */
  lineageId: string | null;
  /** A copy: the lineage id of the graph it was imported (and last updated) from; null when unknown. */
  sourceLineageId: string | null;
  /**
   * It came from an import: its record says so, or — for an import made before lineage ids — it is
   * not the root graph and its record names its prompts (graphs made here never do).
   */
  imported: boolean;
}

/** What an update of a copy changes in its record ({@link KnowledgeGraphRegistry.replaceGraphDir}). */
export interface KnowledgeGraphReplacePatch {
  description: string;
  subject: string;
  prompts: KnowledgeGraphPrompts;
  /** The source's lineage id the file carried; null or absent: the record keeps the one it has. */
  sourceLineageId?: string | null;
}

function isNotFound(error: unknown): boolean {
  const code = (error as NodeJS.ErrnoException | null)?.code;
  return code === "ENOENT" || code === "ENOTDIR";
}

async function exists(path: string): Promise<boolean> {
  try {
    await stat(path);
    return true;
  } catch (error) {
    if (isNotFound(error)) return false;
    throw error;
  }
}

async function namesIn(dir: string): Promise<string[]> {
  try {
    return await readdir(dir);
  } catch (error) {
    if (isNotFound(error)) return [];
    throw error;
  }
}

export class KnowledgeGraphRegistry {
  private readonly appdir: string;
  private readonly now: () => Date;
  private readonly logger: KnowledgeLogger;
  /** The records as last written, by graph id (unknown keys kept for the next rewrite). */
  private readonly records = new Map<string, KnowledgeGraphRecordConfig>();
  private order: string[] = [];
  private readonly noticeList: string[] = [];
  private chain: Promise<unknown> = Promise.resolve();

  private constructor(options: KnowledgeGraphRegistryOptions) {
    this.appdir = options.appdir;
    this.now = options.now ?? (() => new Date());
    this.logger = options.logger ?? console;
  }

  /** Read every graph's record, finish deletions a stopped daemon left, and make sure one graph exists. */
  static async open(options: KnowledgeGraphRegistryOptions): Promise<KnowledgeGraphRegistry> {
    const registry = new KnowledgeGraphRegistry(options);
    await registry.load();
    return registry;
  }

  // -------------------------------------------------------------------------
  // Reads
  // -------------------------------------------------------------------------

  /** Every graph: the root graph first, then oldest first. */
  list(): KnowledgeGraphEntry[] {
    return this.order.map((id) => this.entry(id)!);
  }

  get(id: string): KnowledgeGraphEntry | null {
    return this.entry(id);
  }

  /** The graph a request that names none is answered from: the first. */
  defaultId(): string {
    return this.order[0]!;
  }

  /**
   * What loading had to repair (a record copied aside, a graph brought back private), for the
   * status — until the user next creates, changes or deletes a graph: they have dealt with it then.
   */
  notices(): readonly string[] {
    return this.noticeList;
  }

  /** A graph by id or by name (case-insensitive, trimmed); null for none. */
  find(ref: string): KnowledgeGraphEntry | null {
    const wanted = ref.trim();
    const byId = this.entry(wanted);
    if (byId) return byId;
    const lower = wanted.toLowerCase();
    const id = this.order.find((candidate) => this.records.get(candidate)!.name.toLowerCase() === lower);
    return id ? this.entry(id) : null;
  }

  private entry(id: string): KnowledgeGraphEntry | null {
    const record = this.records.get(id);
    if (!record) return null;
    const root = id === KNOWLEDGE_ROOT_GRAPH_ID;
    const prompts = promptsOf(record, root);
    return {
      info: {
        id,
        name: record.name,
        description: record.description,
        globalChats: record.globalChats,
        // The original prompts were written for their knowledge base: they take no subject.
        subject: prompts === "original" ? "" : record.subject,
        root,
        prompts,
        createdAt: record.createdAt,
        updatedAt: record.updatedAt
      },
      dir: knowledgeGraphDir(this.appdir, id),
      lineageId: record.lineageId ?? null,
      sourceLineageId: record.sourceLineageId ?? null,
      imported: record.imported === true || (!root && record.prompts !== undefined)
    };
  }

  // -------------------------------------------------------------------------
  // Writes (one at a time)
  // -------------------------------------------------------------------------

  /** A new, empty graph in `graphs/<id>/`. */
  create(request: CreateKnowledgeGraphRequest): Promise<KnowledgeGraphEntry> {
    return this.serialize(async () => {
      if (this.order.length >= KNOWLEDGE_GRAPHS_MAX) {
        throw new KnowledgeError("KNOWLEDGE_INVALID", `There are already ${KNOWLEDGE_GRAPHS_MAX} graphs, the most the plugin keeps. Delete one first.`);
      }
      const name = this.checkedName(request.name, null);
      const description = checkedDescription(request.description ?? "");
      const subject = checkedSubject(request.subject ?? "");
      let id = newKnowledgeGraphId();
      while (this.records.has(id) || (await exists(knowledgeGraphDir(this.appdir, id)))) id = newKnowledgeGraphId();
      const at = this.now().toISOString();
      const record: KnowledgeGraphRecordConfig = { version: 1, id, name, description, globalChats: request.globalChats === true, subject, createdAt: at, updatedAt: at };
      await mkdir(knowledgeGraphDir(this.appdir, id), { recursive: true, mode: 0o700 });
      await this.write(record);
      this.records.set(id, record);
      this.sort();
      this.noticeList.length = 0;
      return this.entry(id)!;
    });
  }

  /** Only the fields named change. Null for no such graph. */
  update(id: string, request: UpdateKnowledgeGraphRequest): Promise<KnowledgeGraphEntry | null> {
    return this.serialize(async () => {
      const current = this.records.get(id);
      if (!current) return null;
      const next: KnowledgeGraphRecordConfig = { ...current };
      if (request.name !== undefined) next.name = this.checkedName(request.name, id);
      if (request.description !== undefined) next.description = checkedDescription(request.description);
      if (request.subject !== undefined && promptsOf(current, id === KNOWLEDGE_ROOT_GRAPH_ID) === "neutral") next.subject = checkedSubject(request.subject);
      if (request.globalChats !== undefined) next.globalChats = request.globalChats === true;
      if (next.name === current.name && next.description === current.description && next.subject === current.subject && next.globalChats === current.globalChats) {
        return this.entry(id)!;
      }
      next.updatedAt = this.now().toISOString();
      await this.write(next);
      this.records.set(id, next);
      this.noticeList.length = 0;
      return this.entry(id)!;
    });
  }

  /**
   * A graph file unpacked in `dir` (a `graphs/.transfer-…` directory, already checked) becomes a
   * new graph: a new id, its record written into `dir`, then `dir` renamed to `graphs/<id>` in one
   * step. Always private. A name that is taken is numbered (`Main (2)`). Throws, leaving `dir` in
   * place for the caller to remove, when the plugin already keeps its most graphs. The record says
   * it was imported, gets a lineage id of its own, and names its source's (`sourceLineageId`) when
   * the file carried one.
   */
  adoptImported(
    dir: string,
    graph: { name: string; description: string; subject: string; prompts: KnowledgeGraphPrompts },
    origin: { sourceLineageId?: string | null } = {}
  ): Promise<KnowledgeGraphEntry> {
    return this.serialize(async () => {
      if (this.order.length >= KNOWLEDGE_GRAPHS_MAX) {
        throw new KnowledgeError("KNOWLEDGE_INVALID", `There are already ${KNOWLEDGE_GRAPHS_MAX} graphs, the most the plugin keeps. Delete one first.`);
      }
      const taken = new Set([...this.records.values()].map((record) => record.name.toLowerCase()));
      let id = newKnowledgeGraphId();
      while (this.records.has(id) || (await exists(knowledgeGraphDir(this.appdir, id)))) id = newKnowledgeGraphId();
      const at = this.now().toISOString();
      const record: KnowledgeGraphRecordConfig = {
        version: 1,
        id,
        name: taken.has(graph.name.toLowerCase()) ? this.freeName(graph.name, taken) : graph.name,
        description: graph.description,
        globalChats: false,
        subject: graph.subject,
        prompts: graph.prompts,
        lineageId: newKnowledgeLineageId(),
        ...(origin.sourceLineageId ? { sourceLineageId: origin.sourceLineageId } : {}),
        imported: true,
        createdAt: at,
        updatedAt: at
      };
      await writeFileAtomic(knowledgeGraphRecordPath(dir), `${JSON.stringify(record, null, 2)}\n`);
      await rename(dir, knowledgeGraphDir(this.appdir, id));
      this.records.set(id, record);
      this.sort();
      this.noticeList.length = 0;
      return this.entry(id)!;
    });
  }

  /** The graph's lineage id, minted and written first when it has none; null for no such graph. */
  ensureLineageId(id: string): Promise<string | null> {
    return this.serialize(async () => {
      const current = this.records.get(id);
      if (!current) return null;
      if (current.lineageId !== undefined) return current.lineageId;
      // Not a change the user made: `updatedAt` stays.
      const next: KnowledgeGraphRecordConfig = { ...current, lineageId: newKnowledgeLineageId() };
      await this.write(next);
      this.records.set(id, next);
      return next.lineageId!;
    });
  }

  /**
   * An update of a copy: `newDir` (a `graphs/.transfer-…` directory, built and checked) becomes the
   * graph's directory under the same id. Its record is the graph's as it is, with `patch` and a new
   * `updatedAt` (name, visibility, creation date and id unchanged), written into `newDir` first;
   * then the graph's directory is renamed aside, `newDir` renamed into its place, and the aside one
   * removed (see the header for a daemon that stops in between). Never the root graph. The caller
   * has closed the graph's modules. Null for no such graph (`newDir` is then left for the caller).
   */
  replaceGraphDir(id: string, newDir: string, patch: KnowledgeGraphReplacePatch): Promise<KnowledgeGraphEntry | null> {
    return this.serialize(async () => {
      if (id === KNOWLEDGE_ROOT_GRAPH_ID) throw new KnowledgeError("KNOWLEDGE_INVALID", "The root graph cannot be replaced.");
      const current = this.records.get(id);
      if (!current) return null;
      const next: KnowledgeGraphRecordConfig = {
        ...current,
        description: patch.description,
        subject: patch.subject,
        prompts: patch.prompts,
        lineageId: current.lineageId ?? newKnowledgeLineageId(),
        ...(patch.sourceLineageId ? { sourceLineageId: patch.sourceLineageId } : {}),
        imported: true,
        updatedAt: this.now().toISOString()
      };
      await writeFileAtomic(knowledgeGraphRecordPath(newDir), `${JSON.stringify(next, null, 2)}\n`);
      const dir = knowledgeGraphDir(this.appdir, id);
      const aside = join(knowledgeGraphsDir(this.appdir), `${REPLACED_PREFIX}${id}-${this.now().getTime()}`);
      await rename(dir, aside);
      try {
        await rename(newDir, dir);
      } catch (error) {
        // The copy goes back as it was; `newDir` is the caller's to remove.
        await rename(aside, dir);
        throw error;
      }
      this.records.set(id, next);
      this.noticeList.length = 0;
      await this.discard(aside);
      return this.entry(id)!;
    });
  }

  /**
   * Mark the graph deleted and take it out of the list; false for no such graph. The caller closes
   * the graph's modules, then calls {@link removeFiles}. Refused for the last graph.
   */
  remove(id: string): Promise<boolean> {
    return this.serialize(async () => {
      const record = this.records.get(id);
      if (!record) return false;
      if (this.order.length <= 1) throw new KnowledgeError("KNOWLEDGE_INVALID", "The last graph cannot be deleted. Create another one first.");
      await this.write({ ...record, deletedAt: this.now().toISOString() });
      this.records.delete(id);
      this.sort();
      this.noticeList.length = 0;
      return true;
    });
  }

  /** Remove a deleted graph's files (its record last). Never another graph's, never the runtime. */
  removeFiles(id: string): Promise<void> {
    return this.serialize(() => this.erase(id));
  }

  // -------------------------------------------------------------------------
  // Loading
  // -------------------------------------------------------------------------

  private async load(): Promise<void> {
    const pluginDir = knowledgeGraphPluginDir(this.appdir);
    const graphsDir = knowledgeGraphsDir(this.appdir);
    // No `graphs/` yet: this is the first start of a build with graphs (or a fresh install).
    const firstStart = !(await exists(graphsDir));
    // What a deletion that did not finish moved aside, and what an import or export that did not finish left.
    for (const name of await namesIn(graphsDir)) {
      if (name.startsWith(DELETED_PREFIX) || name.startsWith(KNOWLEDGE_GRAPH_TRANSFER_PREFIX)) await this.discard(join(graphsDir, name));
    }
    await this.finishReplacements(graphsDir);

    const root = await this.readRecord(pluginDir, KNOWLEDGE_ROOT_GRAPH_ID);
    if (root.kind === "deleted") {
      await this.erase(KNOWLEDGE_ROOT_GRAPH_ID);
    } else if (root.kind === "record") {
      this.records.set(KNOWLEDGE_ROOT_GRAPH_ID, root.record);
    } else if (root.kind === "none" && firstStart) {
      // The knowledge base as it always was: one graph, open to chats without a profile.
      await this.adopt(KNOWLEDGE_ROOT_GRAPH_ID, KNOWLEDGE_ROOT_GRAPH_NAME, true);
    } else if (root.kind === "unreadable" || (await this.holdsData(pluginDir))) {
      await this.adoptLostRoot();
    }
    // Only now, with the root record written: a daemon that stops before this line starts over as a
    // first start, and never takes the knowledge base for one whose record was lost.
    await mkdir(graphsDir, { recursive: true, mode: 0o700 });

    for (const name of (await namesIn(graphsDir)).sort()) {
      if (!isKnowledgeGraphId(name) || name === KNOWLEDGE_ROOT_GRAPH_ID) continue;
      const dir = join(graphsDir, name);
      if (!(await stat(dir).then((s) => s.isDirectory(), () => false))) continue;
      const read = await this.readRecord(dir, name);
      if (read.kind === "deleted") {
        await this.erase(name);
        continue;
      }
      if (read.kind === "record") {
        this.records.set(name, read.record);
        continue;
      }
      // No record and nothing saved in it: what a creation or a deletion that did not finish left.
      if (read.kind === "none" && !(await this.holdsData(dir))) {
        await rm(dir, { recursive: true, force: true });
        continue;
      }
      await this.adopt(name, name, false);
      this.notice(`The record of the graph in graphs/${name} was missing or unreadable: it is back as a private graph named "${this.records.get(name)!.name}".`);
    }

    // Two records with one name (a hand edit, a restored directory): the later ones are renamed.
    const names = new Set<string>();
    this.sort();
    for (const id of this.order) {
      const record = this.records.get(id)!;
      if (names.has(record.name.toLowerCase())) {
        const renamed = { ...record, name: this.freeName(record.name, names), updatedAt: this.now().toISOString() };
        await this.write(renamed);
        this.records.set(id, renamed);
        this.notice(`Two graphs were named "${record.name}": one is now "${renamed.name}".`);
      }
      names.add(this.records.get(id)!.name.toLowerCase());
    }

    // One graph always has a record, and this is no first start: the records were lost.
    if (this.records.size === 0) await this.adoptLostRoot();
    this.sort();
  }

  /**
   * What an update that did not finish left (see the header): a copy moved aside with no graph
   * directory in its place is put back (the newest one, should there be several); any other is
   * removed.
   */
  private async finishReplacements(graphsDir: string): Promise<void> {
    const aside = (await namesIn(graphsDir))
      .map((name) => ({ name, match: REPLACED_NAME.exec(name) }))
      .filter((item) => item.name.startsWith(REPLACED_PREFIX))
      .sort((a, b) => Number(b.match?.[2] ?? 0) - Number(a.match?.[2] ?? 0));
    for (const { name, match } of aside) {
      const path = join(graphsDir, name);
      const id = match?.[1];
      // The graph's directory is missing, or holds no record (a swap whose way back failed, whose
      // empty place a store then opened): the copy moved aside is the graph, and comes back.
      const inPlace = id === undefined ? "" : join(graphsDir, id);
      if (id !== undefined && id !== KNOWLEDGE_ROOT_GRAPH_ID && !(await exists(knowledgeGraphRecordPath(inPlace)))) {
        await rm(inPlace, { recursive: true, force: true });
        await rename(path, inPlace);
        this.logger.warn(`knowledge: an update of graphs/${id} did not finish; the graph is back as it was before it`);
        continue;
      }
      await this.discard(path);
    }
  }

  /** Remove a directory or file set aside in `graphs/`. A failure is only logged: it is never read as a graph, and the next start tries again. */
  private async discard(path: string): Promise<void> {
    await rm(path, { recursive: true, force: true }).catch((error: unknown) =>
      this.logger.warn(`knowledge: ${path} could not be removed (${(error as Error).message}); it goes at the next start`)
    );
  }

  private notice(message: string): void {
    this.noticeList.push(message);
    this.logger.warn(`knowledge: ${message}`);
  }

  /** A graph directory's record: read, marked deleted, one this build cannot read (copied aside), or none. */
  private async readRecord(dir: string, id: string): Promise<{ kind: "record"; record: KnowledgeGraphRecordConfig } | { kind: "deleted" | "unreadable" | "none" }> {
    const path = knowledgeGraphRecordPath(dir);
    const text = await readTextOrNull(path);
    if (text === null) return { kind: "none" };
    try {
      const record = parseKnowledgeGraphRecord(JSON.parse(text));
      if (record.id !== id) throw new Error(`it names the graph ${record.id.slice(0, 20)}`);
      if (record.deletedAt !== undefined) return { kind: "deleted" };
      return { kind: "record", record };
    } catch (error) {
      const aside = `${path}.corrupt-${this.now().getTime()}`;
      this.logger.warn(`knowledge: ${path} could not be read (${(error as Error).message}); copied aside to ${aside}`);
      // It stays in place until the new record replaces it: a start cut short in between still finds a record here.
      await copyFile(path, aside).catch((copyError: unknown) => this.logger.error(`knowledge: ${path} could not be copied aside (${(copyError as Error).message})`));
      return { kind: "unreadable" };
    }
  }

  /** The root graph, its record lost after graphs existed: it may have been private. Fail closed. */
  private async adoptLostRoot(): Promise<void> {
    await this.adopt(KNOWLEDGE_ROOT_GRAPH_ID, KNOWLEDGE_ROOT_GRAPH_NAME, false);
    this.notice(`The record of the graph "${KNOWLEDGE_ROOT_GRAPH_NAME}" was missing or unreadable: it is back as a private graph. Turn "Visible to chats without a profile" on again if it was.`);
  }

  /** Write a first record for a graph directory that has none. */
  private async adopt(id: string, name: string, globalChats: boolean): Promise<void> {
    const at = this.now().toISOString();
    const taken = new Set([...this.records.values()].map((record) => record.name.toLowerCase()));
    const record: KnowledgeGraphRecordConfig = {
      version: 1,
      id,
      name: taken.has(name.toLowerCase()) ? this.freeName(name, taken) : name,
      description: "",
      globalChats,
      subject: "",
      createdAt: at,
      updatedAt: at
    };
    await mkdir(knowledgeGraphDir(this.appdir, id), { recursive: true, mode: 0o700 });
    await this.write(record);
    this.records.set(id, record);
  }

  /** Whether a graph directory holds a knowledge base's own data (entries or collections). */
  private async holdsData(dir: string): Promise<boolean> {
    if (await exists(join(dir, "collections.json"))) return true;
    return (await namesIn(join(dir, "entries"))).some((name) => name.endsWith(".md"));
  }

  private freeName(name: string, taken: ReadonlySet<string>): string {
    for (let n = 2; ; n += 1) {
      const suffix = ` (${n})`;
      const candidate = `${headUnits(name, KNOWLEDGE_GRAPH_NAME_MAX - suffix.length)}${suffix}`;
      if (!taken.has(candidate.toLowerCase())) return candidate;
    }
  }

  private checkedName(raw: string, exceptId: string | null): string {
    const name = oneLine(typeof raw === "string" ? raw : "");
    if (name.length === 0) throw new KnowledgeError("KNOWLEDGE_INVALID", "A graph needs a name.");
    if (name.length > KNOWLEDGE_GRAPH_NAME_MAX) throw new KnowledgeError("KNOWLEDGE_INVALID", `A graph name is at most ${KNOWLEDGE_GRAPH_NAME_MAX} characters.`);
    // A name that reads as a graph id would be ambiguous wherever a graph is named by id or name.
    if (KNOWLEDGE_GRAPH_ID_PATTERN.test(name)) throw new KnowledgeError("KNOWLEDGE_INVALID", "A graph name cannot look like a graph id.");
    for (const [id, record] of this.records) {
      if (id !== exceptId && record.name.toLowerCase() === name.toLowerCase()) {
        throw new KnowledgeError("KNOWLEDGE_GRAPH_EXISTS", `A graph named "${record.name}" already exists.`);
      }
    }
    return name;
  }

  private sort(): void {
    this.order = [...this.records.keys()].sort((a, b) => {
      if (a === KNOWLEDGE_ROOT_GRAPH_ID) return -1;
      if (b === KNOWLEDGE_ROOT_GRAPH_ID) return 1;
      const byAge = this.records.get(a)!.createdAt.localeCompare(this.records.get(b)!.createdAt);
      return byAge !== 0 ? byAge : a < b ? -1 : 1;
    });
  }

  private write(record: KnowledgeGraphRecordConfig): Promise<void> {
    return writeFileAtomic(knowledgeGraphRecordPath(knowledgeGraphDir(this.appdir, record.id)), `${JSON.stringify(record, null, 2)}\n`);
  }

  private async erase(id: string): Promise<void> {
    const dir = knowledgeGraphDir(this.appdir, id);
    if (id !== KNOWLEDGE_ROOT_GRAPH_ID) {
      const graphsDir = knowledgeGraphsDir(this.appdir);
      // What an update left aside goes before the graph's directory: without that one, the next start would put it back.
      for (const name of await namesIn(graphsDir)) {
        if (!name.startsWith(`${REPLACED_PREFIX}${id}-`)) continue;
        const leftover = join(graphsDir, `${DELETED_PREFIX}${name.slice(REPLACED_PREFIX.length)}`);
        await rename(join(graphsDir, name), leftover);
        await this.discard(leftover);
      }
      // Moved aside in one step first: a removal cut short leaves nothing that reads as a graph.
      const aside = join(graphsDir, `${DELETED_PREFIX}${id}-${this.now().getTime()}`);
      const moved = await rename(dir, aside).then(
        () => true,
        (error: unknown) => {
          if (isNotFound(error)) return false;
          throw error;
        }
      );
      if (moved) await rm(aside, { recursive: true, force: true });
      return;
    }
    // The plugin directory also holds the runtime and the other graphs: only this graph's own files go.
    for (const name of KNOWLEDGE_GRAPH_OWN_FILES) await rm(join(dir, name), { recursive: true, force: true });
    await rm(knowledgeGraphRecordPath(dir), { force: true });
  }

  private serialize<T>(task: () => Promise<T>): Promise<T> {
    const run = this.chain.then(task, task);
    this.chain = run.catch(() => undefined);
    return run;
  }
}

/** The prompts a graph is linked with: what its record names, else by its place (see the header). */
function promptsOf(record: KnowledgeGraphRecordConfig, root: boolean): KnowledgeGraphPrompts {
  if (record.prompts === KNOWLEDGE_GRAPH_ORIGINAL_PROMPTS) return "original";
  if (record.prompts === KNOWLEDGE_GRAPH_NEUTRAL_PROMPTS) return "neutral";
  return root ? "original" : "neutral";
}

function checkedDescription(raw: string): string {
  const description = oneLine(typeof raw === "string" ? raw : "");
  if (description.length > KNOWLEDGE_GRAPH_DESCRIPTION_MAX) {
    throw new KnowledgeError("KNOWLEDGE_INVALID", `A graph description is at most ${KNOWLEDGE_GRAPH_DESCRIPTION_MAX} characters.`);
  }
  return description;
}

function checkedSubject(raw: string): string {
  const subject = (typeof raw === "string" ? raw : "").replace(/\r\n?/g, "\n").trim();
  if (subject.length > KNOWLEDGE_GRAPH_SUBJECT_MAX) {
    throw new KnowledgeError("KNOWLEDGE_INVALID", `A graph subject is at most ${KNOWLEDGE_GRAPH_SUBJECT_MAX} characters.`);
  }
  return subject;
}
