// Driving an agent chat whose CLI is one of `fakes/`.
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { distinct, until } from "./side.mjs";

export const MODELS = { claude: "sonnet", codex: "gpt-5.5", opencode: "fake/one", grok: "grok-4.6" };

/** Lets a fake that waits at `do: gate <name>` go on. */
export const openGate = (d, name) => writeFileSync(join(d.root, "fake", `open-${name}`), "");
export const atGate = (d, name) => until(`a fake waits at the gate ${name}`, () => {
  const file = join(d.root, "fake", "waiting");
  return existsSync(file) && readFileSync(file, "utf8").split("\n").includes(name);
});

/** Rows other processes write beside the conversation (checkpoints, hooks): after it, in their own order. */
const ASIDE = /^(checkpoint\.captured|hook\.)/;
function aside(rows) {
  const beside = (row) => ASIDE.test(row?.activityKind ?? row?.payload?.activity?.activityKind ?? "") || row?.type === "thread.turn-diff-completed";
  return rows.some(beside) ? [...rows.filter((row) => !beside(row)), ...rows.filter(beside)] : rows;
}

/**
 * What a chat's answers and files are compared on. How often a CLI's context use is asked for depends on
 * the clock, so those rows and the numbers that count events (`seq`) go; `recordLog` checks that the
 * numbers run without a gap, and the head still carries the last value.
 */
const CURSOR = /^(before|after|cursor|nextCursor)$/;
function cursorTimeless(text) {
  try {
    const cursor = JSON.parse(Buffer.from(text, "base64url").toString("utf8"));
    return typeof cursor?.s === "number" ? { cursor: { ...cursor, s: "<seq>" } } : text;
  } catch { return text; }
}

export function timeless(value) {
  if (Array.isArray(value)) return aside(value).filter((item) => (item?.payload?.activity?.activityKind ?? item?.activityKind ?? item?.item?.activityKind) !== "context-window.updated").map(timeless);
  if (value && typeof value === "object") return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, /^(seq|sequence|lastSeq|streamVersion|lastEventId|logBytes)$/i.test(key) && item !== null ? `<${key}>` : CURSOR.test(key) && typeof item === "string" ? cursorTimeless(item) : timeless(item)]));
  return value;
}

/** Compares this side's answers and files the way chats need it. */
export function forChats(d) {
  d.pick = timeless;
  // The daemon follows a chat from the event it last saw.
  d.logLine = (line) => {
    // The request log says so when the daemon was still answering a stream the client had left.
    if (line.msg === "stream closed prematurely") return null;
    if (line.req?.url) line.req.url = line.req.url.replace(/([?&]after=)\d+/, "$1<seq>");
    return line;
  };
  // The bus publishes a chat's state as often as it gets to look at it: only the ends are certain.
  d.dropEvent = (item) => ["session.activity", "session.updated", "push.notification"].includes(item?.type) || (item?.type === "agentChat.turn" && ["pending", "running"].includes(item.payload.state));
  // The push keys are made at the first notification, and whether one was due before the chat went on is timing.
  d.skipFile = (path) => path === "daemon/push.json";
  d.pickFile = (path, entry) => {
    if (/threads\/[^/]+\/raw\.ndjson$/.test(path)) return { raw: "the provider's frames, for diagnosis" };
    if (/threads\/[^/]+\/events\.ndjson$/.test(path)) return { log: "compared by recordLog" };
    if (/agent\/index\.sqlite$/.test(path)) { const { rows, ...rest } = entry.sqlite; return { sqlite: { ...rest, filled: Object.fromEntries(Object.entries(rows).map(([name, count]) => [name, count > 0])) } }; }
    return timeless(entry);
  };
}

/** Waits until the agent host has looked at this CLI (or found it missing). */
export const providerReady = (d, refId) => until(`the ${refId} probe is done`, async () => {
  const answer = await d.get("/api/agent/providers", { quiet: true });
  return answer.json?.providers?.find((row) => row.id === refId && !["unknown", "checking"].includes(row.status));
}, { everyMs: 250 });

/** A new chat's tab without its live summary: that is in the answer only when the first read of the thread was quicker. */
export const bare = ({ hasPendingApprovals, hasPendingUserInput, hasActionableProposedPlan, backgroundLiveness, latestTurn, chatSessionStatus, goal, activity, ...session }) => session;

/** The tool a `tool.updated` line is about. */
const updated = (line) => (line?.payload?.activity?.activityKind === "tool.updated" ? line.payload.activity.payload?.toolUseId : undefined);

