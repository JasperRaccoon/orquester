// Node-only filesystem helpers (sandbox, rename). Kept OUT of index.ts because that module
// is imported by the browser packages (@orquester/ui, @orquester/web), whose
// tsconfig has no Node types — a `node:fs`/`node:path` import there breaks
// `pnpm check`. The daemon imports this from `@orquester/config/fs`.
import { lstat, readdir, realpath } from "node:fs/promises";
import { basename, dirname, isAbsolute, join as pathJoin, relative, resolve, sep } from "node:path";

/** Thrown when a path escapes its sandbox root. */
export class FsSandboxError extends Error {}

/**
 * Resolve `target` to a realpath and confirm it is inside `root` (also a
 * realpath). Rejects `..` traversal and symlink escapes. For not-yet-existing
 * targets the deepest existing ancestor is realpath'd, then the remaining
 * segments are appended. Throws FsSandboxError when outside the root.
 */
export async function assertInsideFsRoot(root: string, target: string): Promise<string> {
  const realRoot = await realpath(root).catch(() => resolve(root));
  const resolved = resolve(target);
  let ancestor = resolved;
  for (;;) {
    try {
      await realpath(ancestor);
      break;
    } catch {
      const parent = dirname(ancestor);
      if (parent === ancestor) {
        break;
      }
      ancestor = parent;
    }
  }
  const realAncestor = await realpath(ancestor).catch(() => ancestor);
  const tail = relative(ancestor, resolved);
  const finalPath = tail ? pathJoin(realAncestor, tail) : realAncestor;
  const rel = relative(realRoot, finalPath);
  if (rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel)) {
    throw new FsSandboxError(`Path is outside the sandbox: ${target}`);
  }
  return finalPath;
}

/**
 * Whether renaming `source` to `target` (same directory) would land on another entry. On a
 * case-insensitive filesystem `target` can be `source` itself under another spelling, which is
 * free; another hard link of the same file is not. Only the directory's listing tells the two
 * apart, and rename(2) does nothing for two links of one file. Throws when `source` is missing.
 */
export async function renameTargetTaken(source: string, target: string): Promise<boolean> {
  const from = await lstat(source);
  const existing = await lstat(target).catch(() => null);
  if (!existing) return false;
  if (existing.dev !== from.dev || existing.ino !== from.ino) return true;
  return (await readdir(dirname(target))).includes(basename(target));
}
