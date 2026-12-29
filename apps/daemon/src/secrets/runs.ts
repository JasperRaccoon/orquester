// Secrets management — runs: a command started for an agent with secrets in its environment, on
// the Orquester host or on one of the owner's paired machines, followed in the background.
//
// - **What the command gets.** Each secret as an environment variable of its own name, beside the
//   run's plain variables (`secretRunEnvNameProblem` keeps out the ones that change which code
//   runs; a run without a card may set only the names its allowed command lists). Never an
//   argument, a file or a generated script: on a machine the values travel inside the exec request
//   over the box link (`BoxConnection.exec` `env`), as box_exec's environment does. A host run starts
//   bash without profile or rc files.
// - **What comes back.** The last `SECRET_RUN_OUTPUT_TAIL_BYTES` of stdout and stderr, kept raw in
//   memory and masked on every read: each value (and its trimmed form) — whole or inside a longer
//   base64 text, and its base64url, hex, URL and JSON spellings — reads `«secret:NAME»`; overlapping
//   matches merge. A cut tail drops its first bytes (a value cut there would leave a suffix), and a
//   running run holds back an end that could be the start of a value. Values are never logged,
//   persisted or broadcast; a run's record lives in memory only.
// - **Who sees a run.** Its own chat (and the owner).
// - **How it ends.** Exit, `cancel` (SIGTERM, SIGKILL after a grace period), its time limit (the
//   same), or `lost` when it cannot be followed. On the host a run is its own process group, and the
//   whole group is stopped when the run ends, however it ends — nothing it started keeps the
//   secrets. On a machine it is detached there: it survives a dropped link and is followed again from
//   the last byte seen; a stop sent while the link is down is sent again when it is back, and every
//   connect stops runs of an earlier daemon life (`srun_*` processes nobody follows).
// - **What this module does NOT decide.** Whether a command may run: the caller asks
//   `SecretsService.allows` (an agent's own run) or comes from an approved card (`approved`).

