// How node:readline cuts random chunks into lines, run on Node: node readline.mjs [count] [output] [seed]
import fs from "node:fs";
import { createInterface } from "node:readline";
import { PassThrough } from "node:stream";
import { fileURLToPath } from "node:url";

let seed = Number(process.argv[4] ?? 5);
const rnd = (n) => { seed = (Math.imul(seed, 1103515245) + 12345) >>> 0; return (seed >>> 8) % n; };
const pick = (a) => a[rnd(a.length)];
const PARTS = ["\n", "\n", "\n", "\r\n", "\r\n", "\r", "\u2028", "\u2029", "", "a", "line", "é", "€", "🙂", "\t x ", "\u0085", "\v\f", "\ufeff", "\u2027", { bad: "ff" }, { bad: "e280" }, { bad: "f09f" }];

function scenario() {
  const all = Buffer.concat(Array.from({ length: rnd(14) }, () => pick(PARTS)).map((p) => (p.bad ? Buffer.from(p.bad, "hex") : Buffer.from(p))));
  const steps = [];
  for (let at = 0; at < all.length;) {
    const n = pick([1, 1, 2, 3, 8, 40]);
    steps.push(all.subarray(at, (at += n)).toString("hex"));
    if (rnd(6) === 0) steps.push(pick([60, 60, 130, 250]));
  }
  // What to do at the nth line.
  const act = rnd(3) ? null : [rnd(3), pick(["close", "pause", "destroy", "fail"])];
  return { crlfDelay: pick([null, null, 0, 200, "Infinity"]), steps, act, iterate: rnd(3) === 0, last: pick(["end", "end", "end", "destroy", "fail", "close"]) };
}
async function run(s) {
  const input = new PassThrough(), log = [];
  input.on("error", () => {});
  const rl = createInterface({ input, crlfDelay: s.crlfDelay === "Infinity" ? Infinity : s.crlfDelay ?? undefined });
  const doIt = (act) => {
    if (act === "close") rl.close();
    else if (act === "pause") { rl.pause(); setTimeout(() => rl.closed || rl.resume(), 20); }
    else if (act === "destroy") input.destroy();
    else if (act === "fail") input.destroy(new Error("broken"));
    else input.end();
  };
  let n = 0;
  rl.on("line", (l) => { log.push(l); if (s.act && n++ === s.act[0]) doIt(s.act[1]); });
  rl.on("close", () => log.push(["close"]));
  rl.on("error", (e) => log.push(["error", e.message]));
  const got = [];
  let over = !s.iterate;
  if (s.iterate) void (async () => {
    try { for await (const l of rl) got.push(l); got.push(["done"]); } catch (e) { got.push(["error", e.message]); }
    over = true;
  })();
  for (const step of s.steps) {
    if (typeof step === "number") await new Promise((r) => setTimeout(r, step));
    else { if (!input.writableEnded && !input.destroyed) input.write(Buffer.from(step, "hex")); await new Promise((r) => setImmediate(r)); }
  }
  doIt(s.last);
  await new Promise((r) => setTimeout(r, 60));
  return [log, got, over, rl.closed === true];
}
const all = Array.from({ length: Number(process.argv[2] ?? 400) }, scenario);
const out = [];
for (let i = 0; i < all.length; i += 200) out.push(...await Promise.all(all.slice(i, i + 200).map(async (s) => [s, await run(s)])));
fs.writeFileSync(process.argv[3] ?? fileURLToPath(new URL("../golden/readline.json", import.meta.url)), JSON.stringify(out).replaceAll("],[{", "],\n[{") + "\n");
