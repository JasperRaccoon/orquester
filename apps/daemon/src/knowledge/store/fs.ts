import { randomBytes } from "node:crypto";
import { mkdir, readFile, rename, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import type { KnowledgeLogger } from "./errors.ts";

/** Temp files are hidden and end in `.tmp`, so neither the store nor myKG (`*.md`) ever reads one. */
export const TMP_SUFFIX = ".tmp";

/** Write `content` to a hidden temp file beside `path`, then rename it over `path`. */
export async function writeFileAtomic(path: string, content: string | Uint8Array, mode = 0o600): Promise<void> {
  const dir = dirname(path);
  await mkdir(dir, { recursive: true });
  const tmp = join(dir, `.${basename(path)}.${randomBytes(6).toString("hex")}${TMP_SUFFIX}`);
  try {
    await writeFile(tmp, content, { mode });
    await rename(tmp, path);
  } catch (error) {
    await rm(tmp, { force: true }).catch(() => undefined);
    throw error;
  }
}

/** The file's text, or null when it does not exist. */
export async function readTextOrNull(path: string): Promise<string | null> {
  try {
    return await readFile(path, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return null;
    throw error;
  }
}

/** `text` as JSON, or undefined when it does not parse: every answer validator refuses that. */
export function jsonOrUndefined(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/**
 * The JSON file of a small record store as `read` takes it (`read(null)`: an empty one, when there is
 * no file). One that does not parse is moved aside and the store starts empty; one that is there but
 * cannot be read gives an empty, read-only store, so nothing is written over it. Never rejects.
 */
export async function loadStoreFile<T extends { readOnly: boolean }>(path: string, read: (value: unknown) => T, now: Date, logger: KnowledgeLogger): Promise<T> {
  let text: string | null;
  try {
    text = await readTextOrNull(path);
  } catch (error) {
    logger.warn(`knowledge: ${basename(path)} could not be read, so nothing is written to it (${(error as Error).message})`);
    return { ...read(null), readOnly: true };
  }
  if (text === null) return read(null);
  try {
    return read(JSON.parse(text));
  } catch {
    const aside = `${path}.unreadable-${now.getTime()}`;
    await rename(path, aside).catch(() => undefined);
    logger.warn(`knowledge: ${basename(path)} did not read; moved to ${aside}`);
    return read(null);
  }
}

export async function removeIfExists(path: string): Promise<void> {
  await rm(path, { force: true });
}

export function isTempName(name: string): boolean {
  return name.startsWith(".") && name.endsWith(TMP_SUFFIX);
}