export class Chat {
  constructor(d, session, refId) { Object.assign(this, { d, id: session?.id, refId, count: 0, seen: 0 }); this.at = `/api/sessions/${this.id}`; }

  static async open(d, refId, dir, { step = `create a ${refId} chat`, runtimeMode = "approval-required", ...body } = {}) {
    const { chat, ...rest } = body;
    const answer = await d.post("/api/sessions", { kind: "agent-chat", refId, projectPath: dir, chat: { modelSelection: { model: MODELS[refId] }, runtimeMode, ...chat }, ...rest }, {
      step,
      pick: bare
    });
    if (!answer.json?.id) throw new Error(`${step}: ${answer.status} ${answer.body}`);
    return new Chat(d, answer.json, refId);
  }

  /** Ids a client picks: the same on both sides. */
  commandId() { Chat.commands = (this.d.commands = (this.d.commands ?? 0) + 1); return `c0000000-0000-4000-8000-${String(this.d.commands).padStart(12, "0")}`; }

  command(name, body, options) { return this.d.post(`${this.at}/${name}`, { commandId: this.commandId(), ...body }, { step: `${this.refId}: ${name} ${JSON.stringify(body).slice(0, 100)}`.replaceAll(this.d.root, "<ROOT>").replace(/[0-9a-f]{8}-[0-9a-f-]{27}|(per|que)_[0-9a-zA-Z]+/g, "<id>"), ...options }); }

  /** Sends `input` and returns once the turn has started. */
  send(input, body, options) { this.from = this.d.bus.items.length; return this.command("turn", { input, ...body }, options); }

  /** Resolves with the bus event of this chat's turn reaching an end. */
  async turnEnds(what = "the turn to end") {
    return this.d.event("agentChat.turn", (payload) => payload.id === this.id && !["running", "pending"].includes(payload.state), { from: this.from, what, timeoutMs: 45_000 });
  }

  async ask(input, body, options) { await this.send(input, body, options); return this.turnEnds(`the end of "${input}"`); }

  /** The approval or question that is open now. */
  async pending(kind = "approval") {
    return (await this.d.event("agentChat.pending", (payload) => payload.id === this.id && payload.kind === kind && payload.open, { from: this.from, what: `a pending ${kind}` })).payload;
  }

  /** No turn is running, and what follows a turn (its checkpoint, a title) is written too. */
  async idle() {
    let seq = -1;
    let since = 0;
    await until("the chat is idle", async () => {
      const thread = (await this.d.get(`${this.at}/thread`, { quiet: true })).json?.thread;
      if (!thread || thread.turns.some((turn) => ["running", "pending"].includes(turn.state)) || ["starting", "running"].includes(thread.head.session?.status)) return false;
      if (thread.seq !== seq) { seq = thread.seq; since = Date.now(); }
      const count = thread.turns.at(-1)?.turnCount ?? null;
      const captured = thread.turns.length === 0 || (count !== null && thread.items.some((item) => item.activityKind === "checkpoint.captured" && item.payload?.turnCount === count));
      const last = thread.turns.at(-1);
      const row = (await this.d.get("/api/sessions", { quiet: true })).json?.find((session) => session.id === this.id)?.latestTurn;
      const listed = !last || (row?.turnId === last.turnId && row.state === last.state);
      return Date.now() - since > (captured && listed ? 250 : 3_000);
    });
  }

  /** Closes the tab and waits until the agent host has dropped the thread. */
  async close(options) {
    const dir = join(this.d.daemonDir, "agent", "threads", this.id);
    await this.d.delete(this.at, options);
    await until("the thread's folder is gone", () => !existsSync(dir));
  }

  /** Resolves when the chat holds an activity of this kind; for what no turn event announces. */
  shows(kind, count = 1) {
    return until(`the chat shows ${count} ${kind}`, async () => {
      const items = (await this.d.get(`${this.at}/thread`, { quiet: true })).json?.thread.items ?? [];
      return items.filter((item) => item.activityKind === kind && item.payload?.state !== "compacting").length >= count;
    });
  }

  /** The chat as a client reads it, and its log on disk. */
  async record(step) {
    await this.idle();
    await this.d.settle();
    await this.d.get(`${this.at}/thread`, { step: `${step}: the thread` });
  }

