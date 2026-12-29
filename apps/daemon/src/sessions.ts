import type { AgentEventRequest, CreateSessionRequest, RegistryEntry, SessionActivity, SessionSummary } from "@orquester/api";
import { type SessionRecord, type SessionsConfig, createDefaultSessionsConfig, parseSessionsConfig, sessionRecordSchema } from "@orquester/config";
import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";
import { homedir, tmpdir } from "node:os";
import { mkdir, mkdtemp, readFile, rename, rm, writeFile } from "node:fs/promises";
import { basename, dirname, join, sep } from "node:path";
import { spawn, type IPty } from "node-pty";
import { resumeArgsFor } from "@orquester/registry";
import type { RegistryService } from "./registry";
import {
  Tmux,
  sessionCommandShell,
  sessionEnvBase,
  sessionEnvCommand,
  sessionPath,
  tmuxAvailable,
  tmuxVersionOk
} from "./tmux";
import { sessionNodeOptions, sessionNodePreload } from "./plugins/session-env.ts";
import { ActivityTracker } from "./ansi-activity.ts";
import { TerminalOutputRing } from "./terminal-history.ts";
import { classifyAgentEvent } from "./agent-status.ts";

interface Session {
  summary: SessionSummary;
  /** Streaming PTY: `tmux attach -t orq-<id>`. Null once exited. */
  pty: IPty | null;
  /**
   * Hot replay ring (query traffic stripped). The direct backend's only
   * scrollback; on tmux, the fallback once the pane is gone — the durable source
   * there is capture-pane (survives daemon restarts), which this ring does not.
   */
  buffer: TerminalOutputRing;
  tracker: ActivityTracker;
  /** "output" (data), "exit" (code), and "closed" when the session is closed. */
  emitter: EventEmitter;
  /** A size the attach PTY was resized to that tmux has not been seen to apply yet (tmux backend). */
  pendingSize?: { cols: number; rows: number };
}

/**
 * How many times {@link SessionManager.settleResize} asks tmux before giving
 * up. Each check runs after the session's next output, so a busy session can't
 * turn the wait into a burst of tmux calls.
 */
const MAX_RESIZE_CHECKS = 20;

/**
 * Resolves on the session's next output, its exit or close, or `signal`.
 * Armed synchronously, so output arriving while the caller awaits something
 * else is not missed. `cancel` removes the listeners.
 */
function nextSessionEvent(emitter: EventEmitter, signal?: AbortSignal): { promise: Promise<void>; cancel: () => void } {
  let cancel = () => {};
  const promise = new Promise<void>((resolve) => {
    const done = () => {
      cancel();
      resolve();
    };
    cancel = () => {
      emitter.off("output", done);
      emitter.off("exit", done);
      emitter.off("closed", done);
      signal?.removeEventListener("abort", done);
    };
    emitter.on("output", done);
    emitter.on("exit", done);
    emitter.on("closed", done);
    signal?.addEventListener("abort", done);
  });
  return { promise, cancel };
}

export class SessionError extends Error {}

/**
 * `CreateSessionRequest.initialCommand` as keystrokes, or undefined for nothing
 * to type. The command is TYPED into the fresh PTY (newline appended) exactly
 * like a client keystroke — the shell decides what to run with it; the daemon
 * never executes it out-of-band and never quotes or rewrites it. The route
 * bounds/validates the string (length + no control bytes); this only appends
 * the newline and drops a blank one.
 */
function initialCommandKeys(raw: string | undefined): string | undefined {
  const trimmed = raw?.trim();
  return trimmed ? `${trimmed}\n` : undefined;
}

/**
 * The session backend contract the daemon (index.ts) talks to. Two
 * implementations exist: {@link SessionManager} (tmux-backed, survives a daemon
 * restart) and {@link LocalSessionManager} (direct node-pty, used where tmux is
 * unavailable — Windows, stock macOS). They are interchangeable from the
 * daemon's point of view; only persistence/reattach differs. `reattach` and
 * `shutdown` are still present on the local backend (they just don't persist).
 */
export interface ISessionManager {
  /** Emits "created" | "exited" | "updated" (SessionSummary), "closed" ({ id }), and "activity" ({ id, activity, cause, hasHookSource, kind }). */
  readonly lifecycle: EventEmitter;
  create(req: CreateSessionRequest): Promise<SessionSummary>;
  list(projectPath?: string): SessionSummary[];
  get(id: string): SessionSummary | undefined;
  /** Durable (tmux) or hot-ring (local) scrollback for a (re)connecting client. */
  scrollback(id: string): Promise<string>;
  activity(id: string): SessionActivity | undefined;
  /** Apply a managed-hook event to a session's tracker. False = unknown session. */
  agentEvent(id: string, req: AgentEventRequest): boolean;
  input(id: string, data: string): void;
  resize(id: string, cols: number, rows: number): void;
  /**
   * Resolves once the backend has applied the session's latest resize, so a
   * snapshot taken next is at that size; at once when there is nothing to wait
   * for, and early on `signal`. Absent where a resize applies synchronously
   * (direct node-pty) or can't be observed.
   */
  settleResize?(id: string, signal?: AbortSignal): Promise<void>;
  /**
   * `opts.seed` marks a title the CLIENT auto-generated from the thread's
   * first message rather than one the user typed. Only the
   * chat backend cares: a seed stays replaceable by a provider retitle, a
   * manual rename never is. PTY sessions ignore it.
   */
  rename(id: string, title: string, opts?: { seed?: boolean }): SessionSummary | undefined;
  reorder(projectPath: string, ids: string[]): void;
  close(id: string): boolean;
  /** Close every session whose project is `prefix` (exact) or under it (`prefix + sep`). */
  closeByProjectPrefix(prefix: string): void;
  subscribe(id: string, onOutput: (data: string) => void, onExit: (code: number) => void): () => void;
  /** Daemon shutdown: detach (tmux) or terminate (local) without forgetting state. */
  shutdown(): void;
  /** Reattach to surviving sessions on boot (no-op for the local backend). */
  reattach(): Promise<void>;
  /** Account ids currently in use by a running session (for the idle-account refresher). */
  liveAccountIds(): Set<string>;
  /**
   * Panes that survived a boot whose index could not be read: alive, in no list, their account
   * unknown. Known once `reattach()` has settled; none on a backend whose terminals end with it.
   */
  unclaimedPanes(): string[];
  /**
   * Ask for an immediate write of the reattach index. Exists because a second
   * owner of the same file (the agent-chat tabs)
   * contributes records through {@link SessionManagerOptions.indexContributor}
   * and must be able to make a change durable without becoming a second writer.
   */
  persistIndexNow(): void;
}

/**
 * A second source of `sessions.json` records sharing this manager's index file
 * (chat tabs are records in the same file). The manager
 * stays the ONLY writer — two atomic writers would race each other's rename —
 * and hands the contributor the records it read on boot.
 */
export interface SessionIndexContributor {
  /** Records to persist alongside the PTY sessions. */
  records(): SessionRecord[];
  /** The contributor's own records as read from the index, on boot. */
  adopt(records: readonly SessionRecord[]): void;
  /** True when this id belongs to the contributor (so reattach skips it). */
  owns(record: SessionRecord): boolean;
  /**
   * Side-table the contributor keeps in the same file: agent-chat threads whose
   * tab is closed but whose host-side delete is not acknowledged yet. Persisted
   * here because the retry must survive a daemon restart.
   */
  pendingThreadDeletes?(): string[];
  adoptPendingThreadDeletes?(ids: readonly string[]): void;
}

/**
 * Optional hook consulted at session-create time for extra env vars (and force-fail).
 * Return null/undefined to leave the launch alone. Throw SessionError to reject create.
 */
