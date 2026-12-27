import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { write, int, pick } from "./lib.mjs";
const zones = ["UTC", "Europe/Madrid", "America/New_York", "Asia/Kolkata", "Australia/Lord_Howe", "America/Sao_Paulo"];
if (process.argv[2]) {
  const v = (n) => (Number.isNaN(n) ? null : n);
  const { strings, instants, walls } = JSON.parse(process.argv[2]);
  process.stdout.write(JSON.stringify({
    parse: strings.map((s) => v(Date.parse(s))),
    fields: instants.map((ms) => { const d = new Date(ms); return [d.getFullYear(), d.getMonth(), d.getDate(), d.getDay(), d.getHours(), d.getMinutes(), d.getSeconds(), d.getMilliseconds(), d.getTimezoneOffset()].map(v); }),
    local: walls.map(([y, mo, d, h, mi, s, ms]) => v(new Date(y, mo, d, h, mi, s, ms).getTime())),
    setHours: instants.map((ms) => v(new Date(ms).setHours(4, 30, 0, 0))),
    setDate: instants.map((ms) => { const d = new Date(ms); return v(d.setDate(d.getDate() + 1)); }),
  }));
  process.exit(0);
}
const strings = ["", "2026", "2026-1", "2026-01", "2026-01-02", "2026-13-01", "2026-02-30", "2026-02-31T00:00:00Z", "2026-01-02T03:04", "2026-01-02T03:04Z", "2026-01-02T03:04:05", "2026-01-02T03:04:05Z", "2026-01-02T03:04:05.6Z", "2026-01-02T03:04:05.678901234Z", "2026-01-02T03:04:05.1234567890123Z", "2026-01-02T24:00:00Z", "2026-01-02T24:00:01Z", "2026-01-02T25:00Z", "2026-01-02T03:04:05+02:00", "2026-01-02T03:04:05+0200", "2026-01-02T03:04:05-0330", "2026-01-02T03:04:05+02", "2026-01-02 03:04:05", "2026-01-02 03:04:05Z", "2026-01-02 03:04:05 UTC", "2026-01-02 03:04:05.123", "2026-01-02 03:04:05.123456", "2026-01-02 03:04:05 +0200", "2026-01-02 03:04:05+00", "2026-01-02 03:04:05 +0000 UTC", "2026/01/02", "2026/1/2 3:04 PM", "1/2/2026", "13/2/2026", "1/2/26", "1/2/70", "Jan 2 2026", "Jan 2, 2026", "2 Jan 2026", "January 2, 2026 3:04 pm", "Tue, 15 Nov 1994 08:12:31 GMT", "Tue, 15 Nov 1994 08:12:31 +0100", "Tuesday, 15-Nov-94 08:12:31 GMT", "Tue Nov 15 08:12:31 1994", "Tue Nov 15 1994 08:12:31 GMT+0100 (Central European Standard Time)", "Sat, 03 Oct 2026 04:05:06 PST", "12:30", "Jan 5", "Jan 2026", "2026 Jan 5", "+002026-01-02T00:00:00Z", "-000001-01-01T00:00:00Z", "-000000-01-01T00:00:00Z", "+275760-09-13T00:00:00.000Z", "+275760-09-13T00:00:00.001Z", "foo", "foo 2026", "foo2026", "2026 foo", "2026-01-02T", "2026-01-02t03:04:05z", "2026-01-02T03:04:05z", " 2026-01-02", "2026-01-02 ", "2026-01-02Z", "20260102", "1700000000", "1700000000000", "0", "1", "32", "99", "100", "12:30:60 Jan 1 2026", "Jan 1 2026 12:30 AM", "Jan 1 2026 12:30 PM", "Jan 1 2026 13:30 PM", "2026-1-2", "2026-01-02T3:04:05Z", "0001-01-01T00:00:00Z", "1969-12-31T23:59:59.999Z", "Oct 25 2026 02:30:00", "Mar 29 2026 02:30:00", "2026-03-29T02:30:00", "2026-10-25T02:30:00", "2026-11-01T01:30:00", "2026-03-08T02:30:00", "(comment) Jan 1 2026", "Jan 1 2026 (x (y) z) 10:00", "10::30 Jan 1 2026", "Thu, 01 Jan 1970 00:00:00 GMT+0200", "2026-06-01T00:00:00.000+00:00", "invalid date", "null", "NaN", "1994-11-15T08:12:31.000000Z", "Fri Oct  3 2026", "2026-W01-1", "3 oct. 2026", "Sept 3 2026"];
const bits = ["-", ":", " ", "T", "Z", "+", ".", "0", "1", "9", "PM", "am", "Jan", "GMT", "(", ")", ",", "/", "x", "EST"];
for (let i = 0; i < 1500; i++) {
  let s = pick(strings);
  for (let k = 1 + int(2); k > 0; k--) { const at = int(s.length + 1); s = pick([s.slice(0, at), s.slice(0, at) + pick(bits) + s.slice(at), s.slice(0, at) + s.slice(at + 1)]); }
  strings.push(s);
}
const instants = [0, -1, 1e12, 8.64e15, -8.64e15, -62135596800000, Date.UTC(2026, 2, 29, 0, 59, 59), Date.UTC(2026, 2, 29, 1), Date.UTC(2026, 9, 25, 0, 30), Date.UTC(2026, 9, 25, 1), Date.UTC(2050, 6, 1), Date.UTC(2080, 0, 1), Date.UTC(1900, 0, 1), ...Array.from({ length: 300 }, () => Math.floor((int(2 ** 31) - 2 ** 29) * 1700.7))];
const walls = [[2026, 2, 29, 2, 30, 0, 0], [2026, 9, 25, 2, 30, 0, 0], [99, 0, 1, 0, 0, 0, 0], [2026, 14, 40, 30, 70, 0, 0], [2026, 0, 0, 0, 0, 0, 0], ...Array.from({ length: 200 }, () => [1990 + int(60), int(12), 1 + int(31), int(24), int(60), int(60), int(1000)])];
const input = JSON.stringify({ strings, instants, walls });
const self = fileURLToPath(import.meta.url);
const byZone = Object.fromEntries(zones.map((TZ) => [TZ, JSON.parse(execFileSync(process.execPath, [self, input], { env: { ...process.env, TZ }, maxBuffer: 1e8 }))]));
const parsed = byZone.UTC.parse;
for (const z of zones.slice(1)) byZone[z].parse = byZone[z].parse.flatMap((v, i) => (v === parsed[i] ? [] : [[i, v]]));
write("date", { strings, instants, walls, byZone, iso: instants.map((ms) => { const d = new Date(ms); return [d.toISOString(), d.toUTCString(), d.getUTCDay()]; }) });
