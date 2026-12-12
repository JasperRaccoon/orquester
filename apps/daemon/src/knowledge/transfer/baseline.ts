/**
 * Knowledge Graph plugin — a copy's baseline (spec
 * docs/superpowers/specs/2026-12-12-knowledge-graph-update-from-file-design.md, "The baseline"):
 * what an imported graph received from its source the last time, so an update can tell "changed in
 * the file" from "changed here".
 *
 * - **A fingerprint** of an entry ({@link fingerprintKnowledgeEntry}) covers what a person edits:
 *   the body (its content hash), title, kind, author, handle, url, posted date, and its memberships
 *   in **the source's** collections, by their source ids. Memberships in collections created here
 *   are the copy's own and never part of it. The link state, dates and anything else are not.
 * - The record (`origin.json`, `@orquester/config` `knowledge-graph-baseline.ts`) also keeps the
 *   source collection id → copy collection id mapping, the file's `exportedAt` and the source's
 *   lineage id. It is written by an import and by every update, in the copy's own directory, and
 *   never exported.
 */

import { createHash } from "node:crypto";
import { readdir, readFile } from "node:fs/promises";
import { join } from "node:path";
import type { KnowledgeEntryMeta } from "@orquester/api";
import {
  KNOWLEDGE_GRAPH_BASELINE_VERSION,
  isKnowledgeEntryId,
  knowledgeEntriesDir,
  knowledgeGraphBaselinePath,
  parseKnowledgeGraphBaseline,
  serializeKnowledgeGraphBaseline,
  type KnowledgeGraphBaselineRecord
} from "@orquester/config";

import { parseEntryFile } from "../store/entry-file.ts";
import { readTextOrNull, writeFileAtomic } from "../store/fs.ts";

/** Entry files read at once. */
const READ_BATCH = 64;

export type KnowledgeEntryFingerprintFields = Pick<KnowledgeEntryMeta, "contentHash" | "title" | "kind" | "author" | "handle" | "url" | "postedAt" | "collections">;

/**
 * An entry's fingerprint. `sourceIdOf` maps one of the entry's collection ids to the source's id
 * for it, or undefined for a collection that is not the source's (created here): those are left
 * out.
 */
export function fingerprintKnowledgeEntry(meta: KnowledgeEntryFingerprintFields, sourceIdOf: (collectionId: string) => string | undefined): string {
  const collections = [...new Set(meta.collections.map(sourceIdOf).filter((id): id is string => id !== undefined))].sort();
  const fields = [meta.contentHash, meta.title, meta.kind, meta.author ?? null, meta.handle ?? null, meta.url ?? null, meta.postedAt ?? null, collections];
  return createHash("sha256").update(JSON.stringify(fields)).digest("hex").slice(0, 32);
}

/** The copy's baseline; null when it has none, or none this build reads (the copy is then updated inexactly once). */
export async function readGraphBaseline(graphDir: string): Promise<KnowledgeGraphBaselineRecord | null> {
  const text = await readTextOrNull(knowledgeGraphBaselinePath(graphDir)).catch(() => null);
  if (text === null) return null;
  try {
    return parseKnowledgeGraphBaseline(JSON.parse(text));
  } catch {
    return null;
  }
}

export async function writeGraphBaseline(graphDir: string, record: KnowledgeGraphBaselineRecord): Promise<void> {
  await writeFileAtomic(knowledgeGraphBaselinePath(graphDir), serializeKnowledgeGraphBaseline(record));
}

/**
 * Every entry file of a graph directory that reads, by id (an unreadable one is left out). With
 * `bodies: false` the bodies are not kept (`body` is ""; `size` is still the body's length): a
 * large graph's texts are never all in memory at once.
 */
export async function readGraphEntryMetas(
  appdir: string,
  graphDir: string,
  options: { bodies?: boolean } = {}
): Promise<Map<string, { meta: KnowledgeEntryMeta; body: string; size: number }>> {
  const keepBodies = options.bodies !== false;
  const dir = knowledgeEntriesDir(appdir, graphDir);
  const names = (await readdir(dir).catch(() => [] as string[])).filter((name) => name.endsWith(".md") && isKnowledgeEntryId(name.slice(0, -3))).sort();
  const out = new Map<string, { meta: KnowledgeEntryMeta; body: string; size: number }>();
  for (let start = 0; start < names.length; start += READ_BATCH) {
    const batch = names.slice(start, start + READ_BATCH);
    const texts = await Promise.all(batch.map((name) => readFile(join(dir, name), "utf8").catch(() => null)));
    texts.forEach((text, i) => {
      if (text === null) return;
      const id = batch[i]!.slice(0, -3);
      try {
        const parsed = parseEntryFile(text, id);
        out.set(id, { meta: parsed.meta, body: keepBodies ? parsed.body : "", size: parsed.body.length });
      } catch {
        // Not an entry this build reads: neither the store's.
      }
    });
  }
  return out;
}

/** One entry's body as its file has it; "" when the file no longer reads. */
export async function readGraphEntryBody(appdir: string, graphDir: string, id: string): Promise<string> {
  const text = await readFile(join(knowledgeEntriesDir(appdir, graphDir), `${id}.md`), "utf8").catch(() => null);
  if (text === null) return "";
  try {
    return parseEntryFile(text, id).body;
  } catch {
    return "";
  }
}

export interface BaselineOfOptions {
  appdir: string;
  /** The graph directory as it now holds what the file brought (an unpacked file, or a copy just built). */
  graphDir: string;
  /** The entries that came from the file (a copy's own documents are not in its baseline). */
  fileEntryIds: ReadonlySet<string>;
  /** Source collection id → this copy's collection id, for every collection the file had. */
  collections: ReadonlyMap<string, string>;
  sourceLineageId: string | null;
  exportedAt: string | null;
  receivedAt: Date;
}

/**
 * The baseline a copy gets once it holds a file's contents: the file's entries fingerprinted as they
 * are in `graphDir`. Call it on a directory where the file's entries are exactly as the file has
 * them (memberships in the copy's own collections are left out of the fingerprint anyway).
 */
export async function baselineOf(options: BaselineOfOptions): Promise<KnowledgeGraphBaselineRecord> {
  const sourceIdOf = new Map([...options.collections].map(([source, local]) => [local, source]));
  const entries: Record<string, string> = {};
  for (const [id, { meta }] of await readGraphEntryMetas(options.appdir, options.graphDir, { bodies: false })) {
    if (!options.fileEntryIds.has(id)) continue;
    // `defineProperty`, not assignment: an id is never `__proto__`, but the record stays plain.
    Object.defineProperty(entries, id, { value: fingerprintKnowledgeEntry(meta, (local) => sourceIdOf.get(local)), enumerable: true, writable: true, configurable: true });
  }
  return {
    version: KNOWLEDGE_GRAPH_BASELINE_VERSION,
    sourceLineageId: options.sourceLineageId,
    exportedAt: options.exportedAt ?? "",
    receivedAt: options.receivedAt.toISOString(),
    collections: Object.fromEntries(options.collections),
    entries
  };
}
