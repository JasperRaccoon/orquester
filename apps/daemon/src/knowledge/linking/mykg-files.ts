/**
 * Knowledge Graph linking — where myKG keeps a session and how far a run is (myKG 0.4.10:
 * `cli.py` `_make_session_dirs`, `orchestrator.py` `PipelineState.save`, `pass2.py`
 * `run_pass2_batched`).
 *
 * `<mykgDir>/mykg_sessions/<session>/{input,intermediate,output}`; the graph is
 * `output/nodes.jsonl` + `output/edges.jsonl`. `intermediate/pipeline_state.json` holds a status per
 * step (`pending | running | waiting | done | failed`) and the failed steps' `errors`; its
 * top-level `status` is ALWAYS "running", so it is never read. `intermediate/pass2_progress.json`
 * (`total_batches`, `completed`, `failed`) is advisory and only exists in Pass 2.
 */

import { randomUUID } from "node:crypto";
import { copyFile, mkdir, readdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { basename, join } from "node:path";

export const MYKG_SESSIONS_DIR = "mykg_sessions";

export interface MykgSessionPaths {
  root: string;
  input: string;
  intermediate: string;
  output: string;
  nodes: string;
  edges: string;
}

export function mykgSessionPaths(mykgDir: string, session: string): MykgSessionPaths {
  const root = join(mykgDir, MYKG_SESSIONS_DIR, session);
  const output = join(root, "output");
  return {
    root,
    input: join(root, "input"),
    intermediate: join(root, "intermediate"),
    output,
    nodes: join(output, "nodes.jsonl"),
    edges: join(output, "edges.jsonl")
  };
}

/** myKG session names are UTC timestamps (`2026-10-23T10-00-00`); anything path-like is refused. */
export function isMykgSessionName(name: string): boolean {
  return /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(name) && !name.includes("..");
}

/** myKG's corpus record (`step_ingest.py`): relative `.md` path → `{content, sha256, token_count}`. */
export const MYKG_MANIFEST_FILE = "file_manifest.json";
/** The daemon's copy of the manifest as of the last run that succeeded (in the session root, beside myKG's dirs). */
export const COMMITTED_MANIFEST_FILE = "orquester-committed-manifest.json";
/** The daemon's copy of `output/` as of the last run that succeeded (in the session root, beside myKG's dirs). */
export const GOOD_GRAPH_DIR = "orquester-good-graph";

async function exists(path: string): Promise<boolean> {
  try {
    await stat(path);
    return true;
  } catch {
    return false;
  }
}

async function copyAtomic(from: string, to: string): Promise<void> {
  const tmp = `${to}.${randomUUID()}.tmp`;
  await copyFile(from, tmp);
  await rename(tmp, to);
}

/**
 * Before an `--update` / `--append-with-grow-schema` run: myKG's append ingest rewrites
 * `file_manifest.json` (new hashes in, deleted entries out) BEFORE Pass 2 evicts and re-extracts the
 * changed entries, so a run that dies or fails after its ingest leaves a manifest that already
 * "has" its edits — the next `--update` sees nothing to do, the evicted entries drop out of the
 * graph for good, and with no change no graph is written at all (verified on the installed
 * 0.4.10). So the manifest of the last good run is kept beside the session and put back before
 * every update until a run succeeds ({@link commitMykgManifest}); myKG then re-detects every change
 * since that run, and the tasks the failed attempt answered are reused from its outbox cache.
 */
export async function guardMykgManifest(paths: MykgSessionPaths): Promise<void> {
  const manifest = join(paths.intermediate, MYKG_MANIFEST_FILE);
  const committed = join(paths.root, COMMITTED_MANIFEST_FILE);
  if (await exists(committed)) await copyAtomic(committed, manifest);
  else if (await exists(manifest)) await copyAtomic(manifest, committed);
}

/**
 * A run succeeded: `output/` is kept as the good graph ({@link GOOD_GRAPH_DIR}, the files written
 * to a fresh directory, then swapped in). myKG's `--update` deletes `output/` when it starts and
 * writes it again at the end, so a run that fails or is stopped leaves no graph on disk; this copy
 * is what {@link restoreGoodGraph} puts back.
 */
export async function saveGoodGraph(paths: MykgSessionPaths): Promise<void> {
  const target = join(paths.root, GOOD_GRAPH_DIR);
  const fresh = `${target}.${randomUUID()}.tmp`;
  const old = `${target}.${randomUUID()}.old`;
  await mkdir(fresh, { recursive: true, mode: 0o700 });
  try {
    for (const entry of await readdir(paths.output, { withFileTypes: true })) {
      if (entry.isFile()) await copyFile(join(paths.output, entry.name), join(fresh, entry.name));
    }
    const hadOne = await exists(target);
    if (hadOne) await rename(target, old);
    await rename(fresh, target);
    if (hadOne) await rm(old, { recursive: true, force: true });
  } catch (error) {
    await rm(fresh, { recursive: true, force: true }).catch(() => undefined);
    throw error;
  }
}

/**
 * Puts the good graph back into `output/` when `output/` has no complete graph (no `nodes.jsonl` or
 * no `edges.jsonl`): after a run that did not succeed, or at a start that finds it so. Only while no
 * myKG process runs on the session (the caller's). Answers whether it restored one. A later
 * `--update` deletes `output/` again when it starts and writes its own.
 */
export async function restoreGoodGraph(paths: MykgSessionPaths): Promise<boolean> {
  if ((await exists(paths.nodes)) && (await exists(paths.edges))) return false;
  const source = join(paths.root, GOOD_GRAPH_DIR);
  if (!(await exists(join(source, "nodes.jsonl"))) || !(await exists(join(source, "edges.jsonl")))) return false;
  await mkdir(paths.output, { recursive: true });
  for (const entry of await readdir(source, { withFileTypes: true })) {
    if (entry.isFile()) await copyAtomic(join(source, entry.name), join(paths.output, entry.name));
  }
  return true;
}

/** A run succeeded: its manifest is the good one now. */
export async function commitMykgManifest(paths: MykgSessionPaths): Promise<void> {
  await rm(join(paths.root, COMMITTED_MANIFEST_FILE), { force: true });
}

/**
 * Drops entries from myKG's manifest AND the daemon's committed copy (phase 2 spec, "Automatic
 * re-linking"): myKG's next `--update` then sees them as new files, evicts their shards (per-file and
 * `pass2_raw_batches`) and extracts them again. Both, because `guardMykgManifest` puts the committed
 * copy back before every update after a run that did not succeed. Run after `guardMykgManifest` and
 * before the child is spawned; idempotent. Answers how many keys went.
 */
export async function dropManifestEntries(paths: MykgSessionPaths, entryIds: readonly string[]): Promise<number> {
  const files = new Set(entryIds.map((id) => `${id}.md`));
  let dropped = 0;
  for (const path of [join(paths.intermediate, MYKG_MANIFEST_FILE), join(paths.root, COMMITTED_MANIFEST_FILE)]) {
    const value = await readJson(path);
    if (!isRecord(value)) continue;
    const kept = Object.fromEntries(Object.entries(value).filter(([key]) => !files.has(basename(key))));
    const removed = Object.keys(value).length - Object.keys(kept).length;
    if (removed === 0) continue;
    const tmp = `${path}.${randomUUID()}.tmp`;
    await writeFile(tmp, JSON.stringify(kept, null, 2), { mode: 0o600 });
    await rename(tmp, path);
    dropped += removed;
  }
  return dropped;
}

/** Entry ids in myKG's manifest (`<id>.md` keys), or null when it does not read. */
export async function readManifestEntryIds(intermediateDir: string): Promise<Set<string> | null> {
  const value = await readJson(join(intermediateDir, MYKG_MANIFEST_FILE));
  if (!isRecord(value)) return null;
  const ids = new Set<string>();
  for (const key of Object.keys(value)) {
    const base = basename(key);
    if (base.endsWith(".md")) ids.add(base.slice(0, -3));
  }
  return ids;
}

export interface MykgProgress {
  /** The step running now, else the last one that is not done; null when nothing is known. */
  step: string | null;
  /** Steps that failed, with myKG's error text. */
  failed: { step: string; error: string }[];
  /** Pass 2's batches (one per entry with `batch_per_file`), while it runs. */
  pass2: { done: number; total: number } | null;
}

const isRecord = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);

