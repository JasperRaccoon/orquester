import { mkdir, writeFile } from "node:fs/promises";
import { dirname } from "node:path";

/** Writes a test's file, its directories made. */
export async function write(path: string, data: string | Uint8Array = ""): Promise<void> {
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, data);
}
