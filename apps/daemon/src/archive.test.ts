import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { listArchiveEntries, onPath, parseArchiveListing } from "./archive";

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

test("bsdtar lists names as stored, also without a UTF-8 locale", { skip: !onPath("bsdtar") || !onPath("tar") || !onPath("gzip") }, async (t) => {
  const dir = mkdtempSync(join(tmpdir(), "orq-archive-"));
  const locale = process.env.LC_ALL;
  t.after(() => {
    if (locale === undefined) delete process.env.LC_ALL;
    else process.env.LC_ALL = locale;
    rmSync(dir, { recursive: true, force: true });
  });
  process.env.LC_ALL = "C";
  writeFileSync(join(dir, "é.txt"), "abc");
  // (pax: names marked as UTF-8, which bsdtar converts to its locale.)
  execFileSync("tar", ["--format=pax", "-czf", "names.tgz", "é.txt"], { cwd: dir });
  const { entries, reason } = await listArchiveEntries(join(dir, "names.tgz"));
  assert.deepEqual(entries, [{ name: "é.txt", size: 3, dir: false }], reason);
  // The escapes of a machine without that locale.
  const line = "-rw-r--r--  0 user group   3 Dec 29 10:10 d/\\303\\251 \\\\251.txt";
  assert.deepEqual(parseArchiveListing("bsdtar", line), [{ name: "d/é \\251.txt", size: 3, dir: false }]);
});
