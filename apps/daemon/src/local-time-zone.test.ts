import assert from "node:assert/strict";
import { copyFile, mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import { hostTimeZone, nameTimeZoneFile } from "./local-time-zone.ts";

test("a TZ that is a zone file's path becomes the zone's name; any other stays", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "orq-zone-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await mkdir(join(dir, "zoneinfo", "posix", "Europe"), { recursive: true });
  await mkdir(join(dir, "zoneinfo", "Europe"));
  for (const file of ["zoneinfo/Europe/Berlin", "zoneinfo/posix/Europe/Paris", "copy"]) await writeFile(join(dir, file), "TZif");
  const localtime = join(dir, "localtime");
  await symlink(join(dir, "zoneinfo", "Europe", "Berlin"), localtime);
  await copyFile("/usr/share/zoneinfo/Asia/Tokyo", join(dir, "tokyo"));
  for (const [tz, named] of [
    [`:${localtime}`, "Europe/Berlin"],
    [localtime, "Europe/Berlin"],
    [join(dir, "zoneinfo", "posix", "Europe", "Paris"), "Europe/Paris"],
    [join(dir, "copy"), join(dir, "copy")],
    [`:${join(dir, "tokyo")}`, "Asia/Tokyo"],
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

test("the host's zone is its name, else its offset", (t) => {
  const before = process.env.TZ;
  t.after(() => {
    if (before === undefined) delete process.env.TZ;
    else process.env.TZ = before;
  });
  for (const [tz, name] of [["America/New_York", "America/New_York"], ["JST-9", "+09:00"], ["BRT3", "-03:00"], ["GMT-1", "+01:00"], ["JST", "Asia/Tokyo"], ["", "UTC"], ["Bogus", "UTC"]] as const) {
    process.env.TZ = tz;
    assert.equal(hostTimeZone(), name, tz);
  }
});
