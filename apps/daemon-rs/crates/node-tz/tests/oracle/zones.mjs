// Writes data/zones.txt: every time zone this Node accepts, with its transitions, read out of Node's own ICU.
// Run with the Node version the daemon ships on: node tests/oracle/zones.mjs
//   T <version>
//   D <id> <initial offset s> <first rule transition>@<rule>|<rule> (or -) [<Δt base36>:<offset s> …]   offsets from UTC, Δt from the previous transition
//   Z <accepted name> <canonical name> <data id>
// A rule is one yearly transition kept forever after the listed ones: month,day,weekday,utc second of day,offset.
// It falls on the first `weekday` (0 = Sunday) on or after the 1st of `month` (0 = January) plus `day` days (may be negative).
import fs from "node:fs";
import path from "node:path";

const out = path.join(import.meta.dirname, "../../data/zones.txt");
const DAY = 86400;

// Candidate names: UTF-16 strings of the ICU data inside the node binary, plus the host's tzdata.
const candidates = new Set(["UTC", "GMT"]);
const bin = fs.readFileSync(process.execPath);
let run = "";
for (const start of [0, 1]) {
  for (let i = start; i + 1 < bin.length; i += 2) {
    const c = bin[i];
    const ok = bin[i + 1] === 0 && ((c >= 48 && c <= 57) || (c >= 65 && c <= 90) || (c >= 97 && c <= 122) || c === 47 || c === 95 || c === 43 || c === 45);
    if (ok) run += String.fromCharCode(c);
    else {
      // A string's neighbour in the pool can read as part of it: every suffix is a candidate.
      if (run.length >= 2 && run.length < 48) for (let k = 0; k < run.length - 1; k += 1) if (/[A-Z]/.test(run[k])) candidates.add(run.slice(k));
      run = "";
    }
  }
}
const walk = (dir, prefix) => {
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === "right" || entry.name === "posix") continue;
    if (entry.isDirectory()) walk(path.join(dir, entry.name), `${prefix}${entry.name}/`);
    else candidates.add(prefix + entry.name);
  }
};
if (fs.existsSync("/usr/share/zoneinfo")) walk("/usr/share/zoneinfo", "");
if (fs.existsSync("/usr/share/zoneinfo/tzdata.zi")) {
  for (const line of fs.readFileSync("/usr/share/zoneinfo/tzdata.zi", "utf8").split("\n")) if (/^[LZ] /.test(line)) for (const name of line.split(" ").slice(1, 3)) candidates.add(name);
}

const names = [];
const upper = new Set();
// Of names differing only in case, the one ICU spells comes first: `CET` and `NZ` in capitals, `Cuba` and `Europe/Berlin` not.
const order = (a, b) => (a.toUpperCase() < b.toUpperCase() ? -1 : a.toUpperCase() > b.toUpperCase() ? 1 : a < b === a.length > 3 ? 1 : -1);
for (const name of [...candidates].sort(order)) {
  if (/^[+-]/.test(name)) continue;
  try {
    const canonical = new Intl.DateTimeFormat("en-US", { timeZone: name }).resolvedOptions().timeZone;
    if (upper.has(name.toUpperCase())) continue; // names match case-insensitively
    upper.add(name.toUpperCase());
    names.push([name, canonical]);
  } catch {}
}

function offsets(zone) {
  const format = new Intl.DateTimeFormat("en-US", {
    timeZone: zone, hourCycle: "h23",
    year: "numeric", month: "numeric", day: "numeric", hour: "numeric", minute: "numeric", second: "numeric"
  });
  return (s) => {
    const m = /^(\d+)\/(\d+)\/(\d+), (\d+):(\d+):(\d+)$/.exec(format.format(s * 1000));
    return Date.UTC(+m[3], +m[1] - 1, +m[2], +m[4], +m[5], +m[6]) / 1000 - s;
  };
}