import { spawn, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import { realpath, stat } from "node:fs/promises";
import { isAbsolute, relative, resolve, sep } from "node:path";

import {
  secretCommandProblem,
  secretRunEnvNameProblem,
  SECRET_MIN_MASKED_LENGTH,
  SECRET_RUN_DEFAULT_TIMEOUT_MINUTES,
  SECRET_RUN_MAX_ENV,
  SECRET_RUN_MAX_ENV_VALUE_BYTES,
  SECRET_RUN_MAX_SECRETS,
  SECRET_RUN_MAX_TIMEOUT_MINUTES,
  SECRET_RUN_MAX_WAIT_MS,
  SECRET_RUN_OUTPUT_TAIL_BYTES,
  SECRET_RUNS_MAX_RUNNING_PER_CHAT,
  SECRET_NAME_PATTERN,
  type SecretRunShape,
  type SecretRunStatus,
  type SecretRunSummary
} from "@orquester/api";

import type { BoxConnection, BoxProcess } from "../boxes/contracts.ts";
import { SecretsError, type SecretsService } from "./service.ts";

/** How long a stopped run's processes get between SIGTERM and SIGKILL. */
const KILL_GRACE_MS = 10_000;
/** How often a stopped host group is looked at until it is empty. */
const GROUP_CHECK_MS = 250;
/** How long Orquester's stop waits for host runs to end on SIGTERM before SIGKILL. */
const SHUTDOWN_GRACE_MS = 1_500;
/** Finished runs kept for reading, per daemon, oldest dropped first. */
const FINISHED_RUNS_KEPT = 200;
/** How long a finished run stays readable. */
const FINISHED_RUN_TTL_MS = 24 * 60 * 60 * 1000;
/** A machine run whose link does not come back within this is `lost` (and stopped when it does come back). */
const RECONNECT_GRACE_MS = 10 * 60 * 1000;
/** Where a run's output streams may keep emitting after the exit: wait this long for them to end. */
const OUTPUT_DRAIN_MS = 2_000;
/** A machine that never reports a spawn is taken as started after this (the run then shows what happened). */
const SPAWN_REPORT_MS = 15_000;
/** Every run id: `srun_` + 16 base64url characters. Machine processes with it are this feature's. */
const RUN_ID_PREFIX = "srun_";

export const HOST_TARGET_NAME = "Orquester host";

export interface SecretRunsClock {
  now(): number;
  setTimer(run: () => void, ms: number): unknown;
  clearTimer(timer: unknown): void;
}

const SYSTEM_CLOCK: SecretRunsClock = {
  now: () => Date.now(),
  setTimer: (run, ms) => {
    const timer = setTimeout(run, ms);
    timer.unref?.();
    return timer;
  },
  clearTimer: (timer) => clearTimeout(timer as NodeJS.Timeout)
};

/** A machine a run may use now, or why not. */
export type SecretRunMachineLookup =
  | { ok: true; name: string; connection: BoxConnection }
  | { ok: false; status: number; code: "MACHINE_NOT_FOUND" | "MACHINE_UNAVAILABLE"; message: string };

export interface SecretRunMachinesPort {
  /** The machine as `threadId`'s agent may use it for commands (visible, Commands on, paired and connected). */
  forRun(machineId: string, threadId: string | null): SecretRunMachineLookup;
  /** A machine's name for display (any machine the owner has), or undefined. */
  name(machineId: string): string | undefined;
}

/** The box links, for stopping machine processes no run follows any more. */
export interface SecretRunLinks {
  /** The connected links now. */
  connected(): BoxConnection[];
  /** Called with each link when it connects. Returns the unsubscribe. */
  onConnect(listener: (connection: BoxConnection) => void): () => void;
}

export interface SecretRunsDeps {
  secrets: Pick<SecretsService, "resolveForRun" | "allows" | "rememberCommand" | "markUsed" | "resolveProjectPath">;
  machines: () => SecretRunMachinesPort | null;
  links?: SecretRunLinks;
  /** The environment a host run starts from (default: the daemon's, minus Orquester's own variables). */
  hostEnv?: () => NodeJS.ProcessEnv;
  /** The host shell (default `bash --noprofile --norc` when it exists, else `sh`). */
  hostShell?: () => Promise<{ command: string; args: (command: string) => string[] }>;
  clock?: SecretRunsClock;
  newId?: () => string;
  logger?: { warn(message: string): void };
}

/** A start, as an agent's tool asks it. */
export interface StartSecretRun {
  /** The chat asking; null for another caller. */
  threadId: string | null;
  /** The caller's project (stored spelling); null: no project (global secrets, machines only). */
  projectPath: string | null;
  body: unknown;
  /** The owner approved exactly this call on its card. */
  approved?: { remember: boolean };
}

interface Masker {
  mask(bytes: Buffer, running: boolean, cut: boolean): string;
}

interface Run {
  summary: Omit<SecretRunSummary, "output" | "outputBytes">;
  masker: Masker;
  chunks: Buffer[];
  held: number;
  total: number;
  running: boolean;
  waiters: Set<() => void>;
  stop: (signal: NodeJS.Signals) => void;
  /** Undoes listeners and timers. */
  dispose: () => void;
  finishedAtMs: number | null;
}

// ---------------------------------------------------------------------------
// Masking
// ---------------------------------------------------------------------------

/** The base64 characters that depend only on `bytes`, wherever they sit in a longer base64 text. */
function embeddedBase64(bytes: Buffer): string[] {
  const out: string[] = [];
  for (const shift of [0, 1, 2]) {
    const encoded = Buffer.concat([Buffer.alloc(shift), bytes]).toString("base64");
    // Characters before `first` mix in the bytes before the value; after `last`, the bytes after it.
    const first = [0, 2, 3][shift]!;
    const last = Math.floor((shift + bytes.length) / 3) * 4;
    const middle = encoded.slice(first, last);
    if (middle.length >= 8) out.push(middle, middle.replace(/\+/g, "-").replace(/\//g, "_"));
  }
  return out;
}

/** Every spelling of `value` a command might print it in. */
function spellings(value: string): string[] {
  const out = new Set<string>();
  const add = (text: string): void => {
    if (text.length >= SECRET_MIN_MASKED_LENGTH) out.add(text);
  };
  for (const form of new Set([value, value.trim()])) {
    if (form.length < SECRET_MIN_MASKED_LENGTH) continue;
    const bytes = Buffer.from(form, "utf8");
    add(form);
    add(bytes.toString("base64"));
    add(bytes.toString("base64").replace(/=+$/, ""));
    add(bytes.toString("base64url"));
    add(bytes.toString("hex"));
    add(bytes.toString("hex").toUpperCase());
    add(encodeURIComponent(form));
    add(JSON.stringify(form).slice(1, -1));
    for (const middle of embeddedBase64(bytes)) add(middle);
  }
  return [...out];
}

export function createMasker(values: Readonly<Record<string, string>>): Masker {
  const needles: { bytes: Buffer; name: string }[] = [];
  for (const name of Object.keys(values).sort()) {
    for (const spelling of spellings(values[name]!)) needles.push({ bytes: Buffer.from(spelling, "utf8"), name });
  }
  needles.sort((a, b) => b.bytes.length - a.bytes.length);
  const maxBytes = needles.reduce((max, needle) => Math.max(max, needle.bytes.length), 0);
  return {
    mask(bytes, running, cut) {
      const found: { start: number; end: number; name: string }[] = [];
      for (const needle of needles) {
        for (let at = bytes.indexOf(needle.bytes); at !== -1; at = bytes.indexOf(needle.bytes, at + 1)) {
          found.push({ start: at, end: at + needle.bytes.length, name: needle.name });
        }
      }
      found.sort((a, b) => a.start - b.start || b.end - a.end);
      // Overlapping matches merge: two values that share bytes are masked as one span.
      const spans: { start: number; end: number; name: string }[] = [];
      for (const match of found) {
        const last = spans.at(-1);
        if (last && match.start < last.end) last.end = Math.max(last.end, match.end);
        else spans.push({ ...match });
      }
      // A cut tail may begin inside a value: what could be the end of one is not shown.
      const from = cut ? Math.min(bytes.length, Math.max(0, maxBytes - 1)) : 0;
      // A running run's last bytes may be the start of a value whose rest has not arrived.
      let hold = 0;
      if (running) {
        for (const needle of needles) {
          for (let size = Math.min(needle.bytes.length - 1, bytes.length); size > hold; size -= 1) {
            if (bytes.subarray(bytes.length - size).equals(needle.bytes.subarray(0, size))) {
              hold = size;
              break;
            }
          }
        }
      }
      const to = Math.max(from, bytes.length - hold);
      // Only `from..to` is shown; a complete value reaching over either limit is masked whole, never cut.
      const parts: Buffer[] = [];
      let at = from;
      for (const span of spans) {
        if (span.end <= from || span.start >= to) continue;
        parts.push(bytes.subarray(at, Math.max(at, span.start)), Buffer.from(`«secret:${span.name}»`, "utf8"));
        at = span.end;
      }
      parts.push(bytes.subarray(at, Math.max(at, to)));
      let joined = Buffer.concat(parts);
      // A cut start may also be inside a UTF-8 character.
      if (cut) {
        let start = 0;
        while (start < joined.length && start < 3 && (joined[start]! & 0xc0) === 0x80) start += 1;
        joined = joined.subarray(start);
      }
      return joined.toString("utf8");
    }
  };
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

interface CheckedStart {
  names: string[];
  command: string;
  machineId: string | null;
  cwd: string | null;
  env: Record<string, string>;
  timeoutMinutes: number;
}

function invalid(message: string): SecretsError {
  return new SecretsError(400, "INVALID_REQUEST", message);
}

export function checkStart(body: unknown): CheckedStart {
  if (typeof body !== "object" || body === null || Array.isArray(body)) throw invalid("The request body must be a JSON object.");
  const fields = body as Record<string, unknown>;
  const secrets = fields.secrets;
  if (!Array.isArray(secrets) || secrets.length === 0) throw invalid("Name at least one secret.");
  if (secrets.length > SECRET_RUN_MAX_SECRETS) throw invalid(`A run receives at most ${SECRET_RUN_MAX_SECRETS} secrets.`);
  const names: string[] = [];
  for (const name of secrets) {
    if (typeof name !== "string" || !SECRET_NAME_PATTERN.test(name)) throw invalid("Each secret is named by its name (capital letters, digits and _).");
    if (!names.includes(name)) names.push(name);
  }
  if (typeof fields.command !== "string") throw invalid("command must be a string.");
  const commandProblem = secretCommandProblem(fields.command);
  if (commandProblem) throw invalid(commandProblem);
  const machineId = fields.machineId === undefined || fields.machineId === null ? null : fields.machineId;
  if (machineId !== null && (typeof machineId !== "string" || machineId.length === 0 || machineId.length > 200)) throw invalid("machineId must be a machine id, or null for the Orquester host.");
  const cwd = fields.cwd === undefined || fields.cwd === null || fields.cwd === "" ? null : fields.cwd;
  if (cwd !== null && (typeof cwd !== "string" || cwd.length > 4096 || /[\u0000]/.test(cwd))) throw invalid("cwd must be a path.");
  // A `..` would let a directory that matches an allowed one name any other.
  if (typeof cwd === "string" && cwd.split(/[\\/]/).includes("..")) throw invalid("cwd may not contain '..'.");
  const env: Record<string, string> = Object.create(null) as Record<string, string>;
  if (fields.env !== undefined && fields.env !== null) {
    if (typeof fields.env !== "object" || Array.isArray(fields.env)) throw invalid("env must be an object of names to values.");
    const entries = Object.entries(fields.env as Record<string, unknown>);
    if (entries.length > SECRET_RUN_MAX_ENV) throw invalid(`A run sets at most ${SECRET_RUN_MAX_ENV} plain variables.`);
    for (const [name, value] of entries) {
      const problem = secretRunEnvNameProblem(name);
      if (problem) throw invalid(problem);
      if (names.includes(name)) throw invalid(`${name} is one of the run's secrets; it cannot also be a plain variable.`);
      if (typeof value !== "string" || /\u0000/.test(value)) throw invalid(`${name}'s value must be text.`);
      if (Buffer.byteLength(value, "utf8") > SECRET_RUN_MAX_ENV_VALUE_BYTES) throw invalid(`${name}'s value is over ${SECRET_RUN_MAX_ENV_VALUE_BYTES / 1024} KiB.`);
      env[name] = value;
    }
  }
  const timeout = fields.timeoutMinutes === undefined || fields.timeoutMinutes === null ? SECRET_RUN_DEFAULT_TIMEOUT_MINUTES : fields.timeoutMinutes;
  if (typeof timeout !== "number" || !Number.isInteger(timeout) || timeout < 1 || timeout > SECRET_RUN_MAX_TIMEOUT_MINUTES) {
    throw invalid(`timeoutMinutes must be a whole number from 1 to ${SECRET_RUN_MAX_TIMEOUT_MINUTES}.`);
  }
  return { names, command: fields.command, machineId: machineId as string | null, cwd: cwd as string | null, env, timeoutMinutes: timeout };
}

function isInside(root: string, path: string): boolean {
  const rel = relative(root, path);
  return rel === "" || !(rel === ".." || rel.startsWith(`..${sep}`) || isAbsolute(rel));
}

/** The daemon's environment without Orquester's own variables (tokens, paths of its appdir). */
function defaultHostEnv(): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (value === undefined || /^ORQUESTER_/i.test(key)) continue;
    env[key] = value;
  }
  return env;
}

async function defaultHostShell(): Promise<{ command: string; args: (command: string) => string[] }> {
  for (const bash of ["/bin/bash", "/usr/bin/bash", "/usr/local/bin/bash", "/opt/homebrew/bin/bash"]) {
    try {
      // No profile or rc file: what runs is the command, not whatever a dotfile says (agents can write those).
      if ((await stat(bash)).isFile()) return { command: bash, args: (command) => ["--noprofile", "--norc", "-c", command] };
    } catch {
      // Not here.
    }
  }
  return { command: "/bin/sh", args: (command) => ["-c", command] };
}

function machineArgv(os: string, command: string): { command: string; args: string[] } {
  if (os === "win32") {
    return {
      command: "powershell.exe",
      args: ["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", `[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; ${command}`]
    };
  }
  // A login shell: the machine user's profile (PATH additions of installed toolchains) applies.
  return { command: "bash", args: ["-lc", command] };
}

// ---------------------------------------------------------------------------
// The engine
// ---------------------------------------------------------------------------

/** Whether any process of group `pgid` is alive. */
function groupAlive(pgid: number): boolean {
  try {
    process.kill(-pgid, 0);
    return true;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM";
  }
}

function signalGroup(pgid: number, signal: NodeJS.Signals): void {
  try {
    process.kill(-pgid, signal);
  } catch {
    // Gone.
  }
}

export class SecretRuns {
  private readonly runs = new Map<string, Run>();
  private readonly clock: SecretRunsClock;
  /** Per chat, starts in flight (they count against its running-runs limit). */
  private readonly starting = new Map<string, number>();
  /** Host process groups that may still hold secrets: stopped for good at Orquester's stop. */
  private readonly hostGroups = new Set<number>();
  /** Per box: machine processes to stop (SIGKILL, then release) when its link is back. */
  private readonly pendingKills = new Map<string, Set<string>>();
  /** Machine runs being started (their process exists before the run is listed): the sweep leaves them alone. */
  private readonly startingRuns = new Set<string>();
  /** Chats that closed: a start that finishes after its chat closed is stopped at once. */
  private readonly closedChats = new Set<string>();
  private readonly unsubscribeLinks: () => void;
  private stopped = false;

  constructor(private readonly deps: SecretRunsDeps) {
    this.clock = deps.clock ?? SYSTEM_CLOCK;
    this.unsubscribeLinks = deps.links?.onConnect((connection) => void this.sweep(connection)) ?? (() => {});
    for (const connection of deps.links?.connected() ?? []) void this.sweep(connection);
  }

  /**
   * Start a run. Refused (`SecretsError`): a malformed request; a secret that does not resolve for
   * the caller's project; a run no allowed command of every secret lets go (unless `approved`); a
   * machine the caller may not use for commands; the chat's running-runs limit.
   */
  async start(input: StartSecretRun): Promise<SecretRunSummary> {
    if (this.stopped) throw new SecretsError(503, "SECRETS_UNAVAILABLE", "Orquester is stopping; start the run again once it is back.");
    const checked = checkStart(input.body);
    const shape: SecretRunShape = {
      command: checked.command,
      machineId: checked.machineId,
      cwd: checked.cwd,
      envNames: Object.keys(checked.env),
      projectPath: input.projectPath
    };
    const resolved = await this.deps.secrets.resolveForRun(checked.names, input.projectPath);
    if (!input.approved && !this.deps.secrets.allows(resolved.secrets, shape)) {
      throw new SecretsError(
        403,
        "COMMAND_NOT_ALLOWED",
        "No allowed command of every secret it names lets this run go as asked (command, machine, directory and plain variables). Only the owner's approval card can run it (run_with_secrets asks for it)."
      );
    }
    const chat = input.threadId;
    if (chat !== null) {
      const running = [...this.runs.values()].filter((run) => run.running && run.summary.threadId === chat).length + (this.starting.get(chat) ?? 0);
      if (running >= SECRET_RUNS_MAX_RUNNING_PER_CHAT) {
        throw new SecretsError(409, "RUN_LIMIT", `This chat already has ${SECRET_RUNS_MAX_RUNNING_PER_CHAT} runs going; wait for one to end or cancel one.`);
      }
      this.starting.set(chat, (this.starting.get(chat) ?? 0) + 1);
    }
    let run: Run;
    try {
      const runId = this.deps.newId?.() ?? `${RUN_ID_PREFIX}${randomBytes(12).toString("base64url")}`;
      const startedMs = this.clock.now();
      const env = { ...checked.env, ...resolved.values };
      if (checked.machineId !== null) this.startingRuns.add(runId);
      try {
        run = checked.machineId === null ? await this.startOnHost(runId, input, checked, env, startedMs) : await this.startOnMachine(runId, input, checked, env, startedMs);
        run.masker = createMasker(resolved.values);
        this.runs.set(runId, run);
      } finally {
        this.startingRuns.delete(runId);
      }
    } finally {
      if (chat !== null) {
        const left = (this.starting.get(chat) ?? 1) - 1;
        if (left > 0) this.starting.set(chat, left);
        else this.starting.delete(chat);
      }
    }
    this.prune();
    // Orquester began stopping, or the chat closed, while it started: it stops at once.
    if (this.stopped || (chat !== null && this.closedChats.has(chat))) {
      this.end(run, "cancelled", this.stopped ? "Orquester stopped while it started." : "Its chat closed while it started.");
      return this.view(run);
    }
    // The time limit.
    const deadline = this.clock.setTimer(() => this.end(run, "timed_out"), checked.timeoutMinutes * 60_000);
    const dispose = run.dispose;
    run.dispose = () => {
      this.clock.clearTimer(deadline);
      dispose();
    };
    // It may have ended already (a command that exits at once).
    if (!run.running) this.clock.clearTimer(deadline);
    const secretIds = resolved.secrets.map((secret) => secret.id);
    if (input.approved?.remember) {
      run.summary.remembered = await this.deps.secrets.rememberCommand(secretIds, shape).catch(() => false);
    }
    void this.deps.secrets.markUsed(secretIds, shape).catch(() => undefined);
    return this.view(run);
  }

  /** A run as `threadId` may read it (null: the owner, any run). 404 for another chat's run. */
  async read(runId: string, threadId: string | null, waitMs: number, signal?: AbortSignal): Promise<SecretRunSummary> {
    const run = this.visible(runId, threadId);
    const wait = Math.max(0, Math.min(SECRET_RUN_MAX_WAIT_MS, Number.isFinite(waitMs) ? waitMs : 0));
    if (wait > 0 && run.running) await this.waitForEnd(run, wait, signal);
    return this.view(run);
  }

  /** Stop a running run (its own chat, or the owner). Stopping a finished one answers it as it is. */
  cancel(runId: string, threadId: string | null): SecretRunSummary {
    const run = this.visible(runId, threadId);
    if (run.running) this.end(run, "cancelled");
    return this.view(run);
  }

  /** A chat closed: its running runs stop. */
  chatClosed(threadId: string): void {
    this.closedChats.add(threadId);
    // Only a start in flight needs it: keep the set small.
    if (this.closedChats.size > 1000) this.closedChats.delete(this.closedChats.values().next().value!);
    for (const run of this.runs.values()) {
      if (run.running && run.summary.threadId === threadId) this.end(run, "cancelled");
    }
  }

  /** Every running run stops (the plugin was turned off). */
  stopAll(problem: string): void {
    for (const run of this.runs.values()) {
      if (run.running) this.end(run, "cancelled", problem);
    }
  }

  /**
   * Orquester stops: every running run is stopped; host process groups get SIGTERM, a short wait,
   * then SIGKILL (nothing is left holding the secrets). Machine runs are told to stop; one that
   * cannot be told is stopped by the next daemon's sweep when its machine connects.
   */
  async shutdown(): Promise<void> {
    this.stopped = true;
    this.unsubscribeLinks();
    const ending = [...this.runs.values()].filter((run) => run.running);
    for (const run of ending) this.end(run, "cancelled", "Orquester stopped while it ran.");
    for (const pgid of this.hostGroups) signalGroup(pgid, "SIGTERM");
    if ([...this.hostGroups].some(groupAlive)) await new Promise((resolveWait) => setTimeout(resolveWait, SHUTDOWN_GRACE_MS));
    for (const pgid of this.hostGroups) if (groupAlive(pgid)) signalGroup(pgid, "SIGKILL");
    this.hostGroups.clear();
  }

  // -------------------------------------------------------------------------

  private visible(runId: string, threadId: string | null): Run {
    const run = this.runs.get(runId);
    if (!run || (threadId !== null && run.summary.threadId !== threadId)) {
      throw new SecretsError(404, "RUN_NOT_FOUND", "No such run in this chat (runs are kept for a day, and not across an Orquester restart).");
    }
    return run;
  }

  private view(run: Run): SecretRunSummary {
    const bytes = Buffer.concat(run.chunks);
    const tail = bytes.length > SECRET_RUN_OUTPUT_TAIL_BYTES ? bytes.subarray(bytes.length - SECRET_RUN_OUTPUT_TAIL_BYTES) : bytes;
    const cut = run.total > tail.length;
    return { ...run.summary, secrets: [...run.summary.secrets], output: run.masker.mask(tail, run.running, cut), outputBytes: run.total };
  }

  private newRun(runId: string, input: StartSecretRun, checked: CheckedStart, machineName: string, cwd: string | null, startedMs: number): Run {
    return {
      summary: {
        runId,
        threadId: input.threadId,
        secrets: [...checked.names],
        command: checked.command,
        machineId: checked.machineId,
        machineName,
        cwd,
        status: "running",
        exitCode: null,
        signal: null,
        startedAt: new Date(startedMs).toISOString(),
        finishedAt: null,
        deadlineAt: new Date(startedMs + checked.timeoutMinutes * 60_000).toISOString()
      },
      masker: createMasker({}),
      chunks: [],
      held: 0,
      total: 0,
      running: true,
      waiters: new Set(),
      stop: () => {},
      dispose: () => {},
      finishedAtMs: null
    };
  }

  private push(run: Run, chunk: Buffer | string): void {
    if (!run.running) return;
    const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
    if (bytes.length === 0) return;
    run.total += bytes.length;
    run.chunks.push(bytes);
    run.held += bytes.length;
    if (run.held >= SECRET_RUN_OUTPUT_TAIL_BYTES * 2) {
      const tail = Buffer.from(Buffer.concat(run.chunks).subarray(-SECRET_RUN_OUTPUT_TAIL_BYTES));
      run.chunks = [tail];
      run.held = tail.length;
    }
    this.wake(run);
  }

  /** The run ended (exit) or is ended (cancel, time limit, lost). Idempotent: the first end wins. */
  private end(run: Run, status: SecretRunStatus, problem?: string, exit?: { code: number | null; signal: string | null }): void {
    if (!run.running) return;
    run.running = false;
    run.summary.status = status;
    if (exit) {
      run.summary.exitCode = exit.code;
      run.summary.signal = exit.signal;
    }
    if (problem) run.summary.problem = problem;
    run.finishedAtMs = this.clock.now();
    run.summary.finishedAt = new Date(run.finishedAtMs).toISOString();
    if (status === "cancelled" || status === "timed_out" || status === "lost") run.stop("SIGTERM");
    run.dispose();
    this.wake(run);
  }

  private exited(run: Run, code: number | null, signal: string | null): void {
    if (!run.running) return;
    this.end(run, code === 0 ? "succeeded" : "failed", undefined, { code, signal });
  }

  private wake(run: Run): void {
    for (const waiter of [...run.waiters]) waiter();
  }

  private waitForEnd(run: Run, ms: number, signal: AbortSignal | undefined): Promise<void> {
    if (!run.running || signal?.aborted) return Promise.resolve();
    return new Promise<void>((resolveWait) => {
      const finish = (): void => {
        run.waiters.delete(check);
        this.clock.clearTimer(timer);
        signal?.removeEventListener("abort", finish);
        resolveWait();
      };
      const check = (): void => {
        if (!run.running) finish();
      };
      const timer = this.clock.setTimer(finish, ms);
      run.waiters.add(check);
      signal?.addEventListener("abort", finish, { once: true });
    });
  }

  /** Finished runs past their time, and the oldest beyond the cap, are forgotten. */
  private prune(): void {
    const now = this.clock.now();
    for (const run of [...this.runs.values()]) {
      if (!run.running && run.finishedAtMs !== null && now - run.finishedAtMs > FINISHED_RUN_TTL_MS) this.runs.delete(run.summary.runId);
    }
    const left = [...this.runs.values()].filter((run) => !run.running).sort((a, b) => (a.finishedAtMs ?? 0) - (b.finishedAtMs ?? 0));
    while (left.length > FINISHED_RUNS_KEPT) this.runs.delete(left.shift()!.summary.runId);
  }

  // ---- The host -------------------------------------------------------------

  private async startOnHost(runId: string, input: StartSecretRun, checked: CheckedStart, env: Record<string, string>, startedMs: number): Promise<Run> {
    if (input.projectPath === null) {
      throw new SecretsError(400, "INVALID_REQUEST", "A chat with no project runs commands with secrets on one of the owner's machines only (machine_id).");
    }
    const project = await this.deps.secrets.resolveProjectPath(input.projectPath);
    const root = await realpath(project);
    let cwd = root;
    if (checked.cwd !== null) {
      const wanted = isAbsolute(checked.cwd) ? checked.cwd : resolve(project, checked.cwd);
      let real: string;
      try {
        real = await realpath(wanted);
      } catch {
        throw new SecretsError(400, "INVALID_REQUEST", "cwd does not exist.");
      }
      if (!isInside(root, real)) throw new SecretsError(400, "INVALID_REQUEST", "On the Orquester host a run's cwd must be inside the chat's project.");
      if (!(await stat(real)).isDirectory()) throw new SecretsError(400, "INVALID_REQUEST", "cwd is not a directory.");
      cwd = real;
    }
    const shell = await (this.deps.hostShell ?? defaultHostShell)();
    const run = this.newRun(runId, input, checked, HOST_TARGET_NAME, cwd, startedMs);
    let child: ChildProcess;
    try {
      child = spawn(shell.command, shell.args(checked.command), {
        cwd,
        env: { ...(this.deps.hostEnv ?? defaultHostEnv)(), ...env },
        stdio: ["ignore", "pipe", "pipe"],
        // Its own process group: a stop reaches everything it started.
        detached: true
      });
    } catch (error) {
      throw new SecretsError(502, "RUN_FAILED", `The command could not be started: ${error instanceof Error ? error.message.slice(0, 200) : "unknown error"}`);
    }
    const started = await new Promise<Error | null>((resolveStart) => {
      child.once("spawn", () => resolveStart(null));
      child.once("error", (error) => resolveStart(error));
    });
    if (started || child.pid === undefined) throw new SecretsError(502, "RUN_FAILED", `The command could not be started: ${(started?.message ?? "no process").slice(0, 200)}`);
    const pgid = child.pid;
    this.hostGroups.add(pgid);
    const onData = (chunk: Buffer): void => this.push(run, chunk);
    child.stdout?.on("data", onData);
    child.stderr?.on("data", onData);
    let watching = false;
    /**
     * SIGTERM the group now, SIGKILL whatever is left of it after the grace period. The group is
     * looked at every {@link GROUP_CHECK_MS} and let go as soon as it is empty, so its id (which the
     * system may give to a new group) is never signalled long after.
     */
    const stopGroup = (signal: NodeJS.Signals): void => {
      if (!groupAlive(pgid)) {
        this.hostGroups.delete(pgid);
        return;
      }
      signalGroup(pgid, signal);
      if (watching) return;
      watching = true;
      const killAt = this.clock.now() + KILL_GRACE_MS;
      let killed = signal === "SIGKILL";
      const check = (): void => {
        if (!groupAlive(pgid)) {
          this.hostGroups.delete(pgid);
          return;
        }
        if (!killed && this.clock.now() >= killAt) {
          signalGroup(pgid, "SIGKILL");
          killed = true;
        }
        // Gone or not, stop looking a grace period after SIGKILL (shutdown still covers it).
        if (killed && this.clock.now() >= killAt + KILL_GRACE_MS) return;
        this.clock.setTimer(check, GROUP_CHECK_MS);
      };
      this.clock.setTimer(check, GROUP_CHECK_MS);
    };
    run.stop = stopGroup;
    let open = 2;
    let exit: { code: number | null; signal: string | null } | null = null;
    let drain: unknown = null;
    const settle = (): void => {
      if (drain !== null) this.clock.clearTimer(drain);
      drain = null;
      if (!exit) return;
      this.exited(run, exit.code, exit.signal);
      // What the command left running in its group still holds the secrets: it goes too.
      stopGroup("SIGTERM");
    };
    const streamEnded = (): void => {
      open -= 1;
      if (open === 0) settle();
    };
    child.stdout?.once("close", streamEnded);
    child.stderr?.once("close", streamEnded);
    child.once("exit", (code, signal) => {
      exit = { code, signal };
      if (open <= 0) settle();
      // Streams a grandchild keeps open must not hold the end.
      else drain = this.clock.setTimer(settle, OUTPUT_DRAIN_MS);
    });
    child.on("error", () => undefined);
    run.dispose = () => {
      child.stdout?.off("data", onData);
      child.stderr?.off("data", onData);
    };
    return run;
  }

  // ---- A machine --------------------------------------------------------------

  /** Send `signal` to a machine process; one that cannot be reached now is stopped when its link is back. */
  private signalMachine(connection: BoxConnection, procId: string, signal: NodeJS.Signals): void {
    if (!connection.connected) {
      this.killLater(connection.boxId, procId);
      return;
    }
    connection.request("proc.signal", { procId, signal }).catch(() => this.killLater(connection.boxId, procId));
  }

  private killLater(boxId: string, procId: string): void {
    const pending = this.pendingKills.get(boxId) ?? new Set<string>();
    pending.add(procId);
    this.pendingKills.set(boxId, pending);
  }

  /**
   * Free a machine process's buffer (its unmasked output) once it has exited: the machine refuses
   * to release a running one. `proc`: a followed handle of it (its exit is awaited), or null when
   * it has exited already.
   */
  private releaseWhenExited(connection: BoxConnection, procId: string, proc: BoxProcess | null): void {
    const release = (): void => void connection.request("proc.release", { procId }).catch(() => undefined);
    if (proc === null || proc.exitCode !== null || proc.signalCode !== null) {
      release();
      return;
    }
    proc.on("error", () => undefined);
    proc.once("exit", release);
    // The link dropped first: the next connect's sweep stops and releases it.
    const onDetached = (): void => {
      proc.off("detached", onDetached);
      this.killLater(connection.boxId, procId);
    };
    proc.on("detached", onDetached);
  }

  /**
   * A link connected: stop and release every run process there that no run follows or is starting
   * — the ones a stop could not reach, and the ones of an earlier daemon life. Never throws.
   */
  private async sweep(connection: BoxConnection): Promise<void> {
    if (this.stopped) return;
    const pending = this.pendingKills.get(connection.boxId);
    this.pendingKills.delete(connection.boxId);
    let listed: { procId: string; running: boolean; outputBytes: number }[];
    try {
      listed = await connection.request("proc.list", {});
    } catch {
      for (const procId of pending ?? []) this.killLater(connection.boxId, procId);
      return;
    }
    for (const proc of listed) {
      if (!proc.procId.startsWith(RUN_ID_PREFIX) || this.startingRuns.has(proc.procId) || this.runs.get(proc.procId)?.running === true) continue;
      if (!proc.running) {
        this.releaseWhenExited(connection, proc.procId, null);
        continue;
      }
      let handle: BoxProcess | null = null;
      try {
        // Followed from its end (no output wanted): its exit says when the buffer can go.
        handle = connection.attach(proc.procId, proc.outputBytes);
      } catch {
        this.killLater(connection.boxId, proc.procId);
      }
      if (handle) this.releaseWhenExited(connection, proc.procId, handle);
      await connection.request("proc.signal", { procId: proc.procId, signal: "SIGKILL" }).catch(() => this.killLater(connection.boxId, proc.procId));
    }
  }

  private async startOnMachine(runId: string, input: StartSecretRun, checked: CheckedStart, env: Record<string, string>, startedMs: number): Promise<Run> {
    const port = this.deps.machines();
    if (!port) throw new SecretsError(409, "MACHINE_UNAVAILABLE", "Machines are not available right now.");
    const lookup = port.forRun(checked.machineId!, input.threadId);
    if (!lookup.ok) throw new SecretsError(lookup.status, lookup.code, lookup.message);
    const connection = lookup.connection;
    const argv = machineArgv(connection.sys.os, checked.command);
    const run = this.newRun(runId, input, checked, lookup.name, checked.cwd, startedMs);
    let spawned: BoxProcess;
    try {
      spawned = connection.exec({ command: argv.command, args: argv.args, ...(checked.cwd !== null ? { cwd: checked.cwd } : {}), env, detach: { procId: runId } });
    } catch (error) {
      throw new SecretsError(502, "RUN_FAILED", `The command could not be started on ${lookup.name}: ${error instanceof Error ? error.message.slice(0, 200) : "unknown error"}`);
    }
    let received = 0;
    let current: BoxProcess = spawned;
    let unfollow: () => void = () => {};
    let reconnect: { unsubscribe: () => void; timer: unknown } | null = null;
    const stopReconnect = (): void => {
      if (!reconnect) return;
      reconnect.unsubscribe();
      this.clock.clearTimer(reconnect.timer);
      reconnect = null;
    };
    let killTimer: unknown = null;
    run.stop = (signal) => {
      if (killTimer === null) {
        // Its buffer on the machine (unmasked output) is freed once it has exited.
        if (connection.connected) this.releaseWhenExited(connection, runId, current);
        // Whatever is left of it after the grace period goes.
        killTimer = this.clock.setTimer(() => this.signalMachine(connection, runId, "SIGKILL"), KILL_GRACE_MS);
      }
      this.signalMachine(connection, runId, signal);
    };
    const follow = (proc: BoxProcess): void => {
      unfollow();
      current = proc;
      proc.on("error", () => undefined);
      const onData = (chunk: Buffer | string): void => {
        const bytes = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        received += bytes.length;
        this.push(run, bytes);
      };
      const onExit = (code: number | null, signal: NodeJS.Signals | null): void => {
        cleanup();
        this.exited(run, code, signal);
        void connection.request("proc.release", { procId: runId }).catch(() => undefined);
      };
      const onError = (error: Error): void => {
        cleanup();
        this.end(run, "lost", `The run failed on ${lookup.name}: ${error.message.slice(0, 200)}`);
      };
      const onDetached = (): void => {
        cleanup();
        if (!run.running) return;
        // Follow again from the last byte seen once the link is back; lost (and stopped there later) if it stays away.
        const unsubscribe = connection.onStatus((connected) => {
          if (!connected || !run.running) return;
          stopReconnect();
          try {
            follow(connection.attach(runId, received));
          } catch (error) {
            this.end(run, "lost", `${lookup.name} reconnected, but the run could not be followed again: ${error instanceof Error ? error.message.slice(0, 200) : "unknown error"}`);
          }
        });
        const timer = this.clock.setTimer(() => {
          stopReconnect();
          this.end(run, "lost", `${lookup.name} was unreachable for ${RECONNECT_GRACE_MS / 60_000} minutes; the run is stopped there when it is back.`);
        }, RECONNECT_GRACE_MS);
        reconnect = { unsubscribe, timer };
      };
      const cleanup = (): void => {
        proc.stdout.off("data", onData);
        proc.stderr.off("data", onData);
        proc.off("exit", onExit);
        proc.off("error", onError);
        proc.off("detached", onDetached);
      };
      proc.stdout.on("data", onData);
      proc.stderr.on("data", onData);
      proc.on("exit", onExit);
      proc.on("error", onError);
      proc.on("detached", onDetached);
      unfollow = cleanup;
    };
    // The spawn report (or an immediate failure) decides the answer; output before it is the run's too.
    const failure = await new Promise<Error | null>((resolveStart) => {
      const done = (error: Error | null): void => {
        this.clock.clearTimer(timer);
        spawned.off("spawn", onSpawn);
        spawned.off("error", onError);
        spawned.off("exit", onExit);
        resolveStart(error);
      };
      const timer = this.clock.setTimer(() => done(null), SPAWN_REPORT_MS);
      const onSpawn = (): void => done(null);
      const onError = (error: Error): void => done(error);
      const onExit = (): void => done(null);
      spawned.once("spawn", onSpawn);
      spawned.once("error", onError);
      spawned.once("exit", onExit);
      follow(spawned);
    });
    if (failure) {
      unfollow();
      throw new SecretsError(502, "RUN_FAILED", `The command could not be started on ${lookup.name}: ${failure.message.slice(0, 200)}`);
    }
    run.dispose = () => {
      unfollow();
      stopReconnect();
    };
    return run;
  }
}
