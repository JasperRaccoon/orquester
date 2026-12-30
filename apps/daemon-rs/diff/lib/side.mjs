// One side of a scenario: a world, the daemon that runs in it, and the recording of what it did.
import { appendFileSync, existsSync, lstatSync, mkdirSync, readFileSync, readdirSync, readlinkSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { createWorld } from "./env.mjs";
import { DaemonProcess, descendantsOf, reapWorld, startTick } from "./proc.mjs";
import { exchange, freePort, openSocket, openStream, rawExchange } from "./net.mjs";
import { byName, distinct, substitute, unordered } from "./compare.mjs";
import { CHECKOUT, DIFF_DIR, daemonRequire } from "./paths.mjs";

export { byName, distinct, unordered };
export const PASSWORD = "correct-horse-battery";
/** bcrypt, cost 12, of PASSWORD: the daemon's own hash of it would cost each boot half a second. */
export const PASSWORD_HASH = "$2b$12$3dH0opHvjohH9FfsmGmaDuHj0/S1E3nSV2D7Uk4XRlPbxhKugzp9y";

/** Headers with nothing to compare: the clock and the connection's own management. */
const HIDDEN_HEADERS = new Set(["date", "connection", "keep-alive"]);
/** Bus events that background checks publish whenever they finish: their moment is no promise. */
const BACKGROUND_EVENTS = new Set(["daemon.heartbeat", "storage.changed", "agent.providers.changed", "agentProfile.changed"]);
/** The answer of an installed CLI to `--version`, which a start asks for in the background: often before a client can listen, after it when the CLI is slow. */
const foundVersion = ({ type, payload }) => type === "registry.changed" && payload.installState === "idle" && payload.version !== undefined;
const TEXT_LIMIT = 200_000;

/** What the agent host asks of the daemon and what background work writes to the journal, whenever it gets to it. */
const BACKGROUND_LINES = [/"url":"\/api\/(registry|agent\/providers|agent-accounts)"/, /Agent Profiles: prepared profile/, /replaying \d+ pending thread delete/];

/** Polls `check` until it is truthy and returns that value; only where the daemon offers no event to wait on. */
export async function until(what, check, { timeoutMs = 30_000, everyMs = 60 } = {}) {
  const deadline = Date.now() + timeoutMs;
  let last;
  for (;;) {
    last = await check();
    if (last) return last;
    if (Date.now() > deadline) throw new Error(`timed out waiting until ${what}`);
    await new Promise((resolve) => setTimeout(resolve, everyMs));
  }
}

/** A path as a step's name: without the ids the daemon chose, so both sides' steps have one name. */
export const pathName = (path, root) =>
  path.replaceAll(encodeURIComponent(root), "<ROOT>").replaceAll(root, "<ROOT>")
    .replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, "<id>")
    .replace(/(?<=\/boxes\/(?:byo\/)?|\/machines\/box%3A|\/desktops\/)[0-9a-f]{12}/g, "<id>")
    .replace(/(?<=\/desktops\/<id>\/apps\/)[0-9a-f]{8}/g, "<id>")
    .replace(/\borq_[\w-]{43}/g, "<token>")
    .replace(/\b[a-z]{2,4}_[A-Za-z0-9_-]{10,}/g, "<id>");

export class Side {
  constructor({ label, root, spec, scenario, guard }) {
    Object.assign(this, { label, root, spec, scenario, guard });
    this.steps = [];
    this.requests = [];
    /** What else was used, for coverage.mjs: `ws <path> > <type>`, `event <type>`, `tool <name> ok`, `block <type> <status>`. */
    this.uses = new Set();
    this.pairs = [];
    this.streams = [];
    this.token = null;
    this.outputs = [];
    this.world = createWorld(root, scenario.world ?? {}, guard);
    this.workspaces = join(this.world.home, "workspaces");
    this.daemonDir = join(this.world.appdir, "daemon");
    mkdirSync(this.workspaces, { recursive: true });
    mkdirSync(this.daemonDir, { recursive: true, mode: 0o700 });
  }

  // ---- recording -------------------------------------------------------------------------------

