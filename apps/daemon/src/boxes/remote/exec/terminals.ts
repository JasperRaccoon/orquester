/**
 * Terminals in boxes.
 *
 * A terminal tab of a box project — or any tab created with
 * `CreateSessionRequest.boxId` (a temporary box's "Watch" terminal) — opens a
 * shell IN THE BOX. Only the PTY source moves: the session is an ordinary
 * `SessionSummary` in the daemon's one session list, and the multiplexed
 * terminal WebSocket protocol to the UI is unchanged (input → the box
 * process's stdin, resize → `BoxProcess.resize`, output → the same
 * "output" events and scrollback).
 *
 * - The shell is a DETACHED `orq-agent` process whose `procId` is the session
 *   id, so a daemon restart or a dropped link leaves it running. Inside the box
 *   it is `tmux new-session -A -s orq-<id>` on a private tmux server when the
 *   box has tmux (the shell then also survives an `orq-agent` restart: a new
 *   client attaches to the same tmux session), else the box user's login shell.
 * - `sessions.json` records the tab with its `boxId` (through the host
 *   manager's index contributor — it stays the file's only writer). On boot the
 *   record is adopted and, once the box is connected, reattached with
 *   `attach(procId, offset)`: from the last byte seen when the daemon kept
 *   running across a link drop, or from the start of the box's ring buffer
 *   after a restart (rebuilding the hot scrollback).
 * - Plain shells only. Terminal agents, IDEs and other registry launches are
 *   refused for boxes (their account env, hooks and host binaries do not apply
 *   there; agent chats run in the box through the agent host instead).
 * - Env: the box's own, plus the tooling plugins' contribution for the box
 *   (git uses the box user's config and `orq-agent`'s `SSH_AUTH_SOCK`). Never
 *   the host's env and never the host's NODE_OPTIONS preload.
 *
 * {@link BoxAwareSessionManager} routes the `ISessionManager` surface between
 * the host backend (tmux or direct PTY, untouched) and {@link BoxTerminalManager}.
 */

import { randomUUID } from "node:crypto";
import { EventEmitter } from "node:events";
import { readFileSync } from "node:fs";
import { mkdir, rename, writeFile } from "node:fs/promises";
import { dirname, sep } from "node:path";
import { StringDecoder } from "node:string_decoder";

import type { AgentEventRequest, CreateSessionRequest, RegistryEntry, SessionActivity, SessionSummary } from "@orquester/api";
import { hostToBoxPath } from "@orquester/api";
import type { SessionRecord } from "@orquester/config";

import { ActivityTracker } from "../../../ansi-activity.ts";
import { TerminalOutputRing } from "../../../terminal-history.ts";
import { SessionError, type ISessionManager, type SessionIndexContributor } from "../../../sessions.ts";
import { captureArgs, historyLimitArgs, tmuxName } from "../../../tmux.ts";
import type { BoxConnection, BoxHub, BoxProcess, BoxRegistry, BoxToolingProvisioner } from "../../contracts.ts";
import { boxToolingEnv, toolingFor } from "./env.ts";
import { isLinkLost, runInBox, waitSpawned } from "./run.ts";

/** The private tmux server box terminals use (`tmux -L`), apart from the box user's own. */
export const BOX_TMUX_SERVER = "orquester";
/** How long a closed terminal's process gets after SIGHUP before SIGKILL. */
const CLOSE_GRACE_MS = 5_000;
/** Recoveries in a row (a reattach that errors again) before a terminal is given up as lost. */
const MAX_RECOVERIES = 3;
/** How often a `has-session` that was cut off is asked while the link is up. */
const MAX_TMUX_ASKS = 3;
/** How long after a failed re-join over a link that stays up the next one is tried. */
const REJOIN_RETRY_MS = 30_000;

interface BoxTerminal {
  summary: SessionSummary & { boxId: string };
  proc: BoxProcess | null;
  /** Bytes of output consumed so far (the attach offset). */
  offset: number;
  /** Whether `offset` is trustworthy (false after a daemon restart, until the first reattach). */
  offsetKnown: boolean;
  /** Hot replay ring, as for host sessions. */
  buffer: TerminalOutputRing;
  tracker: ActivityTracker;
  emitter: EventEmitter;
  reattaching: boolean;
  /** Another reattach was asked for while one was under way. */
  reattachAgain: boolean;
  recoveries: number;
}

export interface BoxTerminalDeps {
  registry: Pick<BoxRegistry, "get" | "locate" | "onChange">;
  hub: Pick<BoxHub, "get" | "onConnectionChange">;
  tooling?: Pick<BoxToolingProvisioner, "contribution">;
  /**
   * Where terminals closed while their box was away are remembered until their shells are ended
   * (`boxPendingTerminalKillsPath`), so a daemon restart in between still ends them. Absent: kept
   * in memory only.
   */
  pendingKillsFile?: string;
  logger?: { warn(message: string, meta?: Record<string, unknown>): void };
}

