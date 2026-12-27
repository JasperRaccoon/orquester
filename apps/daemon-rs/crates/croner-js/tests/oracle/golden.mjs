// Writes tests/golden/croner.json: what croner itself answers. TZ=Europe/Berlin node tests/oracle/golden.mjs
import fs from "node:fs";
import path from "node:path";
import { createRequire } from "node:module";
import { mock } from "node:test";

if (process.env.TZ !== "Europe/Berlin") throw new Error("run with TZ=Europe/Berlin");
const { Cron, CronPattern } = await import(createRequire(path.resolve(import.meta.dirname, "../../../../../daemon/package.json")).resolve("croner"));
// "Now" is at noon; tests/golden.rs starts its clock there too.
mock.timers.enable({ apis: ["Date"], now: Date.UTC(2026, 11, 25, 12, 0, 0) });

const attempt = (f) => {
  try { return { ok: f() }; } catch (error) { return { error: `${error.name}: ${error.message}` }; }
};
const ms = (date) => (date === null ? null : date.getTime());

// --- Patterns: the parsed fields, or the error -------------------------------------------------------------------
const patterns = [
  "* * * * *", "*/5 * * * *", "0 16 * * 1,5", "  0   16 * * 1-5 ", "0 0 L * *", "0 0 * * 5L", "0 0 * * FRI#2", "0 0 * * 5#2,1#L", "0 0 * * L", "0 0 LW * *", "0 0 lw * *", "0 0 15W * *", "0 0 1w,15W,31W * *",
  "0 0 W * *", "0 0 WL * *", "0 0 1,L * *", "0 0 L,1 * *", "0 0 ,L * *", "0 0 1-5W * *", "0 0 1W/2 * *", "0 0 1-10W/2 * *", "0 0 1 * 1W", "0 W * * *", "* * 1W * +5", "0 0 1 1 +MON", "0 0 1 1 +", "0 0 1 1 +*", "0 0 1 1 ++1",
  "? ? ? ? ?", "0 0 ? * 1", "0 0 1 * ?", "* * * * * ?", "0 0 * JAN-MAR,dec SUN", "0 0 * jan mon-sun", "0 0 * * sat-sun", "0 0 * * sun-tue", "0 0 * * 0-7", "0 0 * * 7", "0 0 * * 8", "0 0 * * 5-1", "0 0 * * mon#6", "0 0 * * mon#0",
  "0 0 * * mon#", "0 0 * * mon#2L", "0 0 * * mon#02", "0 0 * * #2", "0 0 * * 1#2#3", "0 0 * * 1-5#2", "0 0 * * 1-5/2#3", "0 0 * * 1-5L", "0 0 * * */2L", "0 0 * * 5#1-3", "0 0 * * 5#1/2", "0 0 1#2 * *", "0#1 * * * *", "0L * * * *", "0 0 * 1L *",
  "0-59/5 * * * *", "0-59/0 * * * *", "0-59/61 * * * *", "*/0 * * * *", "*/60 * * * *", "*/61 * * * *", "*/ * * * *", "/5 * * * *", "5/5 * * * *", "5/ * * * *", "*/5/5 * * * *", "1-5/a * * * *", "1-/5 * * * *", "-5/5 * * * *",
  "1- * * * *", "-1 * * * *", "- * * * *", "1-2-3 * * * *", "50-10 * * * *", "10-70 * * * *", "60 * * * *", "* 24 * * *", "* * 0 * *", "* * 32 * *", "* * * 0 *", "* * * 13 *", "99999999999999999999999 * * * *", "0-99999999999999999999999 * * * *",
  "1, * * * *", ",1 * * * *", ", * * * *", "1,,2 * * * *", "1*2 * * * *", "*1 * * * *", "** * * * *", "*,5 * * * *", "5,* * * * *", "1/2-3 * * * *", "a * * * *", "* * * foo *", "* * * * foo", "* * * * \u017fun", "* * * * mo", "1.5 * * * *", "\u0661 * * * *",
  "", " ", "*", "* * * *", "* * * * * * * *", "* * * * * *", "* * * * * * *", "0 0 0 1 1 * 2030", "0 0 0 1 1 * 2030-2040/3", "0 0 0 1 1 * 0", "0 0 0 1 1 * 10000", "0 0 0 1 1 * */2", "0 0 0 1 1 * 1-9999", "0 0 0 1 1 * 2030,2031,9999", "0 0 0 1 1 * L",
  "@yearly", "@annually", "@monthly", "@weekly", "@daily", "@midnight", "@hourly", " @DAILY ", "@Hourly", "@reboot", "@every", "@every 5m * * *", "* * * * * @", "0 0 * * *\u00a0", "\ufeff0 0 * * *", "0\t0\n*\r*\u2003*", "0 0 * * *\u0085",
  "0 0 \ufb02 * *", "0 0 1 * 1", "0 0 13 * 5", "0 0 13 * +5", "0 0 LW * 5", "0 0 L 2 +0", "0 0 5W * +1", "0 0 l * *", "0 0 * * l", "0 0 * * 5l", "0 0 5-L * *", "0 0 31L * *", "0 0 L-3 * *", "TUE * * * *", "* * * SUN *", "* * * janfeb *", "\ud83d\ude00 * * * *"
];
const optionSets = [{}, { mode: "5-part" }, { mode: "6-part" }, { mode: "7-part" }, { mode: "5-or-6-parts" }, { mode: "6-or-7-parts" }, { alternativeWeekdays: true }, { sloppyRanges: true }];
const runs = (values) => values.reduce((list, value, i) => { if (list.length && list.at(-1)[2] === value) list.at(-1)[1] = i; else list.push([i, i, value]); return list; }, []);
const parsed = [];
for (const pattern of patterns) for (const options of optionSets) {
  parsed.push([pattern, options, attempt(() => {
    const p = new CronPattern(pattern, undefined, options);
    return [p.pattern, ...[p.second, p.minute, p.hour, p.day, p.month, p.dayOfWeek, p.year, p.nearestWeekdays].map(runs), p.lastDayOfMonth, p.lastWeekday, p.starDOM, p.starDOW, p.starYear, p.useAndLogic];
  })]);
}

