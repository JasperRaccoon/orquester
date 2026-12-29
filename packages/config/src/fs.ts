// Node-only filesystem helpers (sandbox, rename). Kept OUT of index.ts because that module
// is imported by the browser packages (@orquester/ui, @orquester/web), whose
// tsconfig has no Node types — a `node:fs`/`node:path` import there breaks
// `pnpm check`. The daemon imports this from `@orquester/config/fs`.
import { lstat, readdir, readlink, realpath } from "node:fs/promises";
import { basename, dirname, isAbsolute, join as pathJoin, relative, resolve, sep } from "node:path";

/** Thrown when a path escapes its sandbox root. */
export class FsSandboxError extends Error {}

/** The most dangling symlinks followed in one path: Linux gives up (ELOOP) at the same count. */
const MAX_DANGLING_LINKS = 40;

/**
 * Resolve `target` to a realpath and confirm it is inside `root` (also a
 * realpath). Rejects `..` traversal and symlink escapes. For not-yet-existing
 * targets the deepest existing ancestor is realpath'd, then the remaining
 * segments are appended; a dangling symlink on the way stands for the path it
 * names, which a write would create. Throws FsSandboxError when outside the root.
 */
export async function assertInsideFsRoot(root: string, target: string): Promise<string> {
  const realRoot = await realpath(root).catch(() => resolve(root));
  let ancestor = resolve(target);
  let tail = "";
  let links = 0;
  for (;;) {
    const real = await realpath(ancestor).catch(() => null);
    if (real !== null) {
      ancestor = real;
      break;
    }
    const parent = dirname(ancestor);
    const link = await readlink(ancestor).catch(() => null);
    if (link !== null) {
      links += 1;
      if (links > MAX_DANGLING_LINKS) {
        throw new FsSandboxError(`Too many symbolic links: ${target}`);
      }
      ancestor = resolve(await realpath(parent).catch(() => parent), link);
      continue;
    }
    if (parent === ancestor) {
      break;
    }
    tail = pathJoin(basename(ancestor), tail);
    ancestor = parent;
  }
  const finalPath = pathJoin(ancestor, tail);
  const rel = relative(realRoot, finalPath);
  if (rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
    throw new FsSandboxError(`Path is outside the sandbox: ${target}`);
  }
  return finalPath;
}

/**
 * Whether renaming `source` to `target` (same directory) would land on another entry. On a
 * case-insensitive filesystem `target` can be `source` itself under another spelling, which is
 * free; another hard link of the same file is not: rename(2) does nothing for two links of one file.
 * Names that differ beyond spelling are two links, and so is a spelling the directory lists as its
 * own entry. Throws when `source` is missing.
 */
export async function renameTargetTaken(source: string, target: string): Promise<boolean> {
  const from = await lstat(source);
  const existing = await lstat(target).catch(() => null);
  if (!existing) return false;
  if (existing.dev !== from.dev || existing.ino !== from.ino) return true;
  if (foldName(source) !== foldName(target)) return true;
  return (await readdir(dirname(target))).includes(basename(target));
}

/** A path's entry name with the differences removed that a case-insensitive filesystem ignores: case and Unicode composition. */
function foldName(path: string): string {
  return basename(path).toLowerCase().toUpperCase().normalize("NFC");
}