/** The pending kills read from `pendingKillsFile` (a missing or unreadable file: none). */
function readPendingKills(file: string | undefined): Map<string, Set<string>> {
  const out = new Map<string, Set<string>>();
  if (!file) return out;
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(file, "utf8"));
  } catch {
    return out;
  }
  const kills = (parsed as { kills?: unknown } | null)?.kills;
  if (!Array.isArray(kills)) return out;
  for (const entry of kills) {
    const { boxId, procId } = (entry ?? {}) as { boxId?: unknown; procId?: unknown };
    if (typeof boxId !== "string" || typeof procId !== "string" || !boxId || !procId) continue;
    const set = out.get(boxId) ?? new Set<string>();
    set.add(procId);
    out.set(boxId, set);
  }
  return out;
}

/** A terminal's cwd in the box: a host-form path is mapped, a box path (the home default) kept. */
function boxCwd(connection: BoxConnection, cwd: string): string {
  return cwd.startsWith("/") ? hostToBoxPath(connection.paths, cwd) : cwd;
}

/** argv of a terminal's process in the box. */
export function boxShellCommand(
  connection: Pick<BoxConnection, "sys">,
  options: { id: string; cwd: string; cols: number; rows: number; env: Record<string, string> }
): { command: string; args: string[] } {
  const { sys } = connection;
  if (sys.tmux) {
    // On a running tmux server a NEW session gets the server's global env plus `-e`, not the
    // client's env, so the launch env goes in as `-e` too (none of it is secret; SSH_AUTH_SOCK
    // reaches the session through tmux's default `update-environment`). `-A` attaches instead
    // when the session already exists (a client restarted after `orq-agent` came back). The
    // history limit in front is the host's (historyLimitArgs).
    const envArgs = Object.entries(options.env)
      .filter(([, value]) => !value.includes("\n"))
      .flatMap(([key, value]) => ["-e", `${key}=${value}`]);
    return {
      command: "tmux",
      args: ["-L", BOX_TMUX_SERVER, ...historyLimitArgs(), "new-session", "-A", "-s", tmuxName(options.id), "-x", String(options.cols), "-y", String(options.rows), "-c", options.cwd, ...envArgs]
    };
  }
  if (sys.os === "win32") return { command: sys.shell, args: ["-NoLogo"] };
  return { command: sys.shell, args: ["-l"] };
}

/** Whether a failed tmux command says there is no such session (an exit code, or no tmux at all); else it was cut off. */
function tmuxAnswered(error: unknown): boolean {
  const code = (error as { code?: unknown } | null)?.code;
  return typeof code === "number" || code === "ENOENT";
}

/** Owns every terminal whose shell runs in a box. */
export class BoxTerminalManager {
  /** Emits "created" | "exited" | "updated" (SessionSummary), "closed" ({ id }), "activity" and "output" like the host backends. */
  readonly lifecycle = new EventEmitter();
  private readonly sessions = new Map<string, BoxTerminal>();
  /**
   * Terminals closed while their box was away (boxId → procIds): their processes are ended on
   * reconnect, and forgotten only once that succeeded (or the box is destroyed). Persisted to
   * `deps.pendingKillsFile`.
   */
  private readonly closedAway: Map<string, Set<string>>;
  /** procIds being ended right now (a reconnect while one runs does not start a second). */
  private readonly ending = new Set<string>();
  private saveQueue: Promise<void> = Promise.resolve();
  private persist: () => void = () => undefined;
  private shuttingDown = false;
  private readonly unsubscribe: (() => void)[] = [];

  constructor(private readonly deps: BoxTerminalDeps) {
    this.closedAway = readPendingKills(deps.pendingKillsFile);
    this.unsubscribe.push(
      deps.hub.onConnectionChange((boxId, connected) => {
        if (connected) void this.onBoxConnected(boxId);
        else this.onBoxDisconnected(boxId);
      }),
      deps.registry.onChange((boxId) => this.onBoxChanged(boxId))
    );
    // Shells owed an end from before a restart, in boxes already connected.
    for (const boxId of this.closedAway.keys()) {
      if (deps.hub.get(boxId)?.connected) void this.endClosedAway(boxId);
    }
  }

  /** Remember (or forget) that a closed terminal's shell is still owed an end. */
  private markClosedAway(boxId: string, procId: string, owed: boolean): void {
    const set = this.closedAway.get(boxId) ?? new Set<string>();
    if (owed === set.has(procId)) return;
    if (owed) set.add(procId);
    else set.delete(procId);
    if (set.size > 0) this.closedAway.set(boxId, set);
    else this.closedAway.delete(boxId);
    this.saveClosedAway();
  }

  /** A shell still to be ended: now if the box is there, else on its next connect. */
  private oweEnd(boxId: string, procId: string): void {
    this.markClosedAway(boxId, procId, true);
    if (this.deps.hub.get(boxId)?.connected) void this.endClosedAway(boxId);
  }