type ResolveSessionExtraEnv = (
  entry: RegistryEntry,
  ctx: { accountId?: string }
) =>
  | Promise<{ env: Record<string, string>; unset?: string[]; accountId?: string } | null>
  | { env: Record<string, string>; unset?: string[]; accountId?: string } | null;

interface SessionManagerOptions {
  resolveExtraEnv?: ResolveSessionExtraEnv;
  /** Absolute path to the daemon's unix socket, injected into agent sessions for hook delivery. */
  daemonSockPath?: string;
  /** Fire-and-forget notification that an agent session is launching (hook installers). */
  /**
   * Awaited before the agent process spawns so managed hooks are on disk when
   * the agent reads its config on startup. Must never reject.
   */
  onAgentLaunch?: (entry: RegistryEntry, launchEnv: Record<string, string>) => void | Promise<void>;
  /**
   * Agent-chat tabs sharing `sessions.json`. Their records are
   * merged into every write and handed back on boot; this manager never
   * interprets them.
   */
  indexContributor?: SessionIndexContributor;
}

/**
 * Pick the session backend for this host: the tmux-backed manager only when a
 * `tmux` binary is on PATH AND it is >= 3.2 (the VPS, plus any Linux/macOS dev
 * box with a recent tmux), else the direct node-pty backend. This is what keeps
 * the desktop built-in daemon working on Windows and on a stock macOS without
 * Homebrew tmux — there every tmux invocation would ENOENT, so we never construct
 * the tmux backend at all. The version gate matters too: the tmux backend needs
 * `new-session -e KEY=VAL` and `window-size latest` (both 3.2+), so on an older
 * tmux (some Ubuntu LTS / Homebrew boxes ship 3.0/3.1) we must ALSO fall back —
 * otherwise every create would fail on the unknown `-e` flag and all terminals
 * would be unusable. Persistence/reattach (Phase 2's goal) only apply to the tmux
 * backend; the local fallback restores the prior, non-persistent direct-PTY
 * behavior.
 */
export function createSessionManager(
  registry: RegistryService,
  tmux: Tmux,
  indexPath: string,
  options: SessionManagerOptions = {}
): ISessionManager {
  if (tmuxAvailable() && tmuxVersionOk()) {
    console.log("sessions: tmux-backed backend (sessions persist across daemon restarts)");
    return new SessionManager(registry, tmux, indexPath, options);
  }
  console.log(
    "sessions: usable tmux (>= 3.2) not found on PATH — using direct node-pty backend " +
      "(sessions do NOT survive a daemon restart; install tmux >= 3.2 to enable persistence)"
  );
  return new LocalSessionManager(registry, options, indexPath);
}

function buildLaunchCommand(
  entry: RegistryEntry,
  opts: { tmux: boolean; resumeArgs?: readonly string[] }
): { bin: string; args: string[] } {
  const bin = entry.resolvedBin ?? "";
  const entryArgs = entry.args ?? [];

  if (entry.kind === "shell") {
    return {
      bin,
      args: opts.tmux && !entryArgs.includes("-l") && !entryArgs.includes("--login") ? [...entryArgs, "-l"] : entryArgs
    };
  }

  // Resume args go LAST, after the entry's own flags: codex resumes through a
  // `resume <id>` subcommand, and a subcommand has to follow the global options.
  const baseArgs = opts.resumeArgs?.length ? [...entryArgs, ...opts.resumeArgs] : entryArgs;

  if (entry.launchViaShell) {
    const shell = sessionCommandShell();
    if (shell) {
      const commandFlag = basename(shell) === "bash" ? "-lc" : "-c";
      const envCommand = sessionEnvCommand();
      if (envCommand) {
        return {
          bin: envCommand,
          args: [`SHELL=${shell}`, shell, commandFlag, '"$@"', "orquester-launch", bin, ...baseArgs]
        };
      }
      return {
        bin: shell,
        args: [commandFlag, '"$@"', "orquester-launch", bin, ...baseArgs]
      };
    }
  }

  return { bin, args: baseArgs };
}

/**
 * Ids come from the agents' own history dirs (uuids, or a filename stem), so
 * anything outside that shape is a client bug or an attack and is dropped
 * rather than launched. Every backend passes argv as an array — tmux `run()`
 * uses execFile, node-pty spawns directly, and the addon-env wrapper script
 * shell-quotes — but a launch command is the wrong place to trust input. The
 * leading char excludes `-` so an id can never arrive at the agent as a flag.
 */
const CONVERSATION_ID = /^[\w.][\w.\-/]*$/;

export function resumeLaunchArgs(entry: RegistryEntry, conversationId: unknown): string[] {
  // `unknown`, not `string | undefined`: the value arrives straight off the
  // wire, so a number/object must be treated as absent rather than throw.
  const id = typeof conversationId === "string" ? conversationId.trim() : "";
  // A `..` segment can never name a real conversation, and an agent that
  // resolves the id inside its own history dir would walk out of it.
  if (!id || !CONVERSATION_ID.test(id) || id.split("/").includes("..")) {
    return [];
  }
  return resumeArgsFor(entry.id, id);
}