  record(step, value) { this.steps.push({ step, value: structuredClone(this.pickRecord ? this.pickRecord(step, value) : value) }); }

  /** Everything recorded, with this side's own directories, ports and secrets named. */
  recording() {
    const slug = (path) => path.replace(/[^a-zA-Z0-9]/g, "-");
    const pairs = [...this.pairs];
    const { root } = this;
    pairs.push([root, "<ROOT>"], [encodeURIComponent(root), "<ROOT%>"], [slug(root), "<ROOT->"], [Buffer.from(root).toString("base64url").slice(0, -2), "<ROOT64>"]);
    for (const path of [...this.spec.code, DIFF_DIR]) pairs.push([path, "<CODE>"]);
    if (this.port) pairs.push([`:${this.port}`, ":<PORT>"], [`port ${this.port}`, "port <PORT>"]);
    return this.steps.map(({ step, value }) => ({ step, value: substitute(value, pairs) }));
  }

  // ---- the daemon ------------------------------------------------------------------------------

  /** Writes a file of the appdir's `daemon/` (or an absolute path) before the start. */
  seed(path, content, mode) {
    const file = path.startsWith("/") ? path : join(this.daemonDir, path);
    mkdirSync(join(file, ".."), { recursive: true });
    const data = typeof content === "string" || Buffer.isBuffer(content) ? content : `${JSON.stringify(content, null, 2)}\n`;
    writeFileSync(file, data, mode === undefined ? undefined : { mode });
    return file;
  }

  /** Starts the daemon; `spec` runs another daemon on this appdir. */
  async start({ env = {}, spec = this.spec } = {}) {
    this.port ??= await freePort();
    if (this.over) throw new Error("the scenario is over: no daemon is started for it");
    this.spec = spec;
    if (!existsSync(join(this.daemonDir, "daemon.json"))) {
      this.seed("daemon.json", {
        version: 1,
        workspacesDir: "$userhome/workspaces",
        logsDir: "$appdir/daemon/logs",
        protectArchivedData: false,
        transports: { http: { enabled: true, host: "127.0.0.1", port: this.port, username: "mapacho", passwordHash: PASSWORD_HASH } }
      }, 0o600);
    }
    const argv = spec.argv(this.world.appdir);
    this.daemon = new DaemonProcess(argv, { env: { ...this.world.env, ...spec.env, ...env }, cwd: CHECKOUT });
    this.tcp = { port: this.port };
    this.unix = { socketPath: join(this.daemonDir, "daemon.sock") };
    await this.daemon.ready();
    if (!this.token) {
      const answer = await exchange(this.tcp, { method: "POST", path: "/api/auth/login", headers: { "content-type": "application/json", "user-agent": "diff" }, body: JSON.stringify({ username: "mapacho", password: PASSWORD, label: "diff" }) });
      if (answer.status !== 200) throw new Error(`login answered ${answer.status}: ${answer.body}`);
      this.token = JSON.parse(answer.body).token;
    }
    return this;
  }

  /** Stops the daemon and records how it ended; its tmux server and agent host stay, as in production. */
  async stop({ step = "daemon stops", signal = "SIGTERM" } = {}) {
    for (const stream of this.streams.splice(0)) stream.stop?.();
    await this.settle();
    // An agent host without tmux is a child whose environment is scrubbed: note it down while its parent lives.
    for (const pid of descendantsOf(this.daemon.pid)) this.remember(pid);
    const end = await this.daemon.stop(signal);
    this.outputs.push(this.daemon.output);
    if (step) this.record(step, end);
    return end;
  }