  /** Write the pending kills (atomically, in order); a failed write is logged and the memory copy stays. */
  private saveClosedAway(): void {
    const file = this.deps.pendingKillsFile;
    if (!file) return;
    const kills = [...this.closedAway].flatMap(([boxId, procIds]) => [...procIds].map((procId) => ({ boxId, procId })));
    const text = `${JSON.stringify({ version: 1, kills }, null, 2)}\n`;
    this.saveQueue = this.saveQueue
      .then(async () => {
        await mkdir(dirname(file), { recursive: true, mode: 0o700 });
        const tmp = `${file}.${process.pid}.${randomUUID()}.tmp`;
        await writeFile(tmp, text, { mode: 0o600 });
        await rename(tmp, file);
      })
      .catch((error: unknown) => {
        this.deps.logger?.warn("box terminal pending kills could not be saved", { error: error instanceof Error ? error.message : String(error) });
      });
  }

  /** End the shells of a box's terminals closed while it was away; each is forgotten once ended. */
  private async endClosedAway(boxId: string): Promise<void> {
    const away = this.closedAway.get(boxId);
    const connection = this.deps.hub.get(boxId);
    if (!away || !connection?.connected) return;
    await Promise.all(
      [...away].map(async (procId) => {
        if (this.ending.has(procId)) return;
        this.ending.add(procId);
        try {
          if (await this.terminate(connection, procId, null)) this.markClosedAway(boxId, procId, false);
        } finally {
          this.ending.delete(procId);
        }
      })
    );
  }

  /** Pending kills: box id → procIds (tests). */
  pendingKills(): Map<string, string[]> {
    return new Map([...this.closedAway].map(([boxId, procIds]) => [boxId, [...procIds]]));
  }

  /** Resolves once every pending-kills write queued so far is on disk (tests). */
  pendingKillsSaved(): Promise<void> {
    return this.saveQueue;
  }

  /** The host manager's immediate index write (it owns `sessions.json`). */
  setPersist(persist: () => void): void {
    this.persist = persist;
  }

  /** Stop listening to the hub and registry (tests, teardown). */
  dispose(): void {
    for (const off of this.unsubscribe.splice(0)) off();
  }

  has(id: string): boolean {
    return this.sessions.has(id);
  }

  /** The box a create request targets: its explicit `boxId`, else its project's box; null = this host. */
  targetBox(req: CreateSessionRequest): string | null {
    if (typeof req.boxId === "string" && req.boxId.length > 0) return req.boxId;
    const path = req.projectPath || req.cwd;
    if (!path) return null;
    const location = this.deps.registry.locate(path);
    return location.kind === "box" ? location.boxId : null;
  }

  async create(req: CreateSessionRequest, entry: RegistryEntry | undefined, order: number, boxId: string): Promise<SessionSummary> {
    const record = this.deps.registry.get(boxId);
    if (!record) throw new SessionError(`There is no box "${boxId}".`);
    if (record.state === "destroyed") throw new SessionError("This box was destroyed; it has no terminal to open.");
    if (!entry || !entry.enabled) throw new SessionError(`Registry entry "${req.refId}" is not available.`);
    if (entry.kind !== "shell") {
      throw new SessionError(
        `${entry.name} can't run in a box. Box projects offer plain shells and agent chats; terminal agents, IDEs and other launchers run on this host only.`
      );
    }
    const connection = this.deps.hub.get(boxId);
    if (!connection?.connected) throw new SessionError("The box is not connected right now. Try again once it is back.");

    const id = randomUUID();
    const cols = req.cols && req.cols > 0 ? req.cols : 80;
    const rows = req.rows && req.rows > 0 ? req.rows : 24;
    // An explicit box (a temporary box's "Watch") starts in the box user's home; a project
    // terminal in its project, as on the host.
    const cwd = req.cwd || (req.boxId ? connection.sys.home : req.projectPath) || connection.sys.home;
    const summary: BoxTerminal["summary"] = {
      id,
      kind: "shell",
      refId: entry.id,
      title: req.title || entry.name,
      projectPath: req.projectPath ?? "",
      cwd,
      cols,
      rows,
      status: "running",
      order,
      createdAt: new Date().toISOString(),
      boxId
    };
    const session = this.newTerminal(summary);
    session.offsetKnown = true;
    this.sessions.set(id, session);
    try {
      if (!(await this.spawn(session, connection))) throw new Error("The terminal was closed before its shell started.");
    } catch (error) {
      this.sessions.delete(id);
      session.tracker.dispose();
      // The box may run the shell all the same: it is owed an end like a tab closed while away.
      if (isLinkLost(error)) this.oweEnd(boxId, id);
      throw new SessionError(`Could not start a shell in the box: ${error instanceof Error ? error.message : String(error)}`);
    }
    // Typed like a keystroke, as on the host: it queues in the box PTY until the shell reads.
    const initial = req.initialCommand?.trim();
    if (initial) this.input(id, `${initial}\n`);
    this.lifecycle.emit("created", this.withActivity(session));
    this.persist();
    return this.withActivity(session);
  }

