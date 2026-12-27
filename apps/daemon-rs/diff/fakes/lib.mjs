// What the four fake CLIs share: the log of what the daemon asked of them, the directives a prompt
// carries, and the recorded frames of apps/daemon/test/fixtures.
//
// A prompt says what the "model" does in its last line: `do: bash echo hi; write a.txt hello; say done`.
// Without one the fake answers `You said: <last line>`. The verbs are each fake's own, with one meaning:
//   say, think       text of the answer, of the reasoning
//   bash <command>   run it in the project (asks first, unless the session's mode allows it)
//   write <file> <text>   write a file (asks first, likewise)
//   ask              ask the user one question
//   plan <text>      propose a plan
//   todo             a list with one finished and one running item
//   job <what>       (claude) a command that runs until it is moved to the background and stopped
//   later <question> (codex) a question that does not hold the turn: the answer is a message
//   gate <name>      wait until the scenario opens the gate (`fakeGate`), so nothing depends on speed
//   wait             run until interrupted
//   limit, fail, die the plan's limit, a provider error, the process gone
//   tool <name> <json>    (grok) a call of the daemon's own MCP tools, as the chat's agent
//   app <text>       (grok) a call of an MCP server's tool that shows a page of its own
//   replay <NN>      a recorded capture, frame by frame
import { appendFileSync, existsSync, mkdirSync, readFileSync, readdirSync, watch } from "node:fs";
import { randomBytes, randomUUID } from "node:crypto";
import { join } from "node:path";
import { FIXTURES } from "../lib/paths.mjs";

const STATE = process.env.DIFF_FAKE_STATE;

/** Environment a launch is compared on; the harness's own guard is not the daemon's doing. */
const environment = () => Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(DIFF_|LD_PRELOAD$|_$|SHLVL$|OLDPWD$|PWD$)/.test(name)).sort());

export function recorder(name) {
  mkdirSync(STATE, { recursive: true });
  const file = join(STATE, `${name}.ndjson`);
  const log = (entry) => appendFileSync(file, `${JSON.stringify({ pid: process.pid, ...entry })}\n`);
  log({ launch: { argv: process.argv.slice(2), cwd: process.cwd(), env: environment() } });
  return log;
}

export function parsePrompt(text) {
  // The last line that says what to do; a workflow puts its own instructions around the prompt.
  const lines = text.trimEnd().split("\n");
  const last = lines.at(-1) ?? "";
  const match = /^do: (.*)$/.exec((lines.findLast((line) => line.startsWith("do: ")) ?? last).trim());
  if (!match) return [["say", `You said: ${last}`]];
  return match[1].split("; ").map((part) => {
    const at = part.indexOf(" ");
    return at < 0 ? [part, ""] : [part.slice(0, at), part.slice(at + 1)];
  });
}

export const splitFirst = (text) => {
  const at = text.indexOf(" ");
  return at < 0 ? [text, ""] : [text.slice(0, at), text.slice(at + 1)];
};

/** Resolves when the scenario has opened `name`, or when `cancelled` resolves. */
export function gate(name, cancelled = new Promise(() => undefined)) {
  mkdirSync(STATE, { recursive: true });
  appendFileSync(join(STATE, "waiting"), `${name}\n`);
  const file = `open-${name}`;
  return new Promise((resolve) => {
    const watcher = watch(STATE, () => check());
    const done = (how) => { watcher.close(); resolve(how); };
    const check = () => { if (existsSync(join(STATE, file))) done("open"); };
    cancelled.then(() => done("cancelled"));
    check();
  });
}

export function onLines(stream, handle, end) {
  let rest = "";
  stream.setEncoding("utf8");
  stream.on("data", (chunk) => {
    const lines = (rest + chunk).split("\n");
    rest = lines.pop();
    for (const line of lines) if (line.trim()) handle(JSON.parse(line));
  });
  stream.on("end", end ?? (() => process.exit(0)));
}

export const send = (frame) => process.stdout.write(`${JSON.stringify(frame)}\n`);

export const id = (prefix) => `${prefix}${randomBytes(12).toString("hex")}`;

export function fixture(family, number) {
  const dir = join(FIXTURES, family);
  const name = readdirSync(dir).find((file) => file.startsWith(`${number}-`) && file.endsWith(".ndjson"));
  if (!name) throw new Error(`no fixture ${family}/${number}`);
  return readFileSync(join(dir, name), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
}

const IDS = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}|\b(?:msg|toolu|req|call|item|prt|ses|rs|exec|fc|per|que|evt)_[A-Za-z0-9]{12,}/g;

/**
 * Rewrites a recorded value for this run: every id of the capture becomes a new one (one capture can
 * be played twice in a chat), `known` ones the run's own, and the capture's sandbox the real cwd.
 */
export function rewriter(known = {}) {
  const map = new Map(Object.entries(known).filter(([from]) => from && from !== "undefined"));
  const replace = (text) => {
    let out = text;
    for (const [from, to] of map) if (!from.match(IDS) && out.includes(from)) out = out.split(from).join(to);
    return out.replace(IDS, (found) => {
      if (!map.has(found)) map.set(found, /^[0-9a-f]{8}-/.test(found) ? randomUUID() : found.replace(/_.*/, `_${randomBytes(12).toString("hex")}`));
      return map.get(found);
    });
  };
  const rewrite = (value) => {
    if (typeof value === "string") return replace(value);
    if (Array.isArray(value)) return value.map(rewrite);
    if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [replace(key), rewrite(item)]));
    return value;
  };
  rewrite.set = (from, to) => { if (from) map.set(from, to); };
  return rewrite;
}
