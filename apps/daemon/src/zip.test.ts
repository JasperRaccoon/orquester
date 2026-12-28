import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { listArchiveEntries, onPath } from "./archive";
import { zipArgv } from "./zip";

for (const kind of ["bsdtar", "zip", "7z"] as const) {
  test(`${kind} zips a folder whose name looks like an argument, and nothing else`, { skip: !onPath(kind) }, async (t) => {
    const dir = mkdtempSync(join(tmpdir(), "orq-zip-"));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    writeFileSync(join(dir, "outside"), "not in the folder");
    writeFileSync(join(dir, "list"), "outside\n");
    for (const name of ["plain", "@types", "-Tlist", "pl*n"]) {
      mkdirSync(join(dir, name));
      writeFileSync(join(dir, name, "a.txt"), "a");
      const zip = join(dir, "out.zip");
      writeFileSync(zip, execFileSync(kind, zipArgv(kind, name), { cwd: dir, stdio: ["ignore", "pipe", "ignore"] }));
      const { entries, reason } = await listArchiveEntries(zip);
      const files = entries.filter((entry) => !entry.dir).map((entry) => entry.name);
      assert.deepEqual(files, [`${name}/a.txt`], reason);
    }
  });
}