  private newTerminal(summary: BoxTerminal["summary"]): BoxTerminal {
    const tracker = new ActivityTracker((activity, cause) => {
      this.lifecycle.emit("activity", { id: summary.id, activity, cause, hasHookSource: tracker.hasHookSource, kind: summary.kind });
    });
    return { summary, proc: null, offset: 0, offsetKnown: false, buffer: new TerminalOutputRing(), tracker, emitter: new EventEmitter(), reattaching: false, reattachAgain: false, recoveries: 0 };
  }

  /** Whether the tab is still there, running, and the daemon is not shutting down: ask again after every await. */
  private isOpen(session: BoxTerminal): boolean {
    return !this.shuttingDown && this.sessions.get(session.summary.id) === session && session.summary.status === "running";
  }

  /** Start (or, for tmux, re-join) the terminal's process under its procId. False when the tab was closed meanwhile: no shell is left behind. */
  private async spawn(session: BoxTerminal, connection: BoxConnection): Promise<boolean> {
    const { id, cols, rows, boxId } = session.summary;
    const env: Record<string, string> = {
      TERM: "xterm-256color",
      COLORTERM: "truecolor",
      ...(await boxToolingEnv(connection, toolingFor(this.deps.tooling, boxId)))
    };
    if (!this.isOpen(session)) return false;
    const cwd = boxCwd(connection, session.summary.cwd);
    const { command, args } = boxShellCommand(connection, { id, cwd, cols, rows, env });
    const proc = connection.exec({ command, args, cwd, env, pty: { cols, rows, term: "xterm-256color" }, detach: { procId: id } });
    let wired = false;
    await waitSpawned(proc, () => {
      if (this.sessions.get(id) !== session) {
        void this.endShell(connection, boxId, id, proc);
        return;
      }
      wired = true;
      this.wire(session, proc, 0);
    });
    return wired;
  }

  private wire(session: BoxTerminal, proc: BoxProcess, startOffset: number): void {
    const { id } = session.summary;
    session.proc = proc;
    // A reattach that led here is over: the stream may already fail and need another.
    session.reattaching = false;
    session.offset = startOffset;
    const decoder = new StringDecoder("utf8");
    const onData = (chunk: Buffer): void => {
      if (this.sessions.get(id) !== session || session.proc !== proc) return;
      session.offset += chunk.length;
      session.recoveries = 0;
      const data = decoder.write(Buffer.from(chunk));
      if (!data) return;
      session.buffer.append(data);
      session.tracker.noteOutput(data);
      session.emitter.emit("output", data);
      // The merged "output" feeds the project's dev-server URL suggestions: only a shell in the
      // project's OWN box speaks for it (a temporary box's "Watch" tab sits in a host project).
      if (this.isProjectBox(session)) this.lifecycle.emit("output", { id, data });
    };
    proc.stdout.on("data", onData);
    proc.stderr.on("data", onData);
    proc.stdin.on("error", () => {
      // A write racing the process's end; the exit (or detach) says what happened.
    });
    proc.on("exit", (code) => {
      // Output that came with the exit can still be queued: deliver it while the process counts as this tab's.
      for (const stream of [proc.stdout, proc.stderr]) while (stream.read() !== null);
      void this.onProcessExit(session, proc, code);
    });
    proc.on("detached", () => {
      // The link dropped; the process keeps running in the box. Reattached on reconnect.
      if (session.proc === proc) session.proc = null;
    });
    proc.on("error", (error: Error) => {
      if (session.proc !== proc) return;
      session.proc = null;
      this.deps.logger?.warn("box terminal stream failed", { sessionId: id, boxId: session.summary.boxId, error: error.message });
      if (this.sessions.get(id) !== session || this.shuttingDown) return;
      session.recoveries += 1;
      if (session.recoveries > MAX_RECOVERIES) {
        this.markExited(session, null);
        return;
      }
      void this.reattach(session);
    });
  }

  private isProjectBox(session: BoxTerminal): boolean {
    if (!session.summary.projectPath) return false;
    const location = this.deps.registry.locate(session.summary.projectPath);
    return location.kind === "box" && location.boxId === session.summary.boxId;
  }