async function readJson(path: string): Promise<unknown> {
  try {
    return JSON.parse(await readFile(path, "utf8"));
  } catch {
    return undefined;
  }
}

/** Reads a session's progress files; a missing or half-written file reads as "unknown". */
export async function readMykgProgress(intermediateDir: string): Promise<MykgProgress> {
  const state = await readJson(join(intermediateDir, "pipeline_state.json"));
  let step: string | null = null;
  const failed: MykgProgress["failed"] = [];
  if (isRecord(state) && isRecord(state.steps)) {
    let lastOpen: string | null = null;
    for (const [name, value] of Object.entries(state.steps)) {
      const status = isRecord(value) ? value.status : undefined;
      if (status === "running" || status === "waiting") step = name;
      if (status !== "done" && lastOpen === null && status !== "pending") lastOpen = name;
      if (status === "failed") {
        const errors = isRecord(state.errors) ? state.errors[name] : undefined;
        const error = isRecord(errors) && typeof errors.error === "string" ? errors.error : "failed";
        failed.push({ step: name, error });
      }
    }
    step ??= lastOpen;
  }
  let pass2: MykgProgress["pass2"] = null;
  if (step === "pass2") {
    const progress = await readJson(join(intermediateDir, "pass2_progress.json"));
    if (isRecord(progress) && typeof progress.total_batches === "number") {
      const done = (typeof progress.completed === "number" ? progress.completed : 0) + (typeof progress.failed === "number" ? progress.failed : 0);
      pass2 = { done, total: progress.total_batches };
    }
  }
  return { step, failed, pass2 };
}

/** myKG's log in the session root (rotated to `run.log.1` … `.3`, `logging.backup_count`). */
export const MYKG_LOG_FILE = "run.log";
const MYKG_LOG_BACKUPS = 3;

