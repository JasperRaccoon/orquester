// Runs process-scenarios.json with node:child_process: node process.mjs > ../golden/process.json
import * as cp from "node:child_process";
import { readFileSync } from "node:fs";
import { promisify } from "node:util";

const scenarios = JSON.parse(readFileSync(new URL("./process-scenarios.json", import.meta.url), "utf8"));

function shown(e) {
  const out = { name: e.name, message: e.message, code: e.code ?? null };
  for (const k of ["errno", "syscall", "path", "spawnargs", "killed", "signal", "cmd", "stdout", "stderr", "status"]) {
    if (e[k] !== undefined) out[k] = Buffer.isBuffer(e[k]) ? e[k].toString() : e[k];
  }
  if (e.cause) out.cause = `${e.cause.name}: ${e.cause.message}`;
  return out;
}
const fill = (s) => (typeof s === "object" && s?.repeat ? s.repeat[0].repeat(s.repeat[1]) : s);
function options(o = {}) {
  const out = { ...o };
  if (out.input !== undefined) out.input = fill(out.input);
  if (out.maxBuffer === "Infinity") out.maxBuffer = Infinity;
  return out;
}
const args = (s) => (s.args ?? []).map(fill);

function runSpawn(s) {
  return new Promise((resolve) => {
    const events = [];
    const o = options(s.options);
    let ac;
    if (s.abort) {
      ac = new AbortController();
      o.signal = ac.signal;
      if (s.abort === "before") ac.abort(new Error("why"));
    }
    let child;
    try {
      child = cp.spawn(s.file, args(s), o);
    } catch (e) {
      return resolve({ throws: shown(e) });
    }
    const atOnce = {
      pid: child.pid !== undefined, exitCode: child.exitCode, signalCode: child.signalCode, killed: child.killed,
      spawnfile: child.spawnfile, spawnargs: child.spawnargs, stdio: child.stdio?.map((x) => x !== null) ?? null,
    };
    let kills = [];
    const done = new Set();
    const act = (when) => {
      if (done.has(when)) return;
      done.add(when);
      if (s.kill?.on === when) kills.push(child.kill(s.kill.signal));
      if (s.abort === when) ac.abort(new Error("why"));
    };
    const output = {};
    child.on("spawn", () => { events.push(["spawn"]); act("spawn"); });
    child.on("error", (e) => events.push(["error", shown(e)]));
    child.on("exit", (code, signal) => events.push(["exit", code, signal]));
    for (const i of s.read ?? [1, 2]) {
      const stream = child.stdio?.[i];
      if (!stream) continue;
      output[i] = "";
      stream.setEncoding("utf8");
      stream.on("data", (d) => { output[i] += d; act("data"); });
    }
    child.stdin?.on("error", (e) => events.push(["stdin error", shown(e)]));
    if (s.stdin !== undefined) child.stdin.end(fill(s.stdin));
    for (const [i, text] of Object.entries(s.write ?? {})) child.stdio[i].end(text);
    child.on("close", (code, signal) => {
      events.push(["close", code, signal]);
      kills.push(child.kill());
      setImmediate(() => resolve({ atOnce, events, output, kills, exitCode: child.exitCode, signalCode: child.signalCode, killed: child.killed, stdinDestroyed: child.stdin?.destroyed ?? null }));
    });
  });
}
async function runExec(s) {
  const o = options(s.options);
  if (s.abort) {
    const ac = new AbortController();
    o.signal = ac.signal;
    if (s.abort === "before") ac.abort(new Error("why"));
    else setTimeout(() => ac.abort(new Error("why")), s.abort);
  }
  try {
    const p = s.kind === "exec" ? promisify(cp.exec)(s.file, o) : promisify(cp.execFile)(s.file, args(s), o);
    if (s.stdin !== undefined) p.child.stdin.end(fill(s.stdin));
    return { ok: await p };
  } catch (e) {
    return { error: shown(e) };
  }
}
function runSync(s) {
  const o = { encoding: "utf8", ...options(s.options) };
  try {
    if (s.kind === "execFileSync") return { ok: cp.execFileSync(s.file, args(s), o) };
    if (s.kind === "execSync") return { ok: cp.execSync(s.file, o) };
    const r = cp.spawnSync(s.file, args(s), o);
    return { pid: r.pid > 0, status: r.status, signal: r.signal, stdout: r.stdout ?? "", stderr: r.stderr ?? "", error: r.error ? shown(r.error) : null };
  } catch (e) {
    return { error: shown(e) };
  }
}

const out = {};
for (const s of scenarios) {
  out[s.name] = s.kind === "spawn" ? await runSpawn(s) : s.kind.endsWith("Sync") ? runSync(s) : await runExec(s);
}
const text = JSON.stringify(out, (k, v) => (typeof v === "string" && v.length > 2000 ? `${v.length}:${v.slice(0, 20)}` : v), 1);
process.stdout.write(`${text}\n`);
