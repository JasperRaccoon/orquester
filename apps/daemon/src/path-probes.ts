import { promises as fs } from "node:fs";
import { isAbsolute, relative, sep } from "node:path";

// Called on `fs.promises`, whose methods a test can hold or count.

/** Whether something is at `path`, links followed; false for any error. */
export function exists(path: string): Promise<boolean> {
  return fs.stat(path).then(() => true, () => false);
}

/** `exists` without following a link: true for a dangling one. */
export function lexists(path: string): Promise<boolean> {
  return fs.lstat(path).then(() => true, () => false);
}

/** Whether `path` is a regular file, links followed; false for any error. */
export function isFile(path: string): Promise<boolean> {
  return fs.stat(path).then((info) => info.isFile(), () => false);
}

/** Whether `path` is `root` or below it, by their names alone: resolve links first where they matter. */
export function isInside(root: string, path: string): boolean {
  const rel = relative(root, path);
  return rel !== ".." && !rel.startsWith(`..${sep}`) && !isAbsolute(rel);
}