// --- Runs: next, previous, chains and matches --------------------------------------------------------------------
let seed = 42;
const next = () => (seed = (seed * 48271) % 2147483647) / 2147483647;
const pick = (list) => list[Math.floor(next() * list.length)];
const zones = [undefined, "UTC", "Europe/Madrid", "America/New_York", "America/Vancouver", "Australia/Lord_Howe", "Africa/Cairo", "Asia/Kolkata", "America/St_Johns", "Asia/Gaza", "Pacific/Apia", "+05:30", "america/santiago"];
const schedules = [
  "* * * * *", "*/15 * * * *", "0 * * * *", "30 */2 * * *", "0 16 * * *", "30 2 * * *", "30 1 * * *", "0 0 * * *", "0 3 * * *", "59 23 * * *", "0 16 * * 1,5", "0 9 1 * *", "0 9 31 * *", "0 0 L * *", "0 0 LW * *", "0 0 15W * *", "0 0 1W,31W * *",
  "0 0 * * 5L", "0 0 * * 1#1,3#5", "0 0 13 * 5", "0 0 13 * +5", "0 0 29 2 *", "0 0 29 2 1", "0 0 29 2 +1", "*/7 * * * * *", "30 0 12 * * *", "59 59 23 31 12 *", "0 0 0 1 1 * 2030", "0 0 0 29 2 * 2027-2050/3", "0 0 ? * 1", "0 0 L 2 +0", "0 0 5W * 1", "15,45 2-4 * 3,10,11 0",
  "0 2 * 3 *", "0 1-3 25-31 10 *", "@hourly", "@weekly", "0 0 31 1-12/2 *", "0 0 1 1 +7", "* * 31 * *", "0 0 30 4,6,9,11 *", "5 4 1-7 * +6"
];
const dst = ["2026-03-29T00:59:59.999Z", "2026-10-25T00:30:00Z", "2026-03-08T06:59:00Z", "2026-11-01T05:30:00.500Z", "2026-04-04T14:45:00Z", "2026-10-03T15:20:00Z", "2026-04-23T21:30:00Z", "2026-10-29T20:59:59Z", "2027-02-28T23:59:59Z", "2028-02-29T00:00:00Z", "2026-12-31T23:59:59.001Z", "2100-02-28T12:00:00Z", "1999-12-31T23:59:59Z"].map((t) => Date.parse(t));
const optionPool = [{}, {}, {}, { domAndDow: true }, { legacyMode: false }, { legacyMode: true, domAndDow: true }, { interval: 90 }, { interval: 3700.9 }, { dayOffset: -1 }, { dayOffset: 2.9 }, { alternativeWeekdays: true }, { maxRuns: 2 }, { maxRuns: 0 }];
const computed = [];
const answer = (pattern, options, at, count) => {
  const job = new Cron(pattern, { ...options, paused: true });
  const after = at + 1;
  return [
    ms(job.nextRun(new Date(at))), job.nextRuns(count, new Date(at)).map(ms), job.previousRuns(count, new Date(at)).map(ms), job.msToNext(new Date(after)),
    job.match(new Date(at)), ...job.nextRuns(1, new Date(at)).map((d) => job.match(d))
  ];
};
for (const pattern of schedules) for (let i = 0; i < 22; i += 1) {
  const zone = pick(zones);
  const options = { ...pick(optionPool), ...(zone === undefined ? (next() < 0.5 ? { utcOffset: pick([0, -90, 330, 870, 60.7]) } : {}) : { timezone: zone }) };
  const at = next() < 0.5 ? pick(dst) : Math.floor(Date.UTC(2026, 0, 1) + next() * 4 * 31556952000);
  computed.push([pattern, options, at, attempt(() => answer(pattern, options, at, 4))]);
}
// Every minute across the DST changes, each step from the last result, as the daemon's scheduler walks.
const walks = [];
for (const [zone, from] of [["Europe/Madrid", dst[0] - 3600000], ["Europe/Madrid", dst[1] - 7200000], ["America/New_York", dst[2] - 3600000], ["America/New_York", dst[3] - 7200000], ["Australia/Lord_Howe", dst[4] - 7200000], ["Australia/Lord_Howe", dst[5] - 3600000], ["Africa/Cairo", dst[6] - 3600000], ["Africa/Cairo", dst[7] - 3600000]]) {
  for (const pattern of ["*/10 * * * *", "0 * * * *", "30 */2 * * *", "30 2 * * *", "30 1 * * *", "15 0 * * *"]) {
    const job = new Cron(pattern, { timezone: zone, mode: "5-or-6-parts", paused: true });
    const steps = [];
    let cursor = from;
    for (let i = 0; i < 24; i += 1) { const run = job.nextRun(new Date(cursor)).getTime(); steps.push(run); cursor = run <= cursor ? cursor + 60000 : run; }
    walks.push([zone, pattern, from, steps]);
  }
}

