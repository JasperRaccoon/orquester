/**
 * The file primitives the thread store is built on.
 *
 * Nothing clever, but two rules matter enough to live in one place:
 * - a whole-file rewrite is **tmp + rename**, so a crash mid-write leaves the
 *   previous version intact rather than a half-written `meta.json`;
 * - a torn trailing line in an append-only log is **truncated, never fatal** —
 *   the process can die between `write()` and the newline.
 */

import * as fs from "node:fs/promises";
import type { FileHandle } from "node:fs/promises";
import * as path from "node:path";
import { randomUUID } from "node:crypto";

/** Rewrite a file atomically, creating its directory first. */
export async function atomicWriteFile(
  filePath: string,
  contents: string,
  mode = 0o600
): Promise<void> {
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await replaceFile(filePath, contents, mode);
}

/**
 * Rewrite a file atomically in a directory that exists: write a sibling temp,
 * fsync, rename over. Whatever fails, the temp is removed.
 */
export async function replaceFile(filePath: string, contents: string, mode = 0o600): Promise<void> {
  // `pid + Date.now()` collides for two writes in the same millisecond — the
  // second `rename` then throws ENOENT out of `saveHead`.
  const tmp = path.join(path.dirname(filePath), `.${path.basename(filePath)}.${process.pid}.${randomUUID()}.tmp`);
  const handle = await fs.open(tmp, "w", mode);
  try {
    try {
      await handle.writeFile(contents, "utf8");
      await handle.sync();
    } finally {
      await handle.close();
    }
    await fs.rename(tmp, filePath);
  } catch (error) {
    await fs.rm(tmp, { force: true }).catch(() => undefined);
    throw error;
  }
}

/** Read a UTF-8 file, or null when it does not exist. */
export async function readFileOrNull(filePath: string): Promise<string | null> {
  try {
    return await fs.readFile(filePath, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      return null;
    }
    throw error;
  }
}

/** A file's byte length, or 0 when it does not exist. */
export async function fileSizeOrZero(filePath: string): Promise<number> {
  try {
    return (await fs.stat(filePath)).size;
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      return 0;
    }
    throw error;
  }
}

/**
 * Split an append-only log into complete lines. A trailing fragment with no
 * newline is dropped: a half-written record is not a record.
 */
export function splitCompleteLines(contents: string): string[] {
  if (contents.length === 0) {
    return [];
  }
  const torn = !contents.endsWith("\n");
  const body = torn ? contents.slice(0, contents.lastIndexOf("\n") + 1) : contents;
  const lines = body.length === 0 ? [] : body.slice(0, -1).split("\n");
  return lines.filter((line) => line.length > 0);
}

/** One complete line of a byte window: `[start, newline)`, relative to the window. */
export interface LineSpan {
  start: number;
  /** Index of the line's newline byte — its exclusive text end. */
  newline: number;
}

/**
 * {@link splitCompleteLines} by BYTE offset, for readers that report where
 * each line sits. Same rules: empty lines are skipped, and a trailing fragment
 * with no newline is dropped and reported as torn. Splitting on the `\n` byte
 * is safe in UTF-8 — it never occurs inside a multi-byte sequence.
 */
export function splitCompleteLineSpans(bytes: Buffer): { spans: LineSpan[]; torn: boolean } {
  const spans: LineSpan[] = [];
  let start = 0;
  for (;;) {
    const newline = bytes.indexOf(0x0a, start);
    if (newline === -1) {
      break;
    }
    if (newline > start) {
      spans.push({ start, newline });
    }
    start = newline + 1;
  }
  return { spans, torn: start < bytes.length };
}

/**
 * Read the bytes of `[start, end)` (`end` defaults to, and is clamped at, the
 * end of the file) and the file's size. Null when the file does not exist.
 */
export async function readFileWindow(
  filePath: string,
  start: number,
  end?: number
): Promise<{ bytes: Buffer; size: number } | null> {
  let handle;
  try {
    handle = await fs.open(filePath, "r");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      return null;
    }
    throw error;
  }
  try {
    const { size } = await handle.stat();
    const length = Math.max(0, Math.min(end ?? size, size) - start);
    const bytes = Buffer.allocUnsafe(length);
    const filled = await readInto(handle, bytes, start);
    return { bytes: filled === length ? bytes : bytes.subarray(0, filled), size };
  } finally {
    await handle.close();
  }
}

/** Fill `buffer` from `position`; answers how many bytes were read. */
async function readInto(handle: FileHandle, buffer: Buffer, position: number): Promise<number> {
  let filled = 0;
  // `read` may answer short; only a zero-byte read means the file ended.
  while (filled < buffer.length) {
    const { bytesRead } = await handle.read(buffer, filled, buffer.length - filled, position + filled);
    if (bytesRead === 0) {
      break;
    }
    filled += bytesRead;
  }
  return filled;
}

/**
 * Cut a torn trailing fragment off an append-only log, in place: a file that
 * does not end with a newline is truncated to the byte after its last one,
 * or to empty when it has none. Only a fragment is ever cut — a complete
 * line ends with its newline, whether or not it decodes, and is left alone.
 * Answers the file's size afterwards (0 when it does not exist).
 */
export async function truncateTornTail(filePath: string): Promise<number> {
  let handle;
  try {
    handle = await fs.open(filePath, "r");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      return 0;
    }
    throw error;
  }
  let size: number;
  let complete = 0;
  try {
    size = (await handle.stat()).size;
    const last = Buffer.alloc(1);
    if (size === 0 || ((await readInto(handle, last, size - 1)) === 1 && last[0] === 0x0a)) {
      return size;
    }
    // Walk back a window at a time to the last newline; the final byte is
    // already known not to be one.
    let end = size - 1;
    while (end > 0) {
      const start = Math.max(0, end - 64 * 1024);
      const window = Buffer.allocUnsafe(end - start);
      const newline = window.subarray(0, await readInto(handle, window, start)).lastIndexOf(0x0a);
      if (newline !== -1) {
        complete = start + newline + 1;
        break;
      }
      end = start;
    }
  } finally {
    await handle.close();
  }
  await fs.truncate(filePath, complete);
  return complete;
}

/**
 * Read the last complete line of a file without reading the whole thing.
 * Returns null for an empty file, a file of one torn line, or a read error.
 */
export async function readLastCompleteLine(
  filePath: string
): Promise<string | null> {
  let handle;
  try {
    handle = await fs.open(filePath, "r");
  } catch {
    return null;
  }
  try {
    const { size } = await handle.stat();
    if (size === 0) {
      return null;
    }
    let end = size;
    // Walk backwards a window at a time until a complete line is in hand.
    for (let attempt = 0; attempt < 8; attempt += 1) {
      const start = Math.max(0, end - 64 * 1024 * (attempt + 1));
      const length = end - start;
      const buffer = Buffer.alloc(length);
      await handle.read(buffer, 0, length, start);
      const lines = splitCompleteLines(buffer.toString("utf8"));
      const last = lines[lines.length - 1];
      // With start > 0 the first line of the window may itself be a fragment,
      // but the LAST complete line of a window that contains a newline is
      // whole, because it is terminated inside the window.
      if (last !== undefined && (lines.length > 1 || start === 0)) {
        return last;
      }
      if (start === 0) {
        return last ?? null;
      }
    }
    return null;
  } catch {
    return null;
  } finally {
    await handle.close();
  }
}