const T0 = Date.UTC(1800, 0, 1) / 1000;
const T1 = Date.UTC(2110, 0, 1) / 1000;
const T2 = Date.UTC(2580, 0, 1) / 1000;

function transitions(at, from, to, step) {
  const found = [];
  let prev = at(from);
  for (let t = from + step; t <= to; t += step) {
    const now = at(t);
    if (now === prev) continue;
    let lo = t - step, hi = t;
    while (hi - lo > 1) {
      const mid = Math.floor((lo + hi) / 2);
      if (at(mid) === prev) lo = mid; else hi = mid;
    }
    const after = at(hi);
    found.push([hi, after]);
    prev = after;
    t = after === now ? t : hi; // two changes in one step: go on from the first
  }
  return found;
}

/** The yearly rule every transition of `list` (one season) follows, or null. */
function ruleOf(list) {
  const weekday = new Date(list[0][0] * 1000).getUTCDay(), second = list[0][0] % DAY, offset = list[0][1];
  if (list.some(([t, o]) => new Date(t * 1000).getUTCDay() !== weekday || t % DAY !== second || o !== offset)) return null;
  for (const month of [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]) {
    const days = list.map(([t]) => Math.floor(t / DAY) - Date.UTC(new Date(t * 1000).getUTCFullYear(), month, 1) / 1000 / DAY);
    const min = Math.min(...days);
    if (Math.max(...days) - min === 6 && Math.abs(min) < 32) return [month, min, weekday, second, offset];
  }
  return null;
}
const ruleTime = ([month, day, weekday, second], year) => {
  const start = Date.UTC(year, month, 1 + day);
  return start / 1000 + ((weekday - new Date(start).getUTCDay() + 7) % 7) * DAY + second;
};

const byData = new Map();
const data = [];
const lines = [];
const canonicalData = new Map();
for (const [name, canonical] of names) {
  let id = canonicalData.get(canonical);
  if (id === undefined) {
    const at = offsets(canonical);
    const list = transitions(at, T0, T1, DAY);
    // A rule zone: transitions right up to the horizon.
    let rules = [];
    const late = list.filter(([t]) => t >= Date.UTC(2100, 0, 1) / 1000);
    let explicit = list;
    let ruleStart = 0;
    if (late.length > 0) {
      const seasons = new Map();
      for (const tr of transitions(at, Date.UTC(2100, 0, 1) / 1000, T2, 14 * DAY)) {
        seasons.set(tr[1], [...(seasons.get(tr[1]) ?? []), tr]);
      }
      rules = [...seasons.values()].map(ruleOf);
      if (rules.length !== 2 || rules.some((r) => r === null)) throw new Error(`${canonical}: no yearly rule ${JSON.stringify(rules)}`);
      const expected = [];
      for (let y = 1800; y < 2110; y += 1) for (const r of rules) expected.push([ruleTime(r, y), r[4]]);
      expected.sort((a, b) => a[0] - b[0]);
      let kept = 0;
      while (kept < list.length && JSON.stringify(expected.at(-1 - kept)) === JSON.stringify(list.at(-1 - kept))) kept += 1;
      explicit = list.slice(0, list.length - kept);
      ruleStart = list[list.length - kept][0];
    }
    let prev = T0;
    const body = [at(T0), rules.length ? `${ruleStart}@${rules.map((r) => r.join(",")).join("|")}` : "-", ...explicit.map(([t, o]) => { const s = `${(t - prev).toString(36)}:${o}`; prev = t; return s; })].join(" ");
    id = byData.get(body);
    if (id === undefined) { id = data.length; data.push(body); byData.set(body, id); }
    canonicalData.set(canonical, id);
  }
  lines.push(`Z ${name} ${canonical} ${id}`);
}
lines.sort();
fs.writeFileSync(out, [`T ${process.versions.tz}`, ...data.map((d, i) => `D ${i} ${d}`), ...lines].join("\n") + "\n");
console.log(process.versions.tz, names.length, "names", data.length, "zones", fs.statSync(out).size, "bytes");