function shellQuote(s: string): string {
  if (/^[a-zA-Z0-9_./:@%+=-]+$/.test(s)) return s;
  return `'${s.replace(/'/g, `'\\''`)}'`;
}

export async function writeAddonEnvLaunchScript(
  launch: { bin: string; args: string[] },
  env: Record<string, string>,
  unset: string[] = []
): Promise<{ bin: string; args: string[]; cleanup: () => Promise<void> }> {
  const entries = Object.entries(env).filter(
    ([key, value]) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(key) && !value.includes("\0")
  );
  const unsets = unset.filter((key) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(key));
  if (entries.length === 0 && unsets.length === 0) {
    return { ...launch, cleanup: async () => undefined };
  }

  const shell = sessionCommandShell();
  if (!shell) {
    throw new SessionError("No usable shell found to prepare addon launch environment.");
  }

  const dir = await mkdtemp(join(tmpdir(), "orquester-launch-"));
  const script = join(dir, "launch.sh");
  const exports = entries.map(([key, value]) => `export ${key}=${shellQuote(value)}`);
  const unsetLines = unsets.map((key) => `unset ${key}`);
  const command = [shellQuote(launch.bin), ...launch.args.map(shellQuote)].join(" ");
  const cleanup = () => rm(dir, { recursive: true, force: true });
  await writeFile(
    script,
    [
      "#!/bin/sh",
      'script_dir=${0%/*}',
      'rm -f -- "$0"',
      'rmdir "$script_dir" 2>/dev/null || true',
      ...unsetLines,
      ...exports,
      `exec ${command}`,
      ""
    ].join("\n"),
    { encoding: "utf8", mode: 0o600 }
  ).catch(async (error: unknown) => {
    await cleanup().catch(() => undefined);
    throw error;
  });
  return { bin: shell, args: [script], cleanup };
}

/**
 * Owns every live session. Each session's command runs inside a DEDICATED tmux
 * server (fixed socket); the daemon talks to it through a thin `tmux attach`
 * PTY. Because the command lives in tmux (not as a child of node), it survives a
 * daemon restart — on boot we reconcile live tmux sessions against sessions.json
 * and re-create the attach PTYs. Open sessions for a project are its tabs.
 */
export class SessionManager implements ISessionManager {
  private sessions = new Map<string, Session>();
  /** What `sessions.json` held that this build cannot read, written back as found. */
  private indexPreserved: SessionsIndexPreserved = NOTHING_PRESERVED;
  /** Why `sessions.json` may not be written this run (it could not be read), or null. */
  private indexBlocked: string | null = null;
  /** Coalesces resize-driven index writes (≤ one per second) so the latest size persists. */
  private persistTimer: ReturnType<typeof setTimeout> | null = null;
  /** Emits "created" | "exited" | "updated" (SessionSummary), "closed" ({ id }), and "activity" ({ id, activity, cause, hasHookSource, kind }). */
  readonly lifecycle = new EventEmitter();

  constructor(
    private readonly registry: RegistryService,
    private readonly tmux: Tmux,
    /** <appdir>/daemon/sessions.json — the reattach index. */
    private readonly indexPath: string,
    private readonly options: SessionManagerOptions = {}
  ) {}

  async create(req: CreateSessionRequest): Promise<SessionSummary> {
    const entry = this.registry.get(req.refId);
    if (!entry?.resolvedBin || !entry.enabled) {
      throw new SessionError(`Registry entry "${req.refId}" is not available.`);
    }

    let extraEnv: Record<string, string> = {};
    let unsetEnv: string[] = [];
    // The EFFECTIVE account the session runs under (explicit → per-agent default),
    // as resolved by the env hook — NOT the raw request value. Recording this
    // (rather than req.accountId) keeps liveAccountIds() honest: a session riding
    // the default, or an explicit System launch, is reported as the account it
    // actually uses, so the idle-account refresher never rotates a live account's
    // single-use refresh token.
    let accountId: string | undefined;
    try {
      const resolved = await this.options.resolveExtraEnv?.(entry, { accountId: req.accountId });
      if (resolved) {
        extraEnv = resolved.env;
        unsetEnv = resolved.unset ?? [];
        accountId = resolved.accountId;
      }
    } catch (error) {
      throw error instanceof SessionError
        ? error
        : new SessionError(error instanceof Error ? error.message : String(error));
    }

    const cols = req.cols && req.cols > 0 ? req.cols : 80;
    const rows = req.rows && req.rows > 0 ? req.rows : 24;
    const cwd = req.cwd || req.projectPath || homedir();
    const id = randomUUID();
    const projectPath = req.projectPath ?? "";
    // Append to the end of this project's tab strip.
    const maxOrder = [...this.sessions.values()]
      .filter((s) => s.summary.projectPath === projectPath)
      .reduce((max, s) => Math.max(max, s.summary.order), -1);

    const summary: SessionSummary = {
      id,
      kind: entry.kind,
      refId: entry.id,
      accountId,
      title: req.title || entry.name,
      projectPath,
      cwd,
      cols,
      rows,
      status: "running",
      order: maxOrder + 1,
      createdAt: new Date().toISOString()
    };

    const tracker = new ActivityTracker((activity, cause) => {
      this.lifecycle.emit("activity", {
        id,
        activity,
        cause,
        hasHookSource: tracker.hasHookSource,
        kind: summary.kind
      });
    });
    const session: Session = { summary, pty: null, buffer: new TerminalOutputRing(), tracker, emitter: new EventEmitter() };
    this.sessions.set(id, session);

    // 1) Spawn the command INSIDE tmux (detached), 2) attach a streaming PTY to
    // it. tmux owns the process group, so a daemon restart leaves it running.
    // The pane inherits the tmux server's global environment (seeded from
    // sessionEnvBase() — the daemon's env minus ORQUESTER_* secrets — by the
    // client that started the server) plus the session's `-e` vars, and its
    // PATH from the new-session client (Tmux.run sets the session PATH there).
    // Registry env is non-secret and can use tmux -e; addon env may contain
    // launch credentials, so the tmux backend injects it through a private
    // one-shot wrapper script instead of argv-visible -e.
    const env = {
      TERM: "xterm-256color",
      COLORTERM: "truecolor",
      ...entry.env
    } as Record<string, string>;

    // The plugins' NODE_OPTIONS preload, appended after the
    // launcher env is applied, as on the direct backend: to nothing when the
    // launcher unsets NODE_OPTIONS, else to the addon wrapper's value when it
    // sets one, else the entry's `-e` one, else the server's global one. The
    // result goes where it takes effect last — the wrapper (its unset/export
    // run after `-e`) when the launcher touches NODE_OPTIONS, else this
    // session's own `-e`; never the global env, which every session on the
    // server shares.
    let addonEnv = extraEnv;
    if (sessionNodePreload() !== null) {
      const unsets = unsetEnv.includes("NODE_OPTIONS");
      const fromWrapper = unsets || extraEnv.NODE_OPTIONS !== undefined;
      const existing = unsets
        ? undefined
        : fromWrapper
          ? extraEnv.NODE_OPTIONS
          : (env.NODE_OPTIONS ?? (await this.tmux.inheritedEnvValue("NODE_OPTIONS")));
      const nodeOptions = sessionNodeOptions(existing);
      if (nodeOptions !== undefined) {
        if (fromWrapper) {
          addonEnv = { ...extraEnv, NODE_OPTIONS: nodeOptions };
        } else {
          env.NODE_OPTIONS = nodeOptions;
        }
      }
    }

    if (entry.kind === "agent") {
      env.ORQUESTER_SESSION_ID = id;
      if (this.options.daemonSockPath) {
        env.ORQUESTER_DAEMON_SOCK = this.options.daemonSockPath;
      }
      try {
        // Await: the agent reads its config at startup, so the managed-hook
        // install must complete (or fail) before the process spawns.
        await this.options.onAgentLaunch?.(entry, extraEnv);
      } catch {
        // hook installation is best-effort; never blocks a session launch
      }
    }

    // A bare shell launched via `tmux new-session -- bash` runs non-interactively
    // and exits immediately (status 1) — unlike LocalSessionManager's node-pty,
    // which gives the shell an interactive controlling terminal so bare `bash`
    // works. Launch shell-kind entries as LOGIN shells (`-l`, what a terminal
    // emulator does), so they behave as a real interactive terminal shell and
    // persist. Some agents (OpenCode on locked service users) also need to be
    // spawned as a child of a real shell, matching the path that works from a
    // Bash tab while preserving direct binary resolution/version checks.
    const baseLaunch = buildLaunchCommand(entry, {
      tmux: true,
      resumeArgs: resumeLaunchArgs(entry, req.resumeConversationId)
    });
    let wrapped: Awaited<ReturnType<typeof writeAddonEnvLaunchScript>> | undefined;
    try {
      wrapped = await writeAddonEnvLaunchScript(baseLaunch, addonEnv, unsetEnv);
      await this.tmux.newSession({ id, cols, rows, cwd, env, bin: wrapped.bin, args: wrapped.args });
    } catch (error) {
      this.sessions.delete(id);
      await wrapped?.cleanup();
      throw new SessionError(error instanceof Error ? error.message : String(error));
    }
    const cleanupTimer = setTimeout(() => {
      void wrapped.cleanup();
    }, 30_000);
    cleanupTimer.unref?.();

    if (this.sessions.get(id) !== session) {
      void this.tmux.killSession(id);
      throw new SessionError("Session was closed before launch completed.");
    }
    try {
      this.attach(session);
    } catch (error) {
      this.sessions.delete(id);
      void this.tmux.killSession(id);
      throw new SessionError(error instanceof Error ? error.message : String(error));
    }

    // Type the launch command as soon as the attach PTY exists. Ordering is
    // safe without any delay: the bytes queue in the attach client's stdin (and
    // then in the pane's tty) until the shell's first read, so unlike a
    // client-side "sleep then send an input frame" it cannot be dropped by a
    // reconnecting socket or land before the tab is streaming.
    const initialKeys = initialCommandKeys(req.initialCommand);
    if (initialKeys) {
      this.input(id, initialKeys);
    }

    this.lifecycle.emit("created", this.withActivity(session));
    void this.persistIndex();
    return this.withActivity(session);
  }

  /**
   * Open (or re-open, after restart) the streaming `tmux attach` PTY for a
   * session and wire its data/exit into the session's emitter + lifecycle.
   */
  private attach(session: Session): void {
    const { id } = session.summary;
    // Strip the multiplexer vars before spawning: when the daemon itself was
    // launched from inside a tmux pane (the common dev case — `pnpm dev:daemon`
    // / `dev:daemon:bare` / `tsx cli.ts` run in tmux, exactly the
    // restart-survival path), `$TMUX`/`$TMUX_PANE` are in process.env and
    // node-pty passes them straight through to the child. tmux applies its
    // nesting guard to `attach` REGARDLESS of the `-S` socket and refuses
    // ("sessions should be nested with care, unset $TMUX to force"), so the
    // attach client would exit immediately and the tab would stay silently
    // blank/frozen. (`new-session -d` is not subject to the check, so the
    // headless session is created fine — making the failure invisible.)
    const cleanEnv = sessionEnvBase();
    const pty = spawn("tmux", this.tmux.attachArgs(id), {
      name: "xterm-256color",
      cwd: session.summary.cwd,
      cols: session.summary.cols,
      rows: session.summary.rows,
      env: { ...cleanEnv, TERM: "xterm-256color", COLORTERM: "truecolor" } as Record<string, string>
    });
    session.pty = pty;

    pty.onData((data) => {
      if (this.sessions.get(id) !== session) {
        return;
      }
      session.buffer.append(data);
      session.tracker.noteOutput(data);
      session.emitter.emit("output", data);
      this.lifecycle.emit("output", { id, data });
    });
    pty.onExit(({ exitCode }) => {
      // If close()/closeAll() already removed (or replaced) this session, the PTY
      // death is the side effect of our own kill — not a real command exit. Bail
      // so we don't emit a trailing "exited" AFTER "closed" (which would
      // resurrect a ghost tab in the UI via upsertSession).
      if (this.sessions.get(id) !== session) {
        session.pty = null;
        return;
      }
      // The attach PTY exits when the tmux SESSION ends (command exited, default
      // remain-on-exit off) OR when the daemon dies and the master hangs up. We
      // disambiguate via tmux: if the session is still alive the daemon is just
      // shutting down — leave status running so the next boot reattaches.
      void this.tmux.hasSession(id).then((alive) => {
        // Closed while tmux was asked: "closed" is out already, as above.
        if (alive || this.sessions.get(id) !== session) {
          session.pty = null;
          return;
        }
        session.summary.status = "exited";
        session.summary.exitCode = exitCode;
        session.pty = null;
        session.emitter.emit("exit", exitCode);
        this.lifecycle.emit("exited", this.withActivity(session));
        // A finished process needs the user's eyes: raise "finished" attention.
        // AFTER the "exited" broadcast, because that summary carries no activity
        // (withActivity drops it for a non-running session) and a client that
        // resets its activity on exit must see the stamp arrive last.
        session.tracker.noteExit();
        session.tracker.dispose();
        void this.persistIndex();
      });
    });
  }

  list(projectPath?: string): SessionSummary[] {
    const all = [...this.sessions.values()]
      .map((s) => this.withActivity(s))
      .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt));
    return projectPath === undefined ? all : all.filter((s) => s.projectPath === projectPath);
  }

  get(id: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    return session ? this.withActivity(session) : undefined;
  }

  liveAccountIds(): Set<string> {
    const ids = new Set<string>();
    for (const s of this.sessions.values()) {
      if (s.summary.status === "running" && s.summary.accountId) ids.add(s.summary.accountId);
    }
    return ids;
  }

  unclaimedPanes(): string[] {
    return unclaimedPanesOf(this.indexPreserved);
  }

  /**
   * Durable scrollback for a (re)connecting client: tmux capture-pane (survives
   * restarts), falling back to the hot in-memory ring if tmux returns nothing
   * (e.g. an already-exited session whose tmux pane is gone).
   */
  async scrollback(id: string): Promise<string> {
    const session = this.sessions.get(id);
    if (!session) {
      return "";
    }
    if (session.summary.status === "running") {
      const captured = await this.tmux.capturePane(id);
      if (captured) {
        return captured;
      }
    }
    return session.buffer.value();
  }

  /** Synchronous hot-ring snapshot. */
  buffer(id: string): string {
    return this.sessions.get(id)?.buffer.value() ?? "";
  }

  activity(id: string): SessionActivity | undefined {
    return this.sessions.get(id)?.tracker.snapshot();
  }

  agentEvent(id: string, req: AgentEventRequest): boolean {
    const session = this.sessions.get(id);
    if (!session || session.summary.status !== "running") {
      return false;
    }
    const cls = classifyAgentEvent(req.source, req.event, req.payload);
    session.tracker.noteHookSource();
    if (cls !== null) {
      session.tracker.applyHookEvent(cls);
    }
    return true;
  }

  /**
   * Boundary summary carrying live activity for a running session (never
   * persisted). Exited sessions return the bare summary — no activity.
   */
  private withActivity(session: Session): SessionSummary {
    return session.summary.status === "running"
      ? { ...session.summary, activity: session.tracker.snapshot() }
      : { ...session.summary };
  }

  input(id: string, data: string): void {
    const session = this.sessions.get(id);
    session?.tracker.noteInput(Date.now());
    try {
      session?.pty?.write(data);
    } catch {
      // Best-effort: the PTY can be freshly dead (exit in flight) — see resize().
    }
  }

  resize(id: string, cols: number, rows: number): void {
    const session = this.sessions.get(id);
    if (session?.pty && cols > 0 && rows > 0) {
      // Resizing the attach PTY drives tmux (window-size latest); tmux then
      // resizes the pane the command sees.
      try {
        session.pty.resize(cols, rows);
      } catch {
        // ioctl ENOTTY: the attach PTY died (command exited) but onExit hasn't
        // cleared session.pty yet. The raw /ws message handler has no Fastify
        // error net, so letting this throw would kill the whole daemon.
        return;
      }
      if (session.summary.cols !== cols || session.summary.rows !== rows) {
        session.summary.cols = cols;
        session.summary.rows = rows;
        // tmux applies it once its client has handled the SIGWINCH (settleResize).
        session.pendingSize = { cols, rows };
        // Persist the new size (coalesced) so a daemon restart reattaches at it
        // rather than the 80×24 default — see reattach().
        this.schedulePersist();
      }
    }
  }

  /**
   * Wait for tmux to apply the latest resize: the attach PTY's ioctl only
   * signals the tmux client, which tells the server, which resizes the pane and
   * redraws the client. So check the client's size in tmux now and again after
   * each output chunk (that redraw is output), never on a timer.
   */
  async settleResize(id: string, signal?: AbortSignal): Promise<void> {
    const session = this.sessions.get(id);
    for (let checks = 0; checks < MAX_RESIZE_CHECKS; checks += 1) {
      const target = session?.pendingSize;
      if (!session || !target || !session.pty || signal?.aborted || this.sessions.get(id) !== session) {
        return;
      }
      const next = nextSessionEvent(session.emitter, signal);
      const sizes = await this.tmux.clientSizes(id);
      if (sizes.some((size) => size.cols === target.cols && size.rows === target.rows)) {
        next.cancel();
        if (session.pendingSize === target) {
          session.pendingSize = undefined;
        }
        return;
      }
      await next.promise;
    }
  }

  /** Immediate index write requested by the agent-chat contributor. */
  persistIndexNow(): void {
    void this.persistIndex();
  }

  /** Persist the index ≤ once/second; coalesces a burst of resizes into one write. */
  private schedulePersist(): void {
    if (this.persistTimer) {
      return;
    }
    this.persistTimer = setTimeout(() => {
      this.persistTimer = null;
      void this.persistIndex();
    }, 1000);
  }

  /** Rename a session's tab; empty title reverts to the registry default name. */
  rename(id: string, title: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    if (!session) {
      return undefined;
    }
    const trimmed = title.trim();
    const fallback = this.registry.get(session.summary.refId)?.name ?? session.summary.refId;
    session.summary.title = trimmed || fallback;
    this.lifecycle.emit("updated", this.withActivity(session));
    void this.persistIndex();
    return this.withActivity(session);
  }

  /** Reassign per-project tab order from an ordered id list (unknown ids ignored). */
  reorder(projectPath: string, ids: string[]): void {
    let changed = false;
    ids.forEach((id, index) => {
      const session = this.sessions.get(id);
      if (session && session.summary.projectPath === projectPath && session.summary.order !== index) {
        session.summary.order = index;
        this.lifecycle.emit("updated", this.withActivity(session));
        changed = true;
      }
    });
    if (changed) {
      void this.persistIndex();
    }
  }

  /** Kill the tmux session (if running) and forget it. Returns false if unknown. */
  close(id: string): boolean {
    const session = this.sessions.get(id);
    if (!session) {
      return false;
    }
    try {
      session.pty?.kill();
    } catch {
      /* attach client already gone */
    }
    // Kill the tmux session too — otherwise the command keeps running headless
    // and would be re-adopted on the next boot.
    void this.tmux.killSession(id);
    session.tracker.dispose();
    this.sessions.delete(id);
    session.emitter.emit("closed");
    this.lifecycle.emit("closed", { id });
    void this.persistIndex();
    return true;
  }

  /**
   * Close every session whose project is `prefix` (exact, e.g. delete-project)
   * or lives under it (`prefix + sep`, e.g. delete-workspace). Reuses close(),
   * so each emits "closed" (clients drop the tab).
   */
  closeByProjectPrefix(prefix: string): void {
    for (const [id, session] of [...this.sessions]) {
      const project = session.summary.projectPath;
      if (project === prefix || project.startsWith(prefix + sep)) {
        this.close(id);
      }
    }
  }

  /** Stream a session's output/exit to one client. Returns an unsubscribe fn. */
  subscribe(
    id: string,
    onOutput: (data: string) => void,
    onExit: (code: number) => void
  ): () => void {
    const session = this.sessions.get(id);
    if (!session) {
      return () => undefined;
    }
    session.emitter.on("output", onOutput);
    session.emitter.on("exit", onExit);
    return () => {
      session.emitter.off("output", onOutput);
      session.emitter.off("exit", onExit);
    };
  }

  /**
   * Detach every attach PTY WITHOUT killing the tmux sessions (daemon shutdown).
   * The commands keep running in tmux; the next boot reattaches. Use close()/
   * closeByProjectPrefix to actually terminate a session.
   */
  shutdown(): void {
    for (const session of this.sessions.values()) {
      try {
        session.pty?.kill();
      } catch {
        /* already gone */
      }
      session.pty = null;
    }
  }

  /** Kill everything (tmux sessions included). Test/teardown helper. */
  closeAll(): void {
    for (const id of [...this.sessions.keys()]) {
      this.close(id);
    }
  }

  /**
   * Reattach to surviving tmux sessions on boot. Reconciles live `orq-*`
   * sessions against the on-disk index:
   *   - in index AND alive   → re-create the attach PTY (resume the tab)
   *   - in index NOT alive    → drop (its command exited while we were down)
   *   - alive NOT in index    → reap the orphan (default cleanup policy)
   *
   * If the index could not be read (corrupt/unreadable, not merely absent) we
   * have no trustworthy "known" set, so we SKIP the orphan-reap pass entirely —
   * a single bad sessions.json must never destroy every persisted session, which
   * is the exact failure this phase exists to prevent.
   */
  async reattach(): Promise<void> {
    const live = new Set(await this.tmux.listSessions());
    const read = await readSessionsIndex(this.indexPath);
    const { loaded: indexLoaded, config: index } = read;
    // What this build cannot read is written back as found; an index it could not read at all
    // is never written over this run (non-destructive, like the other tolerant stores).
    this.indexPreserved = read.preserved;
    this.indexBlocked = read.writable ? null : "the sessions index could not be read";
    // Fallback sizes for records that predate persisted cols/rows (read before
    // we attach any client, so the windows still hold their pre-restart size).
    const liveSizes = await this.tmux.windowSizes();
    await this.tmux.setWindowSizeLatest();
    // The server's global env is captured from whoever first started it; a
    // pre-sessionEnvBase() daemon seeded it with ORQUESTER_* secrets, and a new
    // session copies the global env — so scrub it when reattaching to a
    // surviving server (new panes then never inherit the leaked credentials).
    await this.tmux.scrubGlobalSecrets();

    const known = new Set<string>();
    // Agent-chat tabs are host-owned, not tmux-owned: hand
    // them to their contributor and keep their ids in `known` so the orphan
    // reap below never mistakes one for an unclaimed pane.
    const contributed = index.sessions.filter((record) => this.options.indexContributor?.owns(record));
    this.options.indexContributor?.adoptPendingThreadDeletes?.(index.pendingThreadDeletes);
    if (contributed.length > 0) {
      this.options.indexContributor?.adopt(contributed);
    }
    for (const record of index.sessions) {
      known.add(record.id);
      if (this.options.indexContributor?.owns(record)) {
        continue; // not a PTY session — the contributor holds it.
      }
      if (!live.has(record.id)) {
        continue; // command exited while the daemon was down → forget it.
      }
      const summary: SessionSummary = {
        id: record.id,
        kind: record.kind,
        refId: record.refId,
        // Restore the account pin so liveAccountIds() still sees a reattached
        // account-pinned session (the refresher's zero-live-session gate depends
        // on it) and the client keeps the tab's account badge.
        accountId: record.accountId,
        title: record.title,
        projectPath: record.projectPath,
        cwd: record.cwd,
        // Restore the persisted size so the reattached PTY (and tmux window via
        // window-size latest) match what the agent last drew at. Records from
        // before cols/rows were persisted fall back to the live tmux window size
        // (the window survived the restart), and only to 80×24 if even that is
        // gone. Any imprecision self-heals the first time the tab is viewed (the
        // client re-sends a resize, which schedulePersist() then saves).
        cols: record.cols ?? liveSizes.get(record.id)?.cols ?? 80,
        rows: record.rows ?? liveSizes.get(record.id)?.rows ?? 24,
        status: "running",
        order: record.order,
        createdAt: record.createdAt,
        // Migration: a `kind: "agent"` record with a LIVE tmux
        // pane is a legacy agent-in-terminal tab. It keeps working as a
        // terminal until the user closes it, and the flag is what lets the UI
        // tag it. (A `kind: "agent"` record with no live pane is simply
        // forgotten by the `!live.has(...)` skip above.)
        ...(record.kind === "agent" ? { legacyAgentTerminal: true } : {})
      };
      const tracker = new ActivityTracker((activity, cause) => {
        this.lifecycle.emit("activity", {
          id: record.id,
          activity,
          cause,
          hasHookSource: tracker.hasHookSource,
          kind: summary.kind
        });
      });
      const session: Session = { summary, pty: null, buffer: new TerminalOutputRing(), tracker, emitter: new EventEmitter() };
      this.sessions.set(record.id, session);
      this.attach(session);
    }

    // Panes an earlier index that could not be read left unclaimed (below): still known while
    // they live, so a later boot never reaps them as orphans.
    const carried = unclaimedPanesOf(this.indexPreserved).filter((id) => live.has(id));
    for (const id of carried) known.add(id);

    // Reap orphan tmux sessions (alive but unknown to the index) — but only when
    // the index was read successfully. With an unreadable index every live
    // session looks "unknown", so reaping would wipe them all; stay hands-off.
    if (indexLoaded) {
      for (const id of live) {
        if (!known.has(id)) {
          void this.tmux.killSession(id);
        }
      }
    }
    // With a corrupt index moved aside, the fresh index this run writes would not know the panes
    // that survived the restart, and the NEXT boot would reap them as orphans: they are written
    // as `unclaimedPanes` instead (their records are in the moved-aside file), kept — never
    // attached, never reaped — for as long as they live.
    const unclaimed = indexLoaded ? carried : [...live].filter((id) => !known.has(id));
    this.indexPreserved = withUnclaimedPanes(this.indexPreserved, unclaimed);

    await this.persistIndex();
    // What was reattachable is reattached; the caller still learns that the tab records did not
    // load, so nothing takes a missing tab for a deleted thread this run.
    if (!indexLoaded) throw new SessionsIndexUnreadableError();
  }

  /** Map a live session to its persisted record shape. */
  private recordOf(session: Session): SessionRecord {
    const { id, title, order, projectPath, refId, kind, cwd, createdAt, cols, rows, accountId } = session.summary;
    return { id, title, order, projectPath, refId, kind, cwd, createdAt, cols, rows, accountId };
  }

  /**
   * Best-effort persist of running sessions; never throws (logs and moves on).
   * Writes atomically (tmp file + rename) so an interrupted or concurrent write
   * can never leave a half-written/corrupt sessions.json — readIndex() would
   * otherwise see truncated JSON and reattach() would refuse to reap orphans.
   */
  private async persistIndex(): Promise<void> {
    if (this.indexBlocked !== null) {
      warnBlockedIndexOnce(this.indexPath, this.indexBlocked);
      return;
    }
    const sessions = [...this.sessions.values()]
      .filter((s) => s.summary.status === "running")
      .map((s) => this.recordOf(s));
    // Agent-chat tabs live in the same file but are owned by
    // the chat manager; this stays their only writer.
    try {
      sessions.push(...(this.options.indexContributor?.records() ?? []));
    } catch (error) {
      console.error("Failed to collect agent-chat session records", error);
    }
    await writeSessionsIndex(
      this.indexPath,
      sessions,
      this.options.indexContributor?.pendingThreadDeletes?.() ?? [],
      this.indexPreserved
    );
  }
}

/**
 * Atomic write of `sessions.json`: a UNIQUE temp file, then a rename.
 *
 * The temp name must be unique per write, not a fixed `<path>.tmp`. Two writes
 * in flight at once — a resize coalesce landing beside an agent-chat tab's
 * `persistIndexNow`, which the chat design made routine — otherwise open the
 * SAME temp file and interleave, and the rename then publishes whatever mixture
 * they left: a complete JSON document followed by the tail of a longer one.
 * `readIndex()` reads that as corrupt and `reattach()` then refuses to reap
 * orphans for every terminal, which is exactly the failure persistence exists
 * to prevent.
 *
 * Writes are additionally serialised per path, so a slower older payload can
 * never win the rename race against a newer one.
 */
const sessionIndexWrites = new Map<string, Promise<unknown>>();

/**
 * Await every in-flight index write (optionally for one path). The drain seam
 * tests wait on instead of sleeping — `persistIndexNow()` is fire-and-forget,
 * so without it a teardown can race a temp file into existence.
 */
export async function drainSessionIndexWrites(indexPath?: string): Promise<void> {
  const pending =
    indexPath === undefined
      ? [...sessionIndexWrites.values()]
      : [sessionIndexWrites.get(indexPath)];
  await Promise.all(pending.map((p) => p?.catch(() => undefined)));
}

async function writeSessionsIndex(
  indexPath: string,
  sessions: SessionRecord[],
  pendingThreadDeletes: string[] = [],
  preserved: SessionsIndexPreserved = NOTHING_PRESERVED
): Promise<void> {
  const previous = sessionIndexWrites.get(indexPath) ?? Promise.resolve();
  const run = previous.then(async () => {
    const tmpPath = `${indexPath}.${process.pid}.${randomUUID()}.tmp`;
    try {
      await mkdir(dirname(indexPath), { recursive: true });
      await writeFile(
        tmpPath,
        `${JSON.stringify(
          { ...preserved.extra, version: 1, sessions: [...sessions, ...preserved.rejected], pendingThreadDeletes },
          null,
          2
        )}\n`,
        "utf8"
      );
      await rename(tmpPath, indexPath);
    } catch (error) {
      console.error("Failed to persist sessions index", error);
      await rm(tmpPath, { force: true }).catch(() => undefined);
    }
  });
  sessionIndexWrites.set(indexPath, run);
  await run;
  if (sessionIndexWrites.get(indexPath) === run) {
    sessionIndexWrites.delete(indexPath);
  }
}

/**
 * Direct node-pty backend used where tmux is unavailable (Windows, stock macOS
 * without Homebrew tmux). Each session's command is a CHILD of the daemon
 * process — so, unlike {@link SessionManager}, these sessions do NOT survive a
 * daemon restart (Phase 2 persistence requires tmux). This is the prior,
 * pre-tmux behavior, preserved so the desktop built-in daemon keeps working on
 * hosts with no tmux. Scrollback comes from the in-memory ring; reattach is a
 * no-op (there is nothing to reattach to). The public surface is identical to
 * the tmux backend so the daemon can use either interchangeably.
 */
export class LocalSessionManager implements ISessionManager {
  private sessions = new Map<string, Session>();
  /** Emits "created" | "exited" | "updated" (SessionSummary), "closed" ({ id }), and "activity" ({ id, activity, cause, hasHookSource, kind }). */
  readonly lifecycle = new EventEmitter();

  constructor(
    private readonly registry: RegistryService,
    private readonly options: SessionManagerOptions = {},
    /**
     * `<appdir>/daemon/sessions.json`. Direct PTYs cannot survive a restart, so
     * this backend persists NOTHING of its own — but agent-chat tabs
     * are host-owned, not PTY-owned, and their records must still be
     * written and re-read here or a chat tab would vanish on every restart of a
     * tmux-less host.
     */
    private readonly indexPath?: string
  ) {}

  async create(req: CreateSessionRequest): Promise<SessionSummary> {
    const entry = this.registry.get(req.refId);
    if (!entry?.resolvedBin || !entry.enabled) {
      throw new SessionError(`Registry entry "${req.refId}" is not available.`);
    }

    let extraEnv: Record<string, string> = {};
    let unsetEnv: string[] = [];
    // The EFFECTIVE account the session runs under (explicit → per-agent default);
    // see SessionManager.create for why we record this over the raw request value.
    let accountId: string | undefined;
    try {
      const resolved = await this.options.resolveExtraEnv?.(entry, { accountId: req.accountId });
      if (resolved) {
        extraEnv = resolved.env;
        unsetEnv = resolved.unset ?? [];
        accountId = resolved.accountId;
      }
    } catch (error) {
      throw error instanceof SessionError
        ? error
        : new SessionError(error instanceof Error ? error.message : String(error));
    }

    const cols = req.cols && req.cols > 0 ? req.cols : 80;
    const rows = req.rows && req.rows > 0 ? req.rows : 24;
    const cwd = req.cwd || req.projectPath || homedir();
    const id = randomUUID();
    const projectPath = req.projectPath ?? "";
    // Append to the end of this project's tab strip.
    const maxOrder = [...this.sessions.values()]
      .filter((s) => s.summary.projectPath === projectPath)
      .reduce((max, s) => Math.max(max, s.summary.order), -1);

    const launch = buildLaunchCommand(entry, {
      tmux: false,
      resumeArgs: resumeLaunchArgs(entry, req.resumeConversationId)
    });
    const env = {
      ...sessionEnvBase(),
      TERM: "xterm-256color",
      COLORTERM: "truecolor",
      PATH: sessionPath(),
      ...entry.env,
      ...extraEnv
    } as Record<string, string>;
    // The direct node-pty backend has no launch wrapper, so honor `unset` by
    // removing those keys from the child's environment before spawning.
    for (const key of unsetEnv) delete env[key];
    // The plugins' NODE_OPTIONS preload, appended to whatever
    // NODE_OPTIONS the child would otherwise get.
    const nodeOptions = sessionNodeOptions(env.NODE_OPTIONS);
    if (nodeOptions !== undefined) env.NODE_OPTIONS = nodeOptions;

    if (entry.kind === "agent") {
      env.ORQUESTER_SESSION_ID = id;
      if (this.options.daemonSockPath) {
        env.ORQUESTER_DAEMON_SOCK = this.options.daemonSockPath;
      }
      try {
        // Await: the agent reads its config at startup, so the managed-hook
        // install must complete (or fail) before the process spawns.
        await this.options.onAgentLaunch?.(entry, extraEnv);
      } catch {
        // hook installation is best-effort; never blocks a session launch
      }
    }

    const pty = spawn(launch.bin, launch.args, {
      name: "xterm-256color",
      cwd,
      cols,
      rows,
      env
    });

    const summary: SessionSummary = {
      id,
      kind: entry.kind,
      refId: entry.id,
      accountId,
      title: req.title || entry.name,
      projectPath,
      cwd,
      cols,
      rows,
      status: "running",
      order: maxOrder + 1,
      createdAt: new Date().toISOString()
    };

    const tracker = new ActivityTracker((activity, cause) => {
      this.lifecycle.emit("activity", {
        id,
        activity,
        cause,
        hasHookSource: tracker.hasHookSource,
        kind: summary.kind
      });
    });
    const session: Session = { summary, pty, buffer: new TerminalOutputRing(), tracker, emitter: new EventEmitter() };
    this.sessions.set(id, session);

    pty.onData((data) => {
      if (this.sessions.get(id) !== session) {
        return;
      }
      session.buffer.append(data);
      session.tracker.noteOutput(data);
      session.emitter.emit("output", data);
      this.lifecycle.emit("output", { id, data });
    });
    pty.onExit(({ exitCode }) => {
      // If close()/closeAll() already removed (or replaced) this session, the PTY
      // death is the side effect of our own kill — not a real command exit. Bail
      // so we don't emit a trailing "exited" AFTER "closed" (which would
      // resurrect a ghost tab in the UI via upsertSession).
      if (this.sessions.get(id) !== session) {
        session.pty = null;
        return;
      }
      session.summary.status = "exited";
      session.summary.exitCode = exitCode;
      session.pty = null;
      session.emitter.emit("exit", exitCode);
      this.lifecycle.emit("exited", this.withActivity(session));
      // See the tmux backend: attention stamped after the "exited" broadcast.
      session.tracker.noteExit();
      session.tracker.dispose();
    });

    // See SessionManager.create: typed, not executed, and queued in the child's
    // tty until it reads — no delay needed.
    const initialKeys = initialCommandKeys(req.initialCommand);
    if (initialKeys) {
      this.input(id, initialKeys);
    }

    this.lifecycle.emit("created", this.withActivity(session));
    return this.withActivity(session);
  }

  list(projectPath?: string): SessionSummary[] {
    const all = [...this.sessions.values()]
      .map((s) => this.withActivity(s))
      .sort((a, b) => a.order - b.order || a.createdAt.localeCompare(b.createdAt));
    return projectPath === undefined ? all : all.filter((s) => s.projectPath === projectPath);
  }

  get(id: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    return session ? this.withActivity(session) : undefined;
  }

  liveAccountIds(): Set<string> {
    const ids = new Set<string>();
    for (const s of this.sessions.values()) {
      if (s.summary.status === "running" && s.summary.accountId) ids.add(s.summary.accountId);
    }
    return ids;
  }

  unclaimedPanes(): string[] {
    return [];
  }

  /** No durable store here; the hot in-memory ring is the only scrollback. */
  async scrollback(id: string): Promise<string> {
    return this.buffer(id);
  }

  buffer(id: string): string {
    return this.sessions.get(id)?.buffer.value() ?? "";
  }

  activity(id: string): SessionActivity | undefined {
    return this.sessions.get(id)?.tracker.snapshot();
  }

  agentEvent(id: string, req: AgentEventRequest): boolean {
    const session = this.sessions.get(id);
    if (!session || session.summary.status !== "running") {
      return false;
    }
    const cls = classifyAgentEvent(req.source, req.event, req.payload);
    session.tracker.noteHookSource();
    if (cls !== null) {
      session.tracker.applyHookEvent(cls);
    }
    return true;
  }

  /**
   * Boundary summary carrying live activity for a running session (never
   * persisted). Exited sessions return the bare summary — no activity.
   */
  private withActivity(session: Session): SessionSummary {
    return session.summary.status === "running"
      ? { ...session.summary, activity: session.tracker.snapshot() }
      : { ...session.summary };
  }

  input(id: string, data: string): void {
    const session = this.sessions.get(id);
    session?.tracker.noteInput(Date.now());
    try {
      session?.pty?.write(data);
    } catch {
      // Best-effort: the PTY can be freshly dead (exit in flight) — see resize().
    }
  }

  resize(id: string, cols: number, rows: number): void {
    const session = this.sessions.get(id);
    if (session?.pty && cols > 0 && rows > 0) {
      try {
        session.pty.resize(cols, rows);
      } catch {
        // ioctl ENOTTY on a just-exited PTY — never fatal (see SessionManager.resize).
        return;
      }
      session.summary.cols = cols;
      session.summary.rows = rows;
    }
  }

  /** Rename a session's tab; empty title reverts to the registry default name. */
  rename(id: string, title: string): SessionSummary | undefined {
    const session = this.sessions.get(id);
    if (!session) {
      return undefined;
    }
    const trimmed = title.trim();
    const fallback = this.registry.get(session.summary.refId)?.name ?? session.summary.refId;
    session.summary.title = trimmed || fallback;
    this.lifecycle.emit("updated", this.withActivity(session));
    return this.withActivity(session);
  }

  /** Reassign per-project tab order from an ordered id list (unknown ids ignored). */
  reorder(projectPath: string, ids: string[]): void {
    ids.forEach((id, index) => {
      const session = this.sessions.get(id);
      if (session && session.summary.projectPath === projectPath && session.summary.order !== index) {
        session.summary.order = index;
        this.lifecycle.emit("updated", this.withActivity(session));
      }
    });
  }

  /** Kill (if running) and forget a session. Returns false if unknown. */
  close(id: string): boolean {
    const session = this.sessions.get(id);
    if (!session) {
      return false;
    }
    try {
      session.pty?.kill();
    } catch {
      /* already gone */
    }
    session.tracker.dispose();
    this.sessions.delete(id);
    this.lifecycle.emit("closed", { id });
    return true;
  }

  /**
   * Close every session whose project is `prefix` (exact, e.g. delete-project)
   * or lives under it (`prefix + sep`, e.g. delete-workspace). Reuses close(),
   * so each emits "closed" (clients drop the tab).
   */
  closeByProjectPrefix(prefix: string): void {
    for (const [id, session] of [...this.sessions]) {
      const project = session.summary.projectPath;
      if (project === prefix || project.startsWith(prefix + sep)) {
        this.close(id);
      }
    }
  }

  /** Stream a session's output/exit to one client. Returns an unsubscribe fn. */
  subscribe(
    id: string,
    onOutput: (data: string) => void,
    onExit: (code: number) => void
  ): () => void {
    const session = this.sessions.get(id);
    if (!session) {
      return () => undefined;
    }
    session.emitter.on("output", onOutput);
    session.emitter.on("exit", onExit);
    return () => {
      session.emitter.off("output", onOutput);
      session.emitter.off("exit", onExit);
    };
  }

  /**
   * Daemon shutdown. These PTYs are children of the daemon, so they die with it
   * regardless; kill them explicitly and forget so we leave nothing headless.
   * (There is no tmux server to detach from and reattach to here.)
   */
  shutdown(): void {
    this.closeAll();
  }

  /** Kill everything (daemon shutdown / teardown). */
  closeAll(): void {
    for (const id of [...this.sessions.keys()]) {
      this.close(id);
    }
  }

  /**
   * Direct PTYs do not outlive the daemon, so there is nothing of this
   * backend's to reattach — but the agent-chat tabs in the same index are
   * host-owned and must be handed back to their contributor.
   */
  async reattach(): Promise<void> {
    const contributor = this.options.indexContributor;
    if (!contributor || !this.indexPath) {
      return;
    }
    const read = await readSessionsIndex(this.indexPath);
    this.indexPreserved = read.preserved;
    this.indexBlocked = read.writable ? null : "the sessions index could not be read";
    if (!read.loaded) {
      // The tab records did not load: nothing may take a missing tab for a deleted thread.
      throw new SessionsIndexUnreadableError();
    }
    contributor.adopt(read.config.sessions.filter((record) => contributor.owns(record)));
    contributor.adoptPendingThreadDeletes?.(read.config.pendingThreadDeletes);
  }

  /** What `sessions.json` held that this build cannot read, written back as found. */
  private indexPreserved: SessionsIndexPreserved = NOTHING_PRESERVED;
  /** Why `sessions.json` may not be written this run (it could not be read), or null. */
  private indexBlocked: string | null = null;

  /**
   * Persist ONLY the contributor's records: a direct PTY cannot survive a
   * restart, so writing one would make `reattach` resurrect a dead tab.
   */
  persistIndexNow(): void {
    const contributor = this.options.indexContributor;
    if (!contributor || !this.indexPath) {
      return;
    }
    const indexPath = this.indexPath;
    if (this.indexBlocked !== null) {
      warnBlockedIndexOnce(indexPath, this.indexBlocked);
      return;
    }
    let records: SessionRecord[];
    try {
      records = contributor.records();
    } catch (error) {
      console.error("Failed to collect agent-chat session records", error);
      return;
    }
    // Same atomic, uniquely-named, serialised write as the tmux backend.
    void writeSessionsIndex(indexPath, records, contributor.pendingThreadDeletes?.() ?? [], this.indexPreserved);
  }
}

/**
 * `reattach()` could not read the sessions index (unreadable or corrupt): the tab records are not
 * loaded, so a tab missing from the list may still exist. Callers must not treat a missing tab as
 * a deleted thread this run (queued merges).
 */
export class SessionsIndexUnreadableError extends Error {
  constructor() {
    super("The sessions index could not be read; the tab records are not loaded.");
    this.name = "SessionsIndexUnreadableError";
  }
}

/** What `sessions.json` held beyond what this build reads: written back verbatim by every rewrite. */
export interface SessionsIndexPreserved {
  /** `sessions` entries this build's schema refuses (a newer build's shape), as found. */
  rejected: unknown[];
  /** Top-level keys other than `version`, `sessions` and `pendingThreadDeletes`, as found. */
  extra: Record<string, unknown>;
}

const NOTHING_PRESERVED: SessionsIndexPreserved = { rejected: [], extra: {} };

/**
 * Read `sessions.json` for a reattach, non-destructively (the tolerant-store rules the other daemon
 * stores follow):
 * - missing → loaded, empty, writable;
 * - unreadable (permissions, I/O) → NOT loaded and NOT writable for this run: the file may hold
 *   good records (the agent-chat tabs among them), so nothing is written over it;
 * - corrupt (bad JSON, another version) → moved aside to `sessions.json.corrupt-<stamp>` (kept to
 *   look at, never overwritten), NOT loaded, writable from an empty index; if it cannot be moved,
 *   not writable;
 * - read → loaded, with the records this build refuses and unknown top-level keys preserved for
 *   every rewrite.
 */
export async function readSessionsIndex(indexPath: string): Promise<{
  loaded: boolean;
  writable: boolean;
  config: SessionsConfig;
  preserved: SessionsIndexPreserved;
}> {
  let raw: string;
  try {
    raw = await readFile(indexPath, "utf8");
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") {
      // No index yet (first run / cleared) — genuinely no known sessions.
      return { loaded: true, writable: true, config: createDefaultSessionsConfig(), preserved: NOTHING_PRESERVED };
    }
    // Exists but unreadable: do NOT assume empty, and never write over it.
    console.error("Failed to read sessions index; it is left as it is and not written this run", error);
    return { loaded: false, writable: false, config: createDefaultSessionsConfig(), preserved: NOTHING_PRESERVED };
  }
  try {
    const value: unknown = JSON.parse(raw);
    const config = parseSessionsConfig(value);
    const record = value as Record<string, unknown>;
    const rejected = Array.isArray(record.sessions)
      ? record.sessions.filter((entry) => !sessionRecordSchema.safeParse(entry).success)
      : [];
    // `fromEntries`, not assignment: a key such as `__proto__` stays an own key.
    const extra = Object.fromEntries(
      Object.entries(record).filter(([key]) => key !== "version" && key !== "sessions" && key !== "pendingThreadDeletes")
    );
    if (rejected.length > 0) {
      console.warn(`sessions.json: ${rejected.length} record(s) this build cannot read are kept in the file untouched`);
    }
    return { loaded: true, writable: true, config, preserved: { rejected, extra } };
  } catch (error) {
    // Corrupt/partial JSON (an interrupted write) or another version: kept aside, never overwritten.
    const aside = `${indexPath}.corrupt-${new Date().toISOString().replace(/[:.]/g, "-")}`;
    try {
      await rename(indexPath, aside);
      console.error(`Failed to parse sessions index; moved it to ${aside}`, error);
      return { loaded: false, writable: true, config: createDefaultSessionsConfig(), preserved: NOTHING_PRESERVED };
    } catch {
      console.error("Failed to parse sessions index, and could not move it aside; it is not written this run", error);
      return { loaded: false, writable: false, config: createDefaultSessionsConfig(), preserved: NOTHING_PRESERVED };
    }
  }
}

const warnedBlockedIndexes = new Set<string>();

function warnBlockedIndexOnce(indexPath: string, reason: string): void {
  if (warnedBlockedIndexes.has(indexPath)) return;
  warnedBlockedIndexes.add(indexPath);
  console.error(`sessions.json is not written this run: ${reason} (${indexPath})`);
}

/** The `sessions.json` key that keeps panes an unreadable index left without a record (see reattach). */
const UNCLAIMED_PANES_KEY = "unclaimedPanes";

function unclaimedPanesOf(preserved: SessionsIndexPreserved): string[] {
  const value = preserved.extra[UNCLAIMED_PANES_KEY];
  return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string" && id.length > 0) : [];
}

function withUnclaimedPanes(preserved: SessionsIndexPreserved, panes: readonly string[]): SessionsIndexPreserved {
  const extra = Object.fromEntries(Object.entries(preserved.extra).filter(([key]) => key !== UNCLAIMED_PANES_KEY));
  return { rejected: preserved.rejected, extra: panes.length > 0 ? { ...extra, [UNCLAIMED_PANES_KEY]: [...panes] } : extra };
}
