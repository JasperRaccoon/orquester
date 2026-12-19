// Secrets management — runs: a command started for an agent with secrets in its environment, on
// the Orquester host or on one of the owner's paired machines, followed in the background.
//
// - **What the command gets.** Each secret as an environment variable of its own name, beside the
//   run's plain variables (`secretRunEnvNameProblem` keeps out the ones that change which code
//   runs). Never an argument, a file or a generated script: on a machine the values travel inside
//   the exec request over the box link (`BoxConnection.exec` `env`), as box_exec's environment does.
// - **What comes back.** The last `SECRET_RUN_OUTPUT_TAIL_BYTES` of stdout and stderr, kept raw in
//   memory and masked on every read: each value — and its base64, base64url, hex, URL and JSON
//   spellings — reads `«secret:NAME»`. A cut tail drops its first bytes (a value cut there would
//   leave a suffix), and a running run holds back an end that could be the start of a value.
//   Values are never logged, persisted or broadcast; a run's record lives in memory only.
// - **Who sees a run.** Its own chat (and the owner): the routes check the principal.
// - **How it ends.** Exit, `cancel` (SIGTERM to its process group, SIGKILL after a grace period),
//   its time limit (the same), or `lost` when it cannot be followed (the machine's link failed for
//   good; a host run when Orquester stops is stopped with it). A machine run is detached there:
//   it survives a dropped link, and is followed again from the last byte seen once the link is back.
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
  type SecretRunStatus,
  type SecretRunSummary
} from "@orquester/api";

import type { BoxConnection, BoxProcess } from "../boxes/contracts.ts";
import { SecretsError, type SecretsService } from "./service.ts";

/** How long a stopped run's process group gets between SIGTERM and SIGKILL. */
const KILL_GRACE_MS = 10_000;
/** Finished runs kept for reading, per daemon, oldest dropped first. */
const FINISHED_RUNS_KEPT = 200;
/** How long a finished run stays readable. */
const FINISHED_RUN_TTL_MS = 24 * 60 * 60 * 1000;
/** A machine run whose link does not come back within this is `lost`. */
const RECONNECT_GRACE_MS = 10 * 60 * 1000;
/** Where a run's output streams may keep emitting after the exit: wait this long for them to end. */
const OUTPUT_DRAIN_MS = 2_000;
/** A machine that never reports a spawn is taken as started after this (the run then shows what happened). */
const SPAWN_REPORT_MS = 15_000;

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

export interface SecretRunsDeps {
  secrets: Pick<SecretsService, "resolveForRun" | "allows" | "rememberCommand" | "markUsed" | "resolveProjectPath">;
  machines: () => SecretRunMachinesPort | null;
  /** The environment a host run starts from (default: the daemon's, minus Orquester's own variables). */
  hostEnv?: () => NodeJS.ProcessEnv;
  /** The host shell (default `bash` when it exists, else `sh`). */
  hostShell?: () => Promise<{ command: string; args: (command: string) => string[] }>;
  clock?: SecretRunsClock;
  newId?: () => string;
  logger?: { warn(message: string): void };
}

/** A start, as the route (allowed command) or the approved-card port asks it. */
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
  /** The longest masked spelling, in bytes. */
  readonly maxBytes: number;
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

/** Every spelling of `value` a command might print it in. */
function spellings(value: string): string[] {
  const bytes = Buffer.from(value, "utf8");
  const out = new Set<string>([value]);
  const add = (text: string): void => {
    if (text.length >= SECRET_MIN_MASKED_LENGTH) out.add(text);
  };
  add(bytes.toString("base64"));
  add(bytes.toString("base64").replace(/=+$/, ""));
  add(bytes.toString("base64url"));
  add(bytes.toString("hex"));
  add(bytes.toString("hex").toUpperCase());
  add(encodeURIComponent(value));
  add(JSON.stringify(value).slice(1, -1));
  return [...out];
}

