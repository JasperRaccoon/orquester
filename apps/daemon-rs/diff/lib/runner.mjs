// Runs scenarios: every scenario once per side, at most `jobs` sides at a time, then compares.
import { existsSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { compareRecordings, printDiffs } from "./compare.mjs";
import { buildGuard, currentTicks } from "./env.mjs";
import { DIFF_DIR, RUNS, requireCheckout } from "./paths.mjs";
import { reapWorld, startTick } from "./proc.mjs";
import { Side } from "./side.mjs";

/** The longest unix socket path a world needs below its root, and the kernel's limit. */
const LONGEST_SOCKET = "/app/daemon/agent-host-99.foreign.sock".length;

export async function loadScenarios(only) {
  const dir = join(DIFF_DIR, "scenarios");
  const wanted = only?.length ? new Set(only) : null;
  const all = [];
  for (const file of readdirSync(dir).filter((name) => name.endsWith(".mjs")).sort()) {
    const module = await import(join(dir, file));
    for (const scenario of [module.default].flat()) all.push({ file: file.replace(/\.mjs$/, ""), ...scenario });
  }
  if (!wanted) return all;
  const chosen = all.filter((scenario) => wanted.has(scenario.name) || wanted.has(scenario.file));
  for (const name of wanted) if (!all.some((s) => s.name === name || s.file === name)) throw new Error(`no scenario "${name}" (have: ${all.map((s) => s.name).join(", ")})`);
  return chosen;
}

const alnum = "abcdefghijklmnopqrstuvwxyz0123456789";
const shortId = () => Array.from({ length: 4 }, () => alnum[Math.floor(Math.random() * alnum.length)]).join("");

/** Run directories whose harness is gone (it was killed): stop what they recorded, then delete them. */
export function sweepStaleRuns() {
  if (!existsSync(RUNS)) return;
  for (const name of readdirSync(RUNS)) {
    const dir = join(RUNS, name);
    const owner = join(dir, "harness");
    if (!existsSync(owner)) continue;
    const [pid, tick, kept] = readFileSync(owner, "utf8").trim().split(" ");
    if (startTick(pid) === tick) continue;
    for (const side of readdirSync(dir)) if (existsSync(join(dir, side, "app"))) reapWorld(join(dir, side));
    if (kept !== "keep") rmSync(dir, { recursive: true, force: true });
  }
}

export class Run {
  constructor({ jobs = 4, keep = false, verbose = false, timeoutMs = 170_000 } = {}) {
    requireCheckout();
    Object.assign(this, { jobs, keep, verbose, timeoutMs });
    mkdirSync(RUNS, { recursive: true, mode: 0o700 });
    sweepStaleRuns();
    do { this.id = shortId(); } while (existsSync(join(RUNS, this.id)));
    this.dir = join(RUNS, this.id);
    mkdirSync(this.dir, { mode: 0o700 });
    writeFileSync(join(this.dir, "harness"), `${process.pid} ${startTick(process.pid)}${keep ? " keep" : ""}\n`);
    if (Buffer.byteLength(join(this.dir, "00l")) + LONGEST_SOCKET >= 108) throw new Error(`unix socket paths below ${this.dir} would be too long`);
    this.guard = { library: buildGuard(), ticks: currentTicks() };
    this.sides = new Set();
    this.active = 0;
    this.queue = [];
    this.count = 0;
    const abort = (code) => () => { this.cleanup(); process.exit(code); };
    process.on("SIGINT", abort(130));
    process.on("SIGTERM", abort(143));
    process.on("SIGHUP", abort(129));
    process.on("uncaughtException", (error) => { console.error(error); abort(2)(); });
    process.on("exit", () => this.cleanup());
  }

  /** Stops every world still up. Idempotent and synchronous. */
  cleanup() {
    for (const side of this.sides) side.reap();
    this.sides.clear();
    if (!this.keep) rmSync(this.dir, { recursive: true, force: true });
  }

  async slot(work) {
    if (this.active >= this.jobs) await new Promise((resolve) => this.queue.push(resolve));
    this.active++;
    try { return await work(); } finally { this.active--; this.queue.shift()?.(); }
  }

  /** One scenario on one side: `{ recording, requests, error, leftovers }`. */
  async side(scenario, letter, spec, other) {
    return this.slot(async () => {
      const root = join(this.dir, `${String(scenario.index).padStart(2, "0")}${letter}`);
      const started = Date.now();
      const side = new Side({ label: letter === "l" ? "left" : "right", root, spec, scenario, guard: this.guard });
      Object.assign(side, { first: spec, other });
      this.sides.add(side);
      let error = null;
      let timer;
      try {
        const limit = new Promise((_, reject) => { timer = setTimeout(() => reject(new Error(`the scenario took longer than ${this.timeoutMs} ms`)), this.timeoutMs); });
        await Promise.race([scenario.run(side), limit]);
      } catch (thrown) {
        error = thrown;
      } finally {
        clearTimeout(timer);
        // A scenario that ran out of time goes on by itself: it must not start another daemon.
        side.over = true;
      }
      const output = [...side.outputs, side.daemon?.output ?? ""].join("\n");
      if (side.daemon) { for (const stream of side.streams.splice(0)) stream.stop?.(); await side.daemon.stop().catch(() => undefined); }
      const leftovers = side.reap();
      this.sides.delete(side);
      const guardLog = join(root, "guard.log");
      const refused = existsSync(guardLog) ? [...new Set(readFileSync(guardLog, "utf8").split("\n").filter(Boolean))].sort() : [];
      const recording = side.recording();
      if (this.keep) writeFileSync(join(root, "recording.json"), JSON.stringify(recording, null, 1));
      else rmSync(root, { recursive: true, force: true });
      return { recording, requests: side.requests, uses: side.uses, error, leftovers, refused, output, seconds: (Date.now() - started) / 1000 };
    });
  }

  /** One scenario on both sides, compared. */
  async scenario(scenario, left, right) {
    scenario.index = this.count++;
    const [l, r] = await Promise.all([this.side(scenario, "l", left, right), this.side(scenario, "r", right, left)]);
    const failed = compareRecordings(l.recording, r.recording);
    // A connection the guard refused on one side only is a difference in what the daemon reaches for.
    // The update check and the look for Tailscale run on timers of their own: a side may end before them.
    const outward = (side) => side.refused.filter((line) => !/^dns (localhost|api\.github\.com)|tailscaled\.sock$/.test(line));
    const reach = [...outward(l).filter((x) => !r.refused.includes(x)).map((x) => `only left: ${x}`), ...outward(r).filter((x) => !l.refused.includes(x)).map((x) => `only right: ${x}`)];
    return { name: scenario.name, left: l, right: r, failed, reach, steps: l.recording.length, ok: failed.length === 0 && reach.length === 0 && !l.error && !r.error };
  }
}

export function formatResult(result) {
  const { name, left, right, failed, reach, steps } = result;
  const time = `${left.seconds.toFixed(1)}s/${right.seconds.toFixed(1)}s`;
  const lines = [`${result.ok ? "same" : "DIFF"}  ${name}  ${steps} steps  ${time}`];
  for (const [label, side] of [["left", left], ["right", right]]) {
    if (side.error) lines.push(`  ${label} failed: ${side.error.message.split("\n").slice(0, 40).join("\n    ")}`, `    ${(side.error.stack ?? "").split("\n").filter((l) => /scenarios\//.test(l)).slice(0, 2).join("\n    ").trim()}`);
  }
  if (failed.length > 0) lines.push(printDiffs(failed));
  if (reach.length > 0) lines.push(`  reaches out differently: ${reach.join("; ")}`);
  return lines.join("\n");
}

