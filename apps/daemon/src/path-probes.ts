import { lstat, stat } from "node:fs/promises";
import { isAbsolute, relative, sep } from "node:path";

/** Whether something is at `path`, links followed; false for any error. */
export function exists(path: string): Promise<boolean> {
  return stat(path).then(() => true, () => false);
}

/** `exists` without following a link: true for a dangling one. */
export function lexists(path: string): Promise<boolean> {
  return lstat(path).then(() => true, () => false);
}

/** Whether `path` is a regular file, links followed; false for any error. */
export function isFile(path: string): Promise<boolean> {
  return stat(path).then((info) => info.isFile(), () => false);
}

/** Whether `path` is `root` or below it, by their names alone: resolve links first where they matter. */
export function isInside(root: string, path: string): boolean {
  const rel = relative(root, path);
  return rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel);
}