/**
 * How an interrupted schema-growth run goes on ({@link growSchemaResume}): growing the schema
 * again, or as a plain update on the schema an attempt already grew, re-extracting the old entries
 * whose back-fill that attempt did not finish (`backfill`, entry ids).
 */
export type GrowSchemaResume = { kind: "grow" } | { kind: "update"; backfill: string[] };

/**
 * Decides how an interrupted schema-growth run goes on (myKG 0.4.10). Resuming it with
 * `--append-with-grow-schema` again locks the GROWN schema as the base (`cli.py` reads it from
 * `intermediate/schema.ttl`, which the locked Pass 1 overwrote) and grows it once more: a new
 * schema, so every Pass 2 prompt changes and none of the earlier attempt's answers is reused.
 *
 * - The schema did not grow since `since` (the last run that succeeded, else this run's start:
 *   `schema_flatten`, force-run right after the locked Pass 1, completed before it): `grow`.
 * - It did: the run goes on as an update on that schema. The back-fill (Pass 2's surgical
 *   re-extraction of OLD entries for the new types, `steps/step_pass2.py`
 *   `_grow_schema_backfill`) only runs in a growing attempt, and myKG records which entries it
 *   picked nowhere but its log: the last attempt's log names them ("grow_schema back-fill:
 *   re-extracting N old file(s), chunks {…}") and shows it finished when Pass 2 proper started
 *   after it ("Pass 2 batched —"). Unfinished, those entries are re-extracted in full on the grown
 *   schema (`backfill`). A last attempt that was an update already had them handed on.
 * - The last growing attempt grew the schema but never reached its back-fill decision (it died
 *   between the two steps, in the same second): `grow`, the only way to have a back-fill.
 */
export async function growSchemaResume(paths: MykgSessionPaths, since: string): Promise<GrowSchemaResume> {
  if (!(await schemaGrownSince(paths.intermediate, since))) return { kind: "grow" };
  const attempt = await lastAttemptLog(paths.root);
  if (attempt === null || !attempt[0]!.includes("--append-with-grow-schema")) return { kind: "update", backfill: [] };
  const lines = attempt.slice(1);
  const picked = lastIndexOf(lines, (line) => line.includes("grow_schema back-fill: re-extracting"));
  if (picked === -1) {
    const nothing = lines.some((line) => /grow_schema: (?:schema unchanged|no old chunks selected|back-fill targets not in manifest)/.test(line));
    return nothing ? { kind: "update", backfill: [] } : { kind: "grow" };
  }
  if (lines.slice(picked + 1).some((line) => line.includes("Pass 2 batched —") || line.includes("DONE pass2"))) return { kind: "update", backfill: [] };
  const backfill = [...lines[picked]!.matchAll(/'([^'/\\]+)\.md': \[/g)].map((match) => match[1]!);
  return { kind: "update", backfill: [...new Set(backfill)] };
}

/** `schema_flatten` completed at or after `since` (`pipeline_state.json`). */
async function schemaGrownSince(intermediateDir: string, since: string): Promise<boolean> {
  const state = await readJson(join(intermediateDir, "pipeline_state.json"));
  const step = isRecord(state) && isRecord(state.steps) ? state.steps.schema_flatten : undefined;
  if (!isRecord(step) || step.status !== "done" || typeof step.completed_at !== "string") return false;
  const completed = Date.parse(step.completed_at);
  const start = Date.parse(since);
  return Number.isFinite(completed) && Number.isFinite(start) && completed >= start;
}

function lastIndexOf(lines: readonly string[], match: (line: string) => boolean): number {
  for (let index = lines.length - 1; index >= 0; index -= 1) if (match(lines[index]!)) return index;
  return -1;
}

/**
 * The last myKG process's log lines on the session, its `Command:` line first (older rotated
 * files are read only while the newer ones hold no such line); null when there is none.
 */
async function lastAttemptLog(sessionRoot: string): Promise<string[] | null> {
  let lines: string[] = [];
  for (let backup = 0; backup <= MYKG_LOG_BACKUPS; backup += 1) {
    let text: string;
    try {
      text = await readFile(join(sessionRoot, backup === 0 ? MYKG_LOG_FILE : `${MYKG_LOG_FILE}.${backup}`), "utf8");
    } catch {
      return null;
    }
    lines = [...text.split("\n"), ...lines];
    const command = lastIndexOf(lines, (line) => line.includes("mykg.cli — Command:"));
    if (command !== -1) return lines.slice(command);
  }
  return null;
}

/** Entry ids whose extraction myKG gave up on (`intermediate/failed_chunks.json`, keyed by input file). */
export async function readFailedEntryIds(intermediateDir: string): Promise<string[]> {
  const value = await readJson(join(intermediateDir, "failed_chunks.json"));
  if (!Array.isArray(value)) return [];
  const ids = new Set<string>();
  for (const item of value) {
    if (!isRecord(item) || typeof item.filename !== "string") continue;
    const base = item.filename.split("/").at(-1) ?? "";
    if (base.endsWith(".md")) ids.add(base.slice(0, -3));
  }
  return [...ids];
}