export function createMasker(values: Readonly<Record<string, string>>): Masker {
  const needles: { bytes: Buffer; name: string }[] = [];
  for (const name of Object.keys(values).sort()) {
    const value = values[name]!;
    if (value.length < SECRET_MIN_MASKED_LENGTH) continue;
    for (const spelling of spellings(value)) needles.push({ bytes: Buffer.from(spelling, "utf8"), name });
  }
  needles.sort((a, b) => b.bytes.length - a.bytes.length);
  const maxBytes = needles.reduce((max, needle) => Math.max(max, needle.bytes.length), 0);
  return {
    maxBytes,
    mask(input, running, cut) {
      let bytes = input;
      // A cut tail may begin inside a value: drop what could be the end of one.
      if (cut && maxBytes > 1) bytes = bytes.subarray(Math.min(bytes.length, maxBytes - 1));
      // A running run's last bytes may be the start of a value whose rest has not arrived.
      if (running) {
        let hold = 0;
        for (const needle of needles) {
          for (let size = Math.min(needle.bytes.length - 1, bytes.length); size > hold; size -= 1) {
            if (bytes.subarray(bytes.length - size).equals(needle.bytes.subarray(0, size))) {
              hold = size;
              break;
            }
          }
        }
        if (hold > 0) bytes = bytes.subarray(0, bytes.length - hold);
      }
      const found: { start: number; end: number; name: string }[] = [];
      for (const needle of needles) {
        for (let at = bytes.indexOf(needle.bytes); at !== -1; at = bytes.indexOf(needle.bytes, at + 1)) {
          found.push({ start: at, end: at + needle.bytes.length, name: needle.name });
        }
      }
      found.sort((a, b) => a.start - b.start || b.end - a.end);
      const parts: Buffer[] = [];
      let last = 0;
      for (const match of found) {
        if (match.start < last) continue;
        parts.push(bytes.subarray(last, match.start), Buffer.from(`«secret:${match.name}»`, "utf8"));
        last = match.end;
      }
      parts.push(bytes.subarray(last));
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
      if ((await stat(bash)).isFile()) return { command: bash, args: (command) => ["-lc", command] };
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

export class SecretRuns {
  private readonly runs = new Map<string, Run>();
  private readonly clock: SecretRunsClock;
  private stopped = false;

  constructor(private readonly deps: SecretRunsDeps) {
    this.clock = deps.clock ?? SYSTEM_CLOCK;
  }

  /**
   * Start a run. Refused (`SecretsError`): a malformed request; a secret that does not resolve for
   * the caller's project; a command not allowed for every secret on that target (unless
   * `approved`); a machine the caller may not use for commands; the chat's running-runs limit.
   */
  async start(input: StartSecretRun): Promise<SecretRunSummary> {
    if (this.stopped) throw new SecretsError(503, "SECRETS_UNAVAILABLE", "Orquester is stopping; start the run again once it is back.");
    const checked = checkStart(input.body);
    const resolved = await this.deps.secrets.resolveForRun(checked.names, input.projectPath);
    if (!input.approved && !this.deps.secrets.allows(resolved.secrets, checked.command, checked.machineId)) {
      throw new SecretsError(
        403,
        "COMMAND_NOT_ALLOWED",
        "This command is not among the allowed commands of every secret it names on that machine. Only the owner's approval card can run it (run_with_secrets asks for it)."
      );
    }
    if (input.threadId !== null) {
      const running = [...this.runs.values()].filter((run) => run.running && run.summary.threadId === input.threadId).length;
      if (running >= SECRET_RUNS_MAX_RUNNING_PER_CHAT) {
        throw new SecretsError(409, "RUN_LIMIT", `This chat already has ${SECRET_RUNS_MAX_RUNNING_PER_CHAT} runs going; wait for one to end or cancel one.`);
      }
    }
    const secretIds = resolved.secrets.map((secret) => secret.id);
    const runId = this.deps.newId?.() ?? `srun_${randomBytes(12).toString("base64url")}`;
    const startedMs = this.clock.now();
    const env = { ...checked.env, ...resolved.values };
    let run: Run;
    if (checked.machineId === null) {
      run = await this.startOnHost(runId, input, checked, env, startedMs);
    } else {
      run = await this.startOnMachine(runId, input, checked, env, startedMs);
    }
    run.masker = createMasker(resolved.values);
    this.runs.set(runId, run);
    this.prune();
    // The time limit.
    const deadline = this.clock.setTimer(() => this.end(run, "timed_out"), checked.timeoutMinutes * 60_000);
    const dispose = run.dispose;
    run.dispose = () => {
      this.clock.clearTimer(deadline);
      dispose();
    };
    // It may have ended already (a command that exits at once).
    if (!run.running) this.clock.clearTimer(deadline);
    if (input.approved?.remember) await this.deps.secrets.rememberCommand(secretIds, checked.command, checked.machineId).catch(() => undefined);
    void this.deps.secrets.markUsed(secretIds, checked.command, checked.machineId).catch(() => undefined);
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

  /** Daemon stop: every running run stops (host processes with Orquester; machine ones are told to stop too). */
  shutdown(): void {
    this.stopped = true;
    for (const run of this.runs.values()) {
      if (run.running) this.end(run, "cancelled", "Orquester stopped while it ran.");
    }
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
    if (status === "cancelled" || status === "timed_out") run.stop("SIGTERM");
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
    const finished = [...this.runs.values()].filter((run) => !run.running);
    for (const run of finished) {
      if (run.finishedAtMs !== null && now - run.finishedAtMs > FINISHED_RUN_TTL_MS) this.runs.delete(run.summary.runId);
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
    if (started) throw new SecretsError(502, "RUN_FAILED", `The command could not be started: ${started.message.slice(0, 200)}`);
    const onData = (chunk: Buffer): void => this.push(run, chunk);
    child.stdout?.on("data", onData);
    child.stderr?.on("data", onData);
    let killTimer: unknown = null;
    const signalGroup = (signal: NodeJS.Signals): void => {
      if (child.pid === undefined) return;
      try {
        process.kill(-child.pid, signal);
      } catch {
        // Already gone.
      }
    };
    run.stop = (signal) => {
      signalGroup(signal);
      if (signal !== "SIGKILL" && killTimer === null) killTimer = this.clock.setTimer(() => signalGroup("SIGKILL"), KILL_GRACE_MS);
    };
    let open = 2;
    let exit: { code: number | null; signal: string | null } | null = null;
    let drain: unknown = null;
    const settle = (): void => {
      if (exit) this.exited(run, exit.code, exit.signal);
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
      if (drain !== null) this.clock.clearTimer(drain);
      // A stop's SIGKILL follow-up stays armed until the group is surely gone (it is a no-op then).
      if (exit !== null && killTimer !== null) this.clock.clearTimer(killTimer);
    };
    return run;
  }

  // ---- A machine --------------------------------------------------------------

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
    let current = spawned;
    let received = 0;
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
      try {
        current.kill(signal);
      } catch {
        // The link is down: the machine keeps the process until it is followed again.
      }
      if (signal !== "SIGKILL" && killTimer === null) {
        killTimer = this.clock.setTimer(() => {
          try {
            current.kill("SIGKILL");
          } catch {
            // Gone.
          }
          // Its buffer on the machine is freed once it is surely stopped.
          void connection.request("proc.release", { procId: runId }).catch(() => undefined);
        }, KILL_GRACE_MS);
      }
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
        // Follow again from the last byte seen once the link is back; lost if it stays away.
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
          this.end(run, "lost", `${lookup.name} has been unreachable for ${RECONNECT_GRACE_MS / 60_000} minutes; the run may still be going there.`);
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
      const timer = this.clock.setTimer(() => done(null), SPAWN_REPORT_MS);
      function done(error: Error | null): void {
        clearTimer();
        spawned.off("spawn", onSpawn);
        spawned.off("error", onError);
        spawned.off("exit", onExit);
        resolveStart(error);
      }
      const clearTimer = (): void => this.clock.clearTimer(timer);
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