  private async onProcessExit(session: BoxTerminal, proc: BoxProcess, code: number | null): Promise<void> {
    if (session.proc !== proc) return;
    session.proc = null;
    if (!this.isOpen(session)) return;
    const { id, boxId } = session.summary;
    const connection = this.deps.hub.get(boxId);
    // A tmux client ending while its tmux session lives (detached with prefix-d, killed) is not
    // the shell ending: a new client re-joins it, as the tab still shows that shell.
    if (connection?.connected && connection.sys.tmux) {
      try {
        const alive = await this.tmuxAlive(connection, id);
        if (!this.isOpen(session)) return;
        if (alive) {
          await connection.request("proc.release", { procId: id }).catch(() => undefined);
          await this.spawn(session, connection);
          return;
        }
      } catch (error) {
        // Its shell may be alive in its tmux session: the tab stays running and is joined again.
        this.deps.logger?.warn("box terminal could not re-join its tmux session", { sessionId: id, boxId, error: error instanceof Error ? error.message : String(error) });
        if (isLinkLost(error)) await this.reattach(session);
        else this.reattachLater(session);
        return;
      }
    }
    this.markExited(session, code);
  }

  /**
   * Whether the terminal's tmux session exists. A `has-session` cut off by the link or its timeout
   * decides nothing: it is asked again while the link is up, then throws.
   */
  private async tmuxAlive(connection: BoxConnection, id: string): Promise<boolean> {
    for (let attempt = 1; ; attempt += 1) {
      try {
        await runInBox(connection, "tmux", ["-L", BOX_TMUX_SERVER, "has-session", "-t", tmuxName(id)], { timeout: 15_000 });
        return true;
      } catch (error) {
        if (tmuxAnswered(error)) return false;
        if (!connection.connected || attempt >= MAX_TMUX_ASKS) throw error;
      }
    }
  }

  private markExited(session: BoxTerminal, code: number | null): void {
    if (session.summary.status !== "running") return;
    const exitCode = code ?? 1;
    session.summary.status = "exited";
    session.summary.exitCode = exitCode;
    session.proc = null;
    session.emitter.emit("exit", exitCode);
    this.lifecycle.emit("exited", this.withActivity(session));
    session.tracker.noteExit();
    session.tracker.dispose();
    this.persist();
    const connection = this.deps.hub.get(session.summary.boxId);
    if (connection?.connected) void connection.request("proc.release", { procId: session.summary.id }).catch(() => undefined);
  }

  /** Re-establish a running terminal's stream after a reconnect or a restart (see the module doc). */
  private async reattach(session: BoxTerminal): Promise<void> {
    if (session.proc !== null || session.summary.status !== "running") return;
    if (session.reattaching) {
      // The one under way may be failing with a link that is gone: it starts over.
      session.reattachAgain = true;
      return;
    }
    const { id, boxId } = session.summary;
    const connection = this.deps.hub.get(boxId);
    if (!connection?.connected) return;
    session.reattaching = true;
    session.reattachAgain = false;
    // Once wired the reattach is over, and another may run by the time this returns.
    let wired = false;
    try {
      const listed = await connection.request("proc.list", {}).catch(() => null);
      if (!this.isOpen(session)) return;
      // A process a restarted orq-agent lost (stopped, its output gone) cannot be attached: as if it were not listed.
      const info = (listed ?? connection.detachedProcs()).find((proc) => proc.procId === id && proc.lost === undefined);
      if (info) {
        const start = Math.max(session.offsetKnown ? session.offset : info.bufferStart, info.bufferStart);
        // After a restart the hot ring is rebuilt from the box's buffer.
        if (!session.offsetKnown) session.buffer.clear();
        const proc = connection.attach(id, start);
        await waitSpawned(proc, () => {
          if (this.sessions.get(id) !== session) {
            proc.kill("SIGHUP");
            return;
          }
          wired = true;
          session.offsetKnown = true;
          this.wire(session, proc, start);
          // The tab may have been resized while the stream was gone (the resize then reached no
          // process): the PTY gets the tab's size again.
          try {
            proc.resize(session.summary.cols, session.summary.rows);
          } catch {
            // a stream that is gone again; the next reattach resends it
          }
        });
        return;
      }
      // The list of the last hello does not name a process started since.
      if (listed === null) throw new Error("The box's processes could not be listed.");
      if (connection.sys.tmux) {
        const alive = await this.tmuxAlive(connection, id);
        if (!this.isOpen(session)) return;
        if (alive) {
          wired = await this.spawn(session, connection);
          return;
        }
      }
      // Its shell ended while nobody watched (or the box restarted without tmux).
      this.markExited(session, null);
    } catch (error) {
      // Stays running; the next connect tries again, or the retry when the link stayed up.
      this.deps.logger?.warn("box terminal reattach failed", { sessionId: id, boxId, error: error instanceof Error ? error.message : String(error) });
      if (!isLinkLost(error)) this.reattachLater(session);
    } finally {
      if (!wired) {
        session.reattaching = false;
        if (session.reattachAgain) void this.reattach(session);
      }
    }
  }

  private reattachLater(session: BoxTerminal): void {
    setTimeout(() => {
      if (this.isOpen(session)) void this.reattach(session);
    }, REJOIN_RETRY_MS).unref();
  }