// --- Cases by hand: [pattern, options, prev, method] ---------------------------------------------------------------
const special = [];
const at = Date.UTC(2026, 11, 25, 12, 0, 0);
const ask = (pattern, options, prev, method = "nextRuns") => special.push([pattern, options, prev, method, attempt(() => {
  const job = new Cron(pattern, { ...options });
  const from = typeof prev === "number" ? new Date(prev) : prev;
  if (method === "nextRuns" || method === "previousRuns") return job[method](3, from).map(ms);
  if (method === "nextRun") return ms(job.nextRun(from));
  if (method === "getOnce") return ms(job.getOnce());
  return job[method](from) ?? null;
})]);
for (const pattern of ["0 0 30 2 *", "0 0 31 2,4 *", "0 0 31 2,4,6 *", "0 0 31 2,4,6,9 *", "0 0 31 2,4,6,9,11 *", "0 0 0 30 2 * 5000-9999", "0 0 0 1 1 * 2020", "0 0 0 1 1 * 9999", "0 0 0 1 1 * 2999-3001", "0 0 0 31 2,4,6,9,11 * 2-2000", "0 0 0 30 2 * 1-2000", "0 0 0 30 2 * 1500-2000", "0 0 29 2 *", "0 0 0 1 1 * 99-101", "0 0 0 1 1 * 1-3", "0 0 29 2 +1#1", "0 0 30 1-2 1#5"]) {
  for (const timezone of ["UTC", "Europe/Madrid", undefined]) for (const method of ["nextRuns", "previousRuns"]) ask(pattern, { timezone }, at, method);
}
for (const timezone of ["Mars/Olympus", "", "GMT+5", "\u221205:00", "Factory", "UTC+1"]) ask("* * * * *", { timezone }, at);
for (const text of ["2026-12-25T12:00:00", "2026-12-25T12:00:00Z", "2026-12-25T12:00:00+02:00", "2026-12-25T12:00:00.250Z", "2026-12-25T12:00", "2026-03-29T02:30:00", "2026-10-25T02:30:00", "nonsense", "2026-13-01T00:00:00", ""]) {
  for (const options of [{}, { timezone: "America/New_York" }, { timezone: "UTC" }, { utcOffset: 120 }, { timezone: "Nope" }]) {
    ask("0 */6 * * *", options, text);
    ask("0 */6 * * *", options, text, "match");
    ask("0 */6 * * *", options, text, "previousRuns");
    ask("0 */6 * * *", options, text, "msToNext");
    if (text !== "") {
      ask(text.replace("nonsense", "non:sense"), options, at, "nextRuns");
      ask(text.replace("nonsense", "non:sense"), options, at + 7 * 86400000, "previousRuns");
      ask(text.replace("nonsense", "non:sense"), options, null, "getOnce");
      ask(text.replace("nonsense", "non:sense"), options, text, "match");
      ask("0 */6 * * *", { ...options, startAt: text }, at - 86400000);
      ask("0 */6 * * *", { ...options, startAt: text }, at + 86400000 * 2, "previousRuns");
      ask("0 */6 * * *", { ...options, stopAt: text }, at - 40000000);
      ask("0 */6 * * *", { ...options, stopAt: text }, at + 86400000 * 2, "previousRuns");
    }
  }
}
for (const interval of [0, 1, 59, 60, 61, 86400, 1e20, 1e21, 1e-7, -1, NaN, Infinity, 1.9]) for (const method of ["nextRuns", "previousRuns"]) ask("*/2 * * * *", { interval, timezone: "UTC" }, at, method);
for (const utcOffset of [0, 870, 871, -870, -871, NaN, 1.5]) ask("0 0 * * *", { utcOffset }, at);
for (const dayOffset of [NaN, 0, 1, -1.5, 1e12]) ask("0 0 * * *", { dayOffset, timezone: "UTC" }, at);
ask("0 0 * * *", { utcOffset: 60, timezone: "UTC" }, at);
ask("0 0 * * *", { utcOffset: 60, timezone: "" }, at);
ask("0 0 * * *", { interval: -1, utcOffset: 999 }, at);
ask("bad", { interval: -1 }, at);
ask("bad", { mode: "4-part" }, at);
for (const maxRuns of [0, 1, 2, 10, -1]) ask("0 0 * * *", { maxRuns }, at);

fs.writeFileSync(path.join(import.meta.dirname, "../golden/croner.json"), JSON.stringify({ parsed, computed, walks, special }));