  /** Runs one `do:` line in its own turn, accepting what it asks approval for, and records the chat after it. */
  async act(what, body) {
    await this.send(`do: ${what}`, body);
    const answered = new Set();
    for (;;) {
      const { payload, type } = await this.d.bus.wait((item) => item.payload?.id === this.id &&
        ((item.type === "agentChat.turn" && !["running", "pending"].includes(item.payload.state)) ||
          (item.type === "agentChat.pending" && item.payload.open && !answered.has(item.payload.requestId))), { from: this.from, what: `the end of "${what}"`, timeoutMs: 45_000 });
      if (type === "agentChat.turn") break;
      answered.add(payload.requestId);
      await this.command("approval", { requestId: payload.requestId, decision: "accept" });
    }
    await this.record(what);
  }

  /** Starts a turn that asks something, answers with `reply(pending)` and records the chat after it. */
  async answering(what, kind, reply, body) {
    await this.send(`do: ${what}`, body);
    const { requestId } = await this.pending(kind);
    if (!requestId) throw new Error(`no request id in the pending ${kind}`);
    await reply(requestId);
    await this.turnEnds(`the end of "${what}"`);
    await this.record(`${what}, answered`);
  }

  /** The pieces of one streamed message are cut by the clock, and so are a tool's updates: joined, they are what was said. */
  joined(lines) {
    const out = [];
    for (const line of lines) {
      const last = out.at(-1);
      if (line.type === "thread.message-sent" && last?.type === line.type && last.payload.messageId === line.payload.messageId && typeof line.payload.text === "string") {
        out[out.length - 1] = { ...line, payload: { ...last.payload, ...line.payload, text: last.payload.text + line.payload.text } };
      } else if (updated(line) && updated(line) === updated(last)) out[out.length - 1] = line;
      else out.push(line);
    }
    // What made the daemon write a message down (its timer or the next event) is timing.
    for (const line of out) if (line.type === "thread.message-sent") delete line.causationEventId;
    return out;
  }

  recordLog(step) {
    const dir = join(this.d.daemonDir, "agent", "threads", this.id);
    const lines = readFileSync(join(dir, "events.ndjson"), "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    const gaps = lines.filter((line, index) => index > 0 && line.seq !== undefined && line.seq !== lines[index - 1].seq + 1).length;
    this.d.record(`${step}: the event log`, {
      gaps,
      first: lines[0]?.seq,
      // The session's state is written both when a command is answered and when the CLI reports it, in
      // either order: its own sequence, without repeats, apart from what the conversation holds.
      sessions: lines.filter((line) => line.type === "thread.session-set").map((line) => line.payload.session.status).filter((status) => !["starting", "stopped"].includes(status)).filter((status, index, all) => status !== all[index - 1]),
      lines: this.joined(timeless(lines.filter((line) => line.type !== "thread.session-set")))
    });
  }
}

/**
 * What the daemon asked of a fake CLI: the distinct launches, each with what it was sent. How many
 * probes there are, and how often a chat's context use is asked for, depends on the clock.
 */
export function fakeLog(d, name) {
  const file = join(d.root, "fake", `${name}.ndjson`);
  // Ports the daemon picks at random are in arguments and in the address of its MCP endpoint.
  const text = existsSync(file) ? readFileSync(file, "utf8").replace(/(127\.0\.0\.1:|--port=)\d+/g, "$1<port>") : "";
  const launches = new Map();
  for (const line of text.split("\n").filter(Boolean)) {
    const { pid, launch, ...entry } = JSON.parse(line);
    if (launch) launches.set(pid, { launch, asked: [] });
    // OpenCode is asked whether it has a prompt only while its event stream has not said so.
    else if (!/get_context_usage/.test(line) && !/^GET \/session\/(status|[^/]+\/message\/[^/]+)$/.test(entry.call ?? "")) launches.get(pid).asked.push(entry);
  }
  // A probe asks several things at once and ends when it knows enough; a chat's own process is asked in turn.
  for (const entry of launches.values()) {
    if (entry.launch.cwd.startsWith(d.workspaces)) { entry.asked = abreast(entry.asked); continue; }
    delete entry.asked;
    // The agent profile runs a CLI in its own folder when that exists already.
    entry.launch.cwd = "<not a project>";
  }
  return distinct([...launches.values()]);
}

/** GETs that follow each other were sent at once, each on a connection of its own: in the order of their names. */
function abreast(asked) {
  const isGet = (entry) => entry?.call?.startsWith("GET ");
  const out = [];
  for (let i = 0; i < asked.length;) {
    let end = i + 1;
    while (isGet(asked[i]) && isGet(asked[end])) end++;
    out.push(...asked.slice(i, end).sort((a, b) => (isGet(a) ? a.call.localeCompare(b.call) : 0)));
    i = end;
  }
  return out;
}