  private async onBoxConnected(boxId: string): Promise<void> {
    void this.endClosedAway(boxId);
    for (const session of [...this.sessions.values()]) {
      if (session.summary.boxId === boxId) await this.reattach(session);
    }
  }

  /** The link dropped: every stream of that box is gone (its processes are not). */
  private onBoxDisconnected(boxId: string): void {
    for (const session of this.sessions.values()) {
      if (session.summary.boxId === boxId) session.proc = null;
    }
  }

  private onBoxChanged(boxId: string): void {
    const record = this.deps.registry.get(boxId);
    if (record && record.state !== "destroyed") return;
    // A destroyed box takes its shells with it: the tabs show them as ended.
    for (const session of [...this.sessions.values()]) {
      if (session.summary.boxId === boxId) this.markExited(session, null);
    }
    if (this.closedAway.delete(boxId)) this.saveClosedAway();
  }

  /** End a closed terminal's shell; one that cannot be ended (the link dropped mid-way) is owed like one closed while away. */
  private async endShell(connection: BoxConnection, boxId: string, procId: string, proc: BoxProcess | null): Promise<void> {
    if (!(await this.terminate(connection, procId, proc))) this.oweEnd(boxId, procId);
  }

  /**
   * End a terminal's processes in the box: the process (SIGHUP, SIGKILL after a grace), then its
   * tmux session (a client that was still starting may create it until it ended), then its
   * release. True once nothing of it is left in the box.
   */
  private async terminate(connection: BoxConnection, procId: string, proc: BoxProcess | null): Promise<boolean> {
    const killTmuxSession = async (): Promise<void> => {
      if (!connection.sys.tmux) return;
      await runInBox(connection, "tmux", ["-L", BOX_TMUX_SERVER, "kill-session", "-t", tmuxName(procId)], { timeout: 15_000 }).catch((error: unknown) => {
        if (!tmuxAnswered(error)) throw error;
      });
    };
    try {
      let handle = proc;
      if (handle === null) {
        const info = (await connection.request("proc.list", {})).find((entry) => entry.procId === procId);
        if (!info?.running) {
          await killTmuxSession();
          if (info) await connection.request("proc.release", { procId });
          return true;
        }
        handle = connection.attach(procId, info.outputBytes);
      }
      const ended = new Promise<void>((resolve) => {
        if (handle.exitCode !== null || handle.signalCode !== null) {
          resolve();
          return;
        }
        handle.once("exit", () => resolve());
        handle.on("detached", () => resolve());
        handle.once("error", () => resolve());
      });
      handle.kill("SIGHUP");
      const grace = setTimeout(() => handle.kill("SIGKILL"), CLOSE_GRACE_MS);
      grace.unref?.();
      await ended;
      clearTimeout(grace);
      await killTmuxSession();
      // Still running (the link dropped mid-close): the release answers BUSY and this is retried.
      await connection.request("proc.release", { procId });
      return true;
    } catch (error) {
      this.deps.logger?.warn("box terminal close did not finish", { procId, error: error instanceof Error ? error.message : String(error) });
      return false;
    }
  }

  list(projectPath?: string): SessionSummary[] {
    const all = [...this.sessions.values()].map((s) => this.withActivity(s));
    return projectPath === undefined ? all : all.filter((s) => s.projectPath === projectPath);
  }

  get(id: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    return session ? this.withActivity(session) : undefined;
  }

  private withActivity(session: BoxTerminal): SessionSummary {
    return session.summary.status === "running" ? { ...session.summary, activity: session.tracker.snapshot() } : { ...session.summary };
  }

  /** Durable scrollback: the in-box tmux pane when there is one, else the hot ring. */
  async scrollback(id: string): Promise<string> {
    const session = this.sessions.get(id);
    if (!session) return "";
    const connection = this.deps.hub.get(session.summary.boxId);
    if (session.summary.status === "running" && connection?.connected && connection.sys.tmux) {
      const name = tmuxName(id);
      const tmux = (args: string[]) => runInBox(connection, "tmux", ["-L", BOX_TMUX_SERVER, ...args], { timeout: 15_000, maxBuffer: 16 * 1024 * 1024 });
      try {
        // Same alt-screen framing as the host's capturePane (tmux.ts).
        const alt = (await tmux(["display-message", "-p", "-t", name, "#{alternate_on}"])).stdout.trim() === "1";
        if (alt) return `\x1b[?1049h\x1b[H${(await tmux(["capture-pane", "-p", "-e", "-t", name])).stdout}`;
        const captured = (await tmux(captureArgs(name))).stdout;
        if (captured) return captured;
      } catch {
        // fall back to the hot ring
      }
    }
    return session.buffer.value();
  }

  activity(id: string): SessionActivity | undefined {
    return this.sessions.get(id)?.tracker.snapshot();
  }

