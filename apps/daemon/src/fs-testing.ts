import { mkdir, mkdtemp, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, relative } from "node:path";
import type { TestContext } from "node:test";

/** Writes a test's file, its directories made. */
export async function write(path: string, data: string | Uint8Array = ""): Promise<void> {
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, data);
}

/** A new directory by its real path, removed after the test. */
export async function tempDir(t: Pick<TestContext, "after">): Promise<string> {
  const dir = await realpath(await mkdtemp(join(tmpdir(), "orq-test-")));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return dir;
}

/** Every entry under `dir`, by name, a directory before what it holds: `/` ends a directory, ` ->` a symbolic link. */
export async function tree(dir: string): Promise<string[]> {
  const out: string[] = [];
  const walk = async (path: string): Promise<void> => {
    for (const entry of (await readdir(path, { withFileTypes: true })).sort((a, b) => a.name.localeCompare(b.name))) {
      const full = join(path, entry.name);
      out.push(relative(dir, full) + (entry.isDirectory() ? "/" : entry.isSymbolicLink() ? " ->" : ""));
      if (entry.isDirectory()) await walk(full);
    }
  };
  await walk(dir);
  return out;
}
