import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { nameTimeZoneFile } from "./local-time-zone.ts";

test("a TZ that is a zone file's path becomes the zone's name; any other stays", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-zone-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await mkdir(join(dir, "zoneinfo", "posix", "Europe"), { recursive: true });
  await mkdir(join(dir, "zoneinfo", "Europe"));
  for (const file of ["zoneinfo/Europe/Berlin", "zoneinfo/posix/Europe/Paris", "copy"]) await writeFile(join(dir, file), "TZif");
  const localtime = join(dir, "localtime");
  await symlink(join(dir, "zoneinfo", "Europe", "Berlin"), localtime);
  for (const [tz, named] of [
    [`:${localtime}`, "Europe/Berlin"],
    [localtime, "Europe/Berlin"],
    [join(dir, "zoneinfo", "posix", "Europe", "Paris"), "Europe/Paris"],
    [join(dir, "copy"), join(dir, "copy")],
    [`:${join(dir, "gone")}`, `:${join(dir, "gone")}`],
    [":Asia/Tokyo", ":Asia/Tokyo"],
    ["", ""],
    [undefined, undefined]
  ]) {
    const env = { TZ: tz };
    nameTimeZoneFile(env);
    assert.equal(env.TZ, named);
  }
});