  input(id: string, data: string): void {
    const session = this.sessions.get(id);
    session?.tracker.noteInput(Date.now());
    try {
      session?.proc?.stdin.write(data);
    } catch {
      // Best effort, as on the host: the stream can be freshly gone.
    }
  }

  resize(id: string, cols: number, rows: number): void {
    const session = this.sessions.get(id);
    if (!session || cols <= 0 || rows <= 0) return;
    try {
      session.proc?.resize(cols, rows);
    } catch {
      return;
    }
    if (session.summary.cols !== cols || session.summary.rows !== rows) {
      session.summary.cols = cols;
      session.summary.rows = rows;
      this.persist();
    }
  }

  rename(id: string, title: string, fallback: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    if (!session) return undefined;
    session.summary.title = title.trim() || fallback;
    this.lifecycle.emit("updated", this.withActivity(session));
    this.persist();
    return this.withActivity(session);
  }

  /** Apply the tab order of the ids this manager owns; true when one moved. */
  reorder(projectPath: string, ids: string[]): boolean {
    let changed = false;
    ids.forEach((id, index) => {
      const session = this.sessions.get(id);
      if (session && session.summary.projectPath === projectPath && session.summary.order !== index) {
        session.summary.order = index;
        this.lifecycle.emit("updated", this.withActivity(session));
        changed = true;
      }
    });
    if (changed) this.persist();
    return changed;
  }

  close(id: string): boolean {
    const session = this.sessions.get(id);
    if (!session) return false;
    this.sessions.delete(id);
    session.tracker.dispose();
    this.lifecycle.emit("closed", { id });
    this.persist();
    const proc = session.proc;
    session.proc = null;
    if (session.summary.status === "running") {
      const { boxId } = session.summary;
      const connection = this.deps.hub.get(boxId);
      if (connection?.connected) {
        void this.endShell(connection, boxId, id, proc);
      } else {
        this.markClosedAway(boxId, id, true);
      }
    }
    return true;
  }

  closeByProjectPrefix(prefix: string): void {
    for (const [id, session] of [...this.sessions]) {
      const project = session.summary.projectPath;
      if (project === prefix || project.startsWith(prefix + sep)) this.close(id);
    }
  }

  subscribe(id: string, onOutput: (data: string) => void, onExit: (code: number) => void): () => void {
    const session = this.sessions.get(id);
    if (!session) return () => undefined;
    session.emitter.on("output", onOutput);
    session.emitter.on("exit", onExit);
    return () => {
      session.emitter.off("output", onOutput);
      session.emitter.off("exit", onExit);
    };
  }

  /** Daemon shutdown: leave every shell running in its box (the next boot reattaches). */
  shutdown(): void {
    this.shuttingDown = true;
    for (const session of this.sessions.values()) session.proc = null;
  }

  /** `sessions.json` records of the running box terminals. */
  records(): SessionRecord[] {
    return [...this.sessions.values()]
      .filter((session) => session.summary.status === "running")
      .map(({ summary }) => ({
        id: summary.id,
        title: summary.title,
        order: summary.order,
        projectPath: summary.projectPath,
        refId: summary.refId,
        kind: summary.kind as SessionRecord["kind"],
        cwd: summary.cwd,
        createdAt: summary.createdAt,
        cols: summary.cols,
        rows: summary.rows,
        boxId: summary.boxId
      }));
  }

  /** Take over the box terminals read from `sessions.json` on boot; reattach the connected ones. */
  adopt(records: readonly SessionRecord[]): void {
    for (const record of records) {
      if (!record.boxId || this.sessions.has(record.id)) continue;
      const state = this.deps.registry.get(record.boxId)?.state;
      if (state === undefined || state === "destroyed") continue;
      const session = this.newTerminal({
        id: record.id,
        kind: "shell",
        refId: record.refId,
        title: record.title,
        projectPath: record.projectPath,
        cwd: record.cwd,
        cols: record.cols ?? 80,
        rows: record.rows ?? 24,
        status: "running",
        order: record.order,
        createdAt: record.createdAt,
        boxId: record.boxId
      });
      this.sessions.set(record.id, session);
      void this.reattach(session);
    }
  }

  /** This manager's share of `sessions.json`, for {@link composeIndexContributors}. */
  indexContributor(): SessionIndexContributor {
    return {
      records: () => this.records(),
      adopt: (records) => this.adopt(records),
      owns: (record) => typeof record.boxId === "string" && record.boxId.length > 0
    };
  }
}

/**
 * Several contributors to `sessions.json` as one (the host manager takes a
 * single one): records concatenated, each adopting the records it owns, the
 * pending-delete side table handed to those that keep one.
 */
