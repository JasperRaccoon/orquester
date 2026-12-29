import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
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
