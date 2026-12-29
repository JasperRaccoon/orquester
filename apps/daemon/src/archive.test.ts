import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { listArchiveEntries, onPath } from "./archive";

test("a compressed tar lists the files in it, not the inner tar", { skip: !onPath("tar") || !onPath("gzip") }, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "orq-archive-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  mkdirSync(join(dir, "pack"));
  writeFileSync(join(dir, "pack", "a file.txt"), "abc");
  for (const name of ["pack.tgz", "pack.tar.gz"]) {
    execFileSync("tar", ["-czf", name, "pack"], { cwd: dir });
    const { entries, reason } = await listArchiveEntries(join(dir, name));
    assert.deepEqual(entries, [{ name: "pack/", size: 0, dir: true }, { name: "pack/a file.txt", size: 3, dir: false }], reason);
  }
});