export function composeIndexContributors(...contributors: SessionIndexContributor[]): SessionIndexContributor {
  return {
    records: () => contributors.flatMap((contributor) => contributor.records()),
    adopt: (records) => {
      for (const contributor of contributors) {
        const own = records.filter((record) => contributor.owns(record));
        if (own.length > 0) contributor.adopt(own);
      }
    },
    owns: (record) => contributors.some((contributor) => contributor.owns(record)),
    pendingThreadDeletes: () => contributors.flatMap((contributor) => contributor.pendingThreadDeletes?.() ?? []),
    adoptPendingThreadDeletes: (ids) => {
      for (const contributor of contributors) contributor.adoptPendingThreadDeletes?.(ids);
    }
  };
}

/**
 * One `ISessionManager` over the host backend and the box terminals. Every
 * surface keeps reading one session list; a create goes to the box when the
 * request names one or its project lives in one, else to the host backend,
 * which stays the only writer of `sessions.json` (the box terminals reach it
 * through {@link BoxTerminalManager.indexContributor}).
 */
export class BoxAwareSessionManager implements ISessionManager {
  readonly lifecycle = new EventEmitter();

  constructor(
    private readonly host: ISessionManager,
    private readonly box: BoxTerminalManager,
    private readonly entries: { get(id: string): RegistryEntry | undefined }
  ) {
    for (const event of ["created", "exited", "updated", "closed", "activity", "output"] as const) {
      this.host.lifecycle.on(event, (payload: unknown) => this.lifecycle.emit(event, payload));
      this.box.lifecycle.on(event, (payload: unknown) => this.lifecycle.emit(event, payload));
    }
    this.box.setPersist(() => this.host.persistIndexNow());
  }

  async create(req: CreateSessionRequest): Promise<SessionSummary> {
    const boxId = this.box.targetBox(req);
    if (boxId === null) return this.host.create(req);
    const order = this.list(req.projectPath ?? "").reduce((max, s) => Math.max(max, s.order), -1) + 1;
    return this.box.create(req, this.entries.get(req.refId), order, boxId);
  }

  list(projectPath?: string): SessionSummary[] {
    return [...this.host.list(projectPath), ...this.box.list(projectPath)].sort(
      (a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt)
    );
  }

  get(id: string): SessionSummary | undefined {
    return this.box.get(id) ?? this.host.get(id);
  }

  scrollback(id: string): Promise<string> {
    return this.box.has(id) ? this.box.scrollback(id) : this.host.scrollback(id);
  }

  activity(id: string): SessionActivity | undefined {
    return this.box.has(id) ? this.box.activity(id) : this.host.activity(id);
  }

  agentEvent(id: string, req: AgentEventRequest): boolean {
    // A box terminal is a plain shell: no managed hooks report for it.
    return this.box.has(id) ? false : this.host.agentEvent(id, req);
  }

  input(id: string, data: string): void {
    if (this.box.has(id)) this.box.input(id, data);
    else this.host.input(id, data);
  }

  resize(id: string, cols: number, rows: number): void {
    if (this.box.has(id)) this.box.resize(id, cols, rows);
    else this.host.resize(id, cols, rows);
  }

  /** A box terminal's resize crosses the link and can't be observed here; the host's can. */
  async settleResize(id: string, signal?: AbortSignal): Promise<void> {
    if (!this.box.has(id)) await this.host.settleResize?.(id, signal);
  }

  rename(id: string, title: string, opts?: { seed?: boolean }): SessionSummary | undefined {
    if (!this.box.has(id)) return this.host.rename(id, title, opts);
    const refId = this.box.get(id)?.refId ?? "";
    return this.box.rename(id, title, this.entries.get(refId)?.name ?? refId);
  }

  reorder(projectPath: string, ids: string[]): void {
    this.box.reorder(projectPath, ids);
    this.host.reorder(projectPath, ids);
  }

  close(id: string): boolean {
    return this.box.has(id) ? this.box.close(id) : this.host.close(id);
  }

  closeByProjectPrefix(prefix: string): void {
    this.box.closeByProjectPrefix(prefix);
    this.host.closeByProjectPrefix(prefix);
  }

  subscribe(id: string, onOutput: (data: string) => void, onExit: (code: number) => void): () => void {
    return this.box.has(id) ? this.box.subscribe(id, onOutput, onExit) : this.host.subscribe(id, onOutput, onExit);
  }

  shutdown(): void {
    this.box.shutdown();
    this.host.shutdown();
  }

  /** Box records come back through the host's reattach (the composed index contributor). */
  reattach(): Promise<void> {
    return this.host.reattach();
  }

  liveAccountIds(): Set<string> {
    // Box terminals are plain shells: they hold no account (and box sessions never refresh).
    return this.host.liveAccountIds();
  }

  unclaimedPanes(): string[] {
    return this.host.unclaimedPanes();
  }

  unclaimedAccountIds(): Set<string> {
    return this.host.unclaimedAccountIds();
  }

  releaseEndedPanes(): Promise<void> {
    return this.host.releaseEndedPanes();
  }

  persistIndexNow(): void {
    this.host.persistIndexNow();
  }
}