  /**
   * Waits until the daemon has nothing half written: stores are written behind the answers, and a
   * daemon that is told to stop drops what it had not written yet. That race is not a behaviour.
   */
  async settle({ quietMs = 300, timeoutMs = 6_000 } = {}) {
    const newest = (dir) => {
      let latest = 0;
      let entries = [];
      try { entries = readdirSync(dir, { withFileTypes: true }); } catch { return 0; }
      for (const entry of entries) {
        if (entry.name === "logs" || entry.isSymbolicLink()) continue;
        if (entry.name.endsWith(".tmp")) return Infinity;
        const path = join(dir, entry.name);
        if (entry.isDirectory()) latest = Math.max(latest, newest(path));
        else { try { latest = Math.max(latest, lstatSync(path).mtimeMs); } catch { return Infinity; } }
      }
      return latest;
    };
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline && Date.now() - newest(this.daemonDir) < quietMs) await new Promise((resolve) => setTimeout(resolve, 50));
  }

  async restart(options = {}) {
    await this.stop({ step: "daemon stops for a restart" });
    return this.start(options);
  }

  reap() { return reapWorld(this.root); }
  remember(pid) { const tick = startTick(pid); if (tick) appendFileSync(join(this.root, "pids"), `${pid} ${tick}\n`); }

  // ---- requests --------------------------------------------------------------------------------

  /**
   * One request. Recorded unless `quiet`. `via`: "tcp" (with the login's bearer) or "unix".
   * `json` is sent as JSON; `body` as it is. Returns `{ status, headers, body, json }`.
   */
  async call(method, path, { via = "tcp", json, body, headers = {}, auth = this.token, step, quiet = false, timeoutMs, pick, contentType } = {}) {
    const sent = { ...headers };
    let payload = body;
    if (json !== undefined) { payload = JSON.stringify(json); sent["content-type"] ??= "application/json"; }
    if (contentType) sent["content-type"] = contentType;
    if (payload !== undefined && sent["content-length"] === undefined && sent["transfer-encoding"] === undefined) sent["content-length"] = String(Buffer.byteLength(payload));
    if (via === "tcp" && auth) sent.authorization ??= `Bearer ${auth}`;
    const answer = await exchange(via === "unix" ? this.unix : this.tcp, { method, path, headers: sent, body: payload, timeoutMs });
    const result = { ...answer, json: undefined };
    if (/json/.test(answer.headers["content-type"] ?? "")) { try { result.json = JSON.parse(answer.body.toString("utf8")); } catch { /* recorded as text */ } }
    this.requests.push({ method, path: path.split("?")[0], status: answer.status, via });
    this.noteUses(path.split("?")[0], json, result);
    if (!quiet) this.record(step ?? `${via === "unix" ? "unix " : ""}${method} ${pathName(path, this.root)}`, this.describe(result, pick));
    return result;
  }

  /** The tool an MCP answer is of, and the blocks a run went through. */
  noteUses(path, sent, answer) {
    if (path === "/mcp" && sent?.method === "tools/call") {
      const text = answer.json ? "" : answer.body.toString("utf8").split("\n").find((line) => line.startsWith("data: "))?.slice(6);
      let message = answer.json;
      try { message ??= JSON.parse(text); } catch { return; }
      this.uses.add(`tool ${sent.params?.name} ${message?.result && !message.result.isError ? "ok" : "refused"}`);
    }
    const run = /^\/api\/workflow-runs\/[^/]+$/.test(path) ? answer.json?.run : undefined;
    if (!run) return;
    this.uses.add(`block trigger.${run.trigger?.kind} fired`);
    for (const block of Object.values(run.blocks ?? run.nodes ?? {})) this.uses.add(`block ${block.type} ${block.status}`);
  }

  get(path, options) { return this.call("GET", path, options); }
  post(path, json, options) { return this.call("POST", path, { json, ...options }); }
  put(path, json, options) { return this.call("PUT", path, { json, ...options }); }
  patch(path, json, options) { return this.call("PATCH", path, { json, ...options }); }
  delete(path, options) { return this.call("DELETE", path, options); }

  /** Many requests in a row: `[method, path, json?, options?]`, each its own step. */
  async all(rows) {
    for (const [method, path, json, options] of rows) {
      const body = json === undefined ? "" : ` ${JSON.stringify(json).slice(0, 160)}`;
      await this.call(method, path, { json, step: `${options?.via === "unix" ? "unix " : ""}${method} ${pathName(path + body, this.root)}`, ...options });
    }
  }

  /** What of an answer is compared: status, headers, the body as JSON, text or a digest. */
  describe(answer, pick) {
    const headers = {};
    for (const name of Object.keys(answer.headers).sort()) {
      if (HIDDEN_HEADERS.has(name)) continue;
      // Lengths differ with the length of a path or a number: what matters is that it is the body's.
      headers[name] = name === "content-length" && answer.body.length > 0 && Number(answer.headers[name]) === answer.body.length ? "<body length>" : answer.headers[name];
    }
    const out = { status: answer.status, headers };
    if (answer.aborted) out.aborted = true;
    if (answer.json !== undefined) {
      const text = answer.body.toString("utf8");
      out.json = (pick ?? this.pick ?? ((json) => json))(structuredClone(answer.json));
      // Background work publishes too: how many events there were is timing.
      if (typeof out.json?.events?.seq === "number") out.json.events.seq = "<events so far>";
      if (JSON.stringify(answer.json) !== text) out.serialisation = "not JSON.stringify's";
    } else Object.assign(out, describeBytes(answer.body, answer.headers["content-type"]));
    return out;
  }

  /** Bytes no HTTP client would send; the answer is recorded as text, its Date line dropped. */
  async raw(step, bytes, { via = "tcp" } = {}) {
    const answer = await rawExchange(via === "unix" ? this.unix : this.tcp, bytes);
    this.record(step, answer.toString("latin1").replace(/^date: .*\r\n/im, ""));
    return answer;
  }

  // ---- streams ---------------------------------------------------------------------------------

  async stream(path, { via = "tcp", ...options } = {}) {
    const headers = { ...(via === "tcp" && this.token ? { authorization: `Bearer ${this.token}` } : {}), ...options.headers };
    const inbox = await openStream(via === "unix" ? this.unix : this.tcp, { ...options, path, headers });
    this.requests.push({ method: options.method ?? "GET", path: path.split("?")[0], status: inbox.response.status, via });
    this.streams.push(inbox);
    if (path.split("?")[0] === "/events") inbox.each((item) => { if (item?.type) this.uses.add(`event ${item.type}`); });
    return inbox;
  }

  /** The daemon's event bus, read from now on. */
  async events(query = "", options) {
    this.bus = await this.stream(`/events${query}`, options);
    return this.bus;
  }

  /** Waits for a bus event of `type` accepted by `match`; `from` is an index into the bus. */
  event(type, match = () => true, options = {}) {
    return this.bus.wait((item) => item.type === type && match(item.payload), { what: `the event ${type}`, ...options });
  }

  /** The bus events so far, by type, each type in its order; `drop` names types that are timing, `loose` those whose order is. */
  recordEvents(step, { drop = [], collapse = [], loose = [], from = 0 } = {}) {
    const byType = {};
    for (const item of this.bus.items.slice(from)) {
      if (BACKGROUND_EVENTS.has(item?.type) || drop.includes(item?.type) || foundVersion(item ?? {}) || this.dropEvent?.(item)) continue;
      const key = `${item?.channel} ${item?.type}`;
      (byType[key] ??= []).push(typeof item?.seq === "number" ? { ...item, seq: "<events so far>" } : item);
    }
    for (const key of Object.keys(byType)) if (collapse.includes(key.split(" ")[1])) byType[key] = distinct(byType[key]);
    for (const key of Object.keys(byType)) if (loose.includes(key.split(" ")[1])) byType[key] = unordered(byType[key]);
    this.record(step, Object.fromEntries(Object.keys(byType).sort().map((key) => [key, byType[key]])));
  }

  async socket(path, { via = "tcp", headers, protocols } = {}) {
    const inbox = await openSocket(via === "unix" ? this.unix : this.tcp, path, headers, protocols);
    this.requests.push({ method: "GET", path: path.split("?")[0], status: inbox.refused?.status ?? 101, via });
    const at = path.split("?")[0].split("/").slice(0, 2).join("/");
    const note = (way, data) => { try { const message = JSON.parse(data); this.uses.add(`ws ${at} ${way} ${message.t ?? message.type}`); } catch { /* not a message */ } };
    inbox.each((item) => (item.binary ? this.uses.add(`ws ${at} < binary`) : note("<", item.text)));
    const send = inbox.ws.send.bind(inbox.ws);
    inbox.ws.send = (data, ...rest) => { if (typeof data === "string") note(">", data); else this.uses.add(`ws ${at} > binary`); return send(data, ...rest); };
    this.streams.push(inbox);
    return inbox;
  }

  // ---- disk and logs ---------------------------------------------------------------------------

  /** A tree as a map of relative path to kind, mode and content. `skip` gets the relative path. */
  tree(dir, { skip = () => false, content = true } = {}) {
    const out = {};
    const walk = (at, prefix) => {
      let names;
      try { names = readdirSync(at).sort(); } catch (error) { out[prefix || "."] = { error: error.code }; return; }
      for (const name of names) {
        const relative = prefix ? `${prefix}/${name}` : name;
        if (skip(relative)) continue;
        const path = join(at, name);
        let info;
        try { info = lstatSync(path); } catch { continue; }
        const mode = (info.mode & 0o7777).toString(8);
        if (info.isSymbolicLink()) out[relative] = { link: readlinkSync(path) };
        else if (info.isDirectory()) { out[relative] = { dir: mode }; walk(path, relative); }
        else if (info.isSocket()) out[relative] = { socket: mode };
        else if (info.isFile()) out[relative] = { file: mode, ...(content ? (this.pickFile ?? ((_, entry) => entry))(relative, readForCompare(path)) : {}) };
        else out[relative] = { other: mode };
      }
    };
    walk(dir, "");
    return byName(out);
  }

  recordTree(step, dir, options) { this.record(step, this.tree(dir.startsWith("/") ? dir : join(this.world.appdir, dir), options)); }

  /** The whole appdir, without logs (compared by `recordLogs`), sockets and caches of volatile content. */
  recordAppdir(step = "appdir on disk", { skip = () => false, content = true } = {}) {
    this.namePrepared();
    this.recordTree(step, this.world.appdir, {
      content,
      skip: (path) => /^daemon\/logs\//.test(path) || /\.sock(\.lock)?$/.test(path) || /\.(sqlite|db)-(wal|shm)$/.test(path) || /\.lock$/.test(path) ||
        // Written when the agent host has looked at every CLI: before or after the daemon stops. `providers` records it.
        path === "daemon/agent/provider-snapshots.json" ||
        // The result of a background scan of every transcript under HOME, done or not when the daemon stops.
        // The usage ledger is fed by that scan; the chat scenarios ask for it and then record the file.
        path === "daemon/usage-tokens.json" || path === "daemon/usage-history.json" || this.skipFile?.(path) || skip(path)
    });
  }

  /** The folders of prepared Agent Profiles by the revision they hold: their own names are a hash, a time and a random part. */
  namePrepared() {
    const at = join(this.daemonDir, "session-profiles/prepared");
    const inside = (dir) => { try { return readdirSync(dir, { withFileTypes: true }).filter((entry) => entry.isDirectory()).map((entry) => join(dir, entry.name)); } catch { return []; } };
    for (const place of inside(at).flatMap(inside).flatMap(inside)) {
      const seen = {};
      for (const dir of inside(place).filter((path) => /\/v-[0-9a-f]{12}-\w{8}-[0-9a-f]{8}$/.test(path)).sort((a, b) => a.split("-").at(-2).localeCompare(b.split("-").at(-2)))) {
        let revision = "?";
        try { ({ revision } = JSON.parse(readFileSync(join(dir, "manifest.json"), "utf8"))); } catch { /* half made */ }
        seen[revision] = (seen[revision] ?? 0) + 1;
        this.pairs.push([dir.slice(dir.lastIndexOf("/") + 1), `<revision ${revision}${seen[revision] > 1 ? `, again ${seen[revision]}` : ""}>`]);
      }
    }
  }

  /** The request log (pino, `daemon/logs`) and the journal lines, each as a set of distinct lines. */
  recordLogs(step = "daemon log lines", { drop = [] } = {}) {
    const dir = join(this.daemonDir, "logs");
    const lines = [];
    for (const name of existsSync(dir) ? readdirSync(dir) : []) {
      if (!name.endsWith(".log")) continue;
      for (const line of readFileSync(join(dir, name), "utf8").split("\n").filter(Boolean)) {
        try {
          const { reqId, responseTime, hostname, time, pid, ...rest } = JSON.parse(line);
          if (typeof rest.err?.stack === "string") rest.err.stack = rest.err.stack.split("\n")[0];
          const kept = (this.logLine ?? ((entry) => entry))(rest);
          if (kept) lines.push({ ...kept, has: { reqId: typeof reqId, responseTime: typeof responseTime, hostname: typeof hostname, time: typeof time, pid: typeof pid } });
        } catch { lines.push(line); }
      }
    }
    const journal = [...this.outputs, this.daemon && !this.outputs.includes(this.daemon.output) ? this.daemon.output : ""].join("\n").split("\n")
      // A JavaScript stack and Node's own warnings are the runtime's, not the daemon's.
      .filter((line) => line.trim() !== "" && !/^\s+at |^\(node:\d+\)|^\(Use `node|^Node\.js v|^\s*[{}\]],?$/.test(line))
      .map((line) => line.replace(/\b\d+(\.\d+)?\s?(ms|s)\b/g, "<time>"))
      // The phases of a start run side by side and are listed as they end.
      .map((line) => line.replace(/^(\[boot\] ready in \S+ )\((.*)\)$/, (_, head, phases) => `${head}(${phases.split(", ").sort().join(", ")})`))
      .filter((line) => ![...drop, ...BACKGROUND_LINES].some((pattern) => pattern.test(line)));
    drop = [...drop, ...BACKGROUND_LINES];
    this.record(step, { requests: distinct(lines.filter((line) => !drop.some((pattern) => pattern.test(JSON.stringify(line))))), journal: distinct(journal) });
  }
}

export function describeBytes(body, type = "") {
  if (body.length === 0) return { body: "" };
  const text = body.toString("utf8");
  if (Buffer.from(text, "utf8").equals(body) && body.length <= TEXT_LIMIT) {
    if (/ndjson/.test(type)) return { lines: text.split("\n").map((line) => { try { return JSON.parse(line); } catch { return line; } }) };
    return { body: text };
  }
  return { bytes: body.length, sha256: createHash("sha256").update(body).digest("hex") };
}

/** A file's content the way it is compared: JSON and NDJSON parsed, SQLite as schema and counts. */
function readForCompare(path) {
  let body;
  try { body = readFileSync(path); } catch (error) { return { error: error.code }; }
  if (/\.(sqlite|db)$/.test(path) || body.subarray(0, 15).toString() === "SQLite format 3") return { sqlite: describeSqlite(path) };
  const text = body.toString("utf8");
  if (/\.(json|last-good)$/.test(path)) {
    try {
      const json = JSON.parse(text);
      // How many bytes a run's folder takes follows the length of its paths and numbers.
      if (/workflow-runs\/index\.json$/.test(path)) { for (const run of Object.values(json.runs ?? {})) run.size = "<size>"; json.runs = byName(json.runs ?? {}); return { json }; }
      const pretty = `${JSON.stringify(json, null, 2)}\n`;
      const layout = text === pretty ? "pretty+newline" : text === pretty.slice(0, -1) ? "pretty" : text === JSON.stringify(json) ? "compact" : text === `${JSON.stringify(json)}\n` ? "compact+newline" : "other";
      return { json, layout };
    } catch { /* as text */ }
  }
  if (/\.ndjson$/.test(path)) return { endsWithNewline: text.endsWith("\n") || text === "", ...describeBytes(Buffer.from(text.replace(/\n$/, "")), "ndjson") };
  return describeBytes(body);
}

function describeSqlite(path) {
  const Database = daemonRequire("better-sqlite3");
  let db;
  try {
    db = new Database(path, { readonly: true });
    const objects = db.prepare("SELECT type, name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name").all();
    const rows = {};
    for (const { type, name } of objects) {
      if (type !== "table") continue;
      try { rows[name] = db.prepare(`SELECT count(*) AS n FROM "${name}"`).get().n; } catch (error) { rows[name] = error.code; }
    }
    return { userVersion: db.pragma("user_version", { simple: true }), objects, rows };
  } catch (error) {
    return { error: error.code ?? String(error) };
  } finally {
    db?.close();
  }
}
