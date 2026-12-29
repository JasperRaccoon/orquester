// Writes tests/golden/*.json: what this Node says about zones, instants and local times.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { hostTimeZone, nameTimeZoneFile } from "../../../../../daemon/src/local-time-zone.ts";

const dir = path.join(import.meta.dirname, "../golden");
if (process.argv[2] === "system") {
  console.log(JSON.stringify([new Date(0).getTimezoneOffset() * -60, new Date(1.78e12).getTimezoneOffset() * -60, hostTimeZone()]));
  process.exit(0);
}
if (process.argv[2] === "local") {
  // new Date(local fields) under TZ, around every hour of the days that change offset, and at random.
  const rows = [];
  let seed = 7;
  const next = () => (seed = (seed * 48271) % 2147483647);
  let previous = new Date(2024, 0, 1).getTimezoneOffset();
  for (let day = 0; day < 365 * 5; day += 1) {
    const now = new Date(2024, 0, 1 + day).getTimezoneOffset();
    if (now !== previous) for (let q = -4; q < 100; q += 1) rows.push([Date.UTC(2024, 0, day, 0, q * 15), new Date(2024, 0, day, 0, q * 15).getTime()]);
    previous = now;
  }
  for (let i = 0; i < 50; i += 1) {
    const f = [1850 + (next() % 400), next() % 12, 1 + (next() % 28), next() % 24, next() % 60, next() % 60];
    rows.push([Date.UTC(...f), new Date(...f).getTime()]);
  }
  fs.writeFileSync(process.argv[3], JSON.stringify(rows));
  process.exit(0);
}

let seed = 1;
const next = () => (seed = (seed * 48271) % 2147483647);
const zones = [...new Set(fs.readFileSync(path.join(import.meta.dirname, "../../data/zones.txt"), "utf8").split("\n").filter((l) => l.startsWith("Z ")).map((l) => l.split(" ")[2]))];
const offsets = {};
for (const zone of zones) {
  const format = new Intl.DateTimeFormat("en-US", { timeZone: zone, hourCycle: "h23", year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric" });
  offsets[zone] = [];
  for (let i = 0; i < 30; i += 1) {
    const span = i < 5 ? [1700, 300] : i < 12 ? [1970, 56] : i < 26 ? [2026, 80] : [2100, 7000];
    const t = Math.floor(Date.UTC(span[0], 0, 1) / 1000 + (next() / 2147483647) * span[1] * 31556952);
    const m = /^(\d+)\/(\d+)\/(\d+), (\d+):(\d+):(\d+)$/.exec(format.format(t * 1000)).map(Number);
    offsets[zone].push([t, Date.UTC(m[3], m[1] - 1, m[2], m[4], m[5], m[6]) / 1000 - t]);
  }
}
fs.writeFileSync(path.join(dir, "offsets.json"), JSON.stringify(offsets));

const names = ["utc", "UTC", "europe/berlin", "EUROPE/KYIV", "EST", "PST", "JST", "CET", "US/Pacific-New", "SystemV/PST8", "Etc/GMT+5", "GMT0", "GMT+0", "Zulu",
  "+05:30", "+0530", "-08", "-00:00", "+00", "-0000", "-23:59", "+24:00", "+5:30", "+05:3", "+0560", "+05:30:10", "\u221205:00", "+", "-", "+ab", "",
  " ", "EST ", " UTC", "GMT+5", "UTC+1", "Factory", "posixrules", "localtime", "Etc/Unknown", "Mars/Olympus", "Europe", "Europe/", "europe\u00e9", "\u0131ran", "America/Argentina/Ushuaia"];
fs.writeFileSync(path.join(dir, "names.json"), JSON.stringify(names.map((name) => {
  try { return [name, new Intl.DateTimeFormat("en-US", { timeZone: name }).resolvedOptions().timeZone]; } catch (error) { return [name, null]; }
})));

const local = {};
for (const TZ of ["Europe/Berlin", "America/New_York", "America/Vancouver", "Africa/Cairo", "Africa/Casablanca", "Australia/Lord_Howe", "America/St_Johns", "Asia/Gaza", "Pacific/Apia", "Asia/Kolkata", "America/Santiago", "UTC"]) {
  const file = path.join(dir, "local.json");
  execFileSync(process.execPath, [import.meta.filename, "local", file], { env: { ...process.env, TZ } });
  local[TZ] = JSON.parse(fs.readFileSync(file, "utf8"));
}
fs.writeFileSync(path.join(dir, "local.json"), JSON.stringify(local));

// The process's zone for a TZ value, as the daemon hands it to Node (it names the zone of a file's path).
const named = (TZ) => { const env = { ...process.env, TZ }; nameTimeZoneFile(env); return env; };
fs.writeFileSync(path.join(dir, "system.json"), JSON.stringify([":Europe/Berlin", "asia/tokyo", "PST8PDT", "EST5EDT", "posix/Asia/Tokyo", "Bogus", "UTC", "",
  "Etc/GMT+5", "Etc/GMT-3", "GMT0", "UTC0", "JST-9", "EST5", "EST", "CET", "JST", "PST", "CST", "BRT3", "GMT-1", "GMT", "/usr/share/zoneinfo/Europe/Berlin", ":/usr/share/zoneinfo/Asia/Tokyo"].map((TZ) =>
  [TZ, ...JSON.parse(execFileSync(process.execPath, [import.meta.filename, "system"], { env: named(TZ) }))])));
