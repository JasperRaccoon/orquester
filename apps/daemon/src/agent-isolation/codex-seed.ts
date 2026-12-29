/**
 * Agent isolation — seeding a prepared `CODEX_HOME`'s state DB before its
 * `sessions/` is linked to the shared one.
 *
 * A fresh home's state DB backfills from every rollout under `sessions/`
 * (tens of seconds to minutes on a large history), and the app server
 * answers nothing meanwhile. Seeding starts `codex app-server` once against
 * an EMPTY real `sessions/` directory, waits for `initialize` (the DB file
 * exists by the time it answers — observed with codex-cli 0.159.0 on a temp
 * home: `state_5.sqlite` present at the reply, clean exit on stdin EOF), stops
 * it, and only then replaces `sessions/` with the symlink. Later starts never
 * rescan, and old threads resume through Codex's filename fallback.
 *
 * The transport is the chat adapter's (`spawnProviderChild`, `CodexPeer`,
 * `withDeadline`) with the same `initialize` / `initialized` handshake.
 */

import { lstat, mkdir, rm, symlink } from "node:fs/promises";
import { join } from "node:path";
import { CodexPeer, CodexRequestRefusal } from "../agent-host/adapters/codex/protocol.ts";
import { withDeadline } from "../agent-host/support/deadline.ts";
import { describeExit, spawnProviderChild } from "../agent-host/support/spawn.ts";

/**
 * The state DB codex-cli 0.159.0 creates in `CODEX_HOME` (the number is the
 * DB format generation; a Codex upgrade that changes it leaves the file
 * missing, and {@link codexStateDbPresent} tells the caller to prepare a new home).
 */
export const CODEX_STATE_DB_FILE = "state_5.sqlite";

const DEFAULT_SEED_TIMEOUT_MS = 30_000;
/** How long a child that got stdin EOF may take to exit before it is killed. */
const EXIT_GRACE_MS = 5_000;
const STDERR_TAIL_BYTES = 2048;

export interface SeedCodexHomeOptions {
  /** The new profile home (it must exist, without `sessions/`). */
  codexHome: string;
  /** What `<codexHome>/sessions` will link to: the account home's `sessions/`. */
  sessionsTarget: string;
  /** Absolute path to the `codex` binary. */
  codexBin: string;
  /** The child's complete environment (PATH, HOME, …); `CODEX_HOME` is set here. */
  env: Readonly<Record<string, string>>;
  /** Deadline for spawn → `initialize` reply (default 30 s). */
  timeoutMs?: number;
  /** Arguments to `codexBin`; `["app-server"]` unless a test runs a fake. */
  args?: readonly string[];
  /** How long the child may take to exit after stdin EOF before it is killed (default 5 s). */
  exitGraceMs?: number;
}

/** Whether `<codexHome>/state_5.sqlite` exists (see {@link CODEX_STATE_DB_FILE}). */
export async function codexStateDbPresent(codexHome: string): Promise<boolean> {
  try {
    return (await lstat(join(codexHome, CODEX_STATE_DB_FILE))).isFile();
  } catch {
    return false;
  }
}

/**
 * Makes `<codexHome>/sessions` a symlink to `sessionsTarget` with the state
 * DB already built (see the module header). `codexHome` is a new home: an
 * existing `sessions/` is refused. Throws an `Error` naming the problem when
 * Codex cannot be started, does not answer in time, or answers without
 * creating the expected DB; the home is unusable then.
 */
export async function seedCodexHome(options: SeedCodexHomeOptions): Promise<void> {
  const sessions = join(options.codexHome, "sessions");
  await mkdir(sessions, { mode: 0o700 });
  await initializeOnce(options);
  if (!(await codexStateDbPresent(options.codexHome))) {
    throw new Error(
      `codex app-server answered initialize but ${CODEX_STATE_DB_FILE} was not created in ${options.codexHome}; ` +
        "the Codex state DB name may have changed (update CODEX_STATE_DB_FILE)."
    );
  }
  await rm(sessions, { recursive: true });
  await symlink(options.sessionsTarget, sessions);
}

/** Spawns the app-server, completes the handshake under the deadline, and stops it. */
async function initializeOnce(options: SeedCodexHomeOptions): Promise<void> {
  const timeoutMs = options.timeoutMs ?? DEFAULT_SEED_TIMEOUT_MS;
  const child = spawnProviderChild({
    command: options.codexBin,
    args: options.args ?? ["app-server"],
    env: { ...options.env, CODEX_HOME: options.codexHome },
    cwd: options.codexHome
  });
  let stderr = "";
  child.stderr.setEncoding("utf8").on("data", (chunk: string) => {
    stderr = (stderr + chunk).slice(-STDERR_TAIL_BYTES);
  });
  const peer = new CodexPeer({
    stdin: child.stdin,
    stdout: child.stdout,
    handlers: {
      onRequest: (request) => Promise.reject(CodexRequestRefusal.methodNotFound(request.method)),
      onNotification: () => undefined,
      onUnknownFrame: () => undefined,
      onMalformedLine: () => undefined
    }
  });
  void child.exited.then((reason) => {
    peer.close(describeExit(reason));
  });
  try {
    await withDeadline(
      () =>
        peer.request("initialize", {
          clientInfo: { name: "orquester", title: "Orquester", version: "1" },
          capabilities: { experimentalApi: false, requestAttestation: false }
        }),
      {
        label: "codex app-server initialize (state DB seeding)",
        timeoutMs,
        onTimeout: () => {
          void child.kill();
        }
      }
    );
    // `initialized` takes no params; the server rejects an explicit null.
    peer.notify("initialized");
  } catch (error) {
    await child.kill();
    const tail = stderr.trim().split("\n").slice(-5).join("\n");
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(`Seeding ${options.codexHome} failed: ${message}${tail.length > 0 ? `\n${tail}` : ""}`);
  }
  // Clean shutdown: the app-server exits on stdin EOF; kill it if it lingers.
  child.stdin.end();
  const graceful = await withDeadline(child.exited, { label: "codex app-server exit", timeoutMs: options.exitGraceMs ?? EXIT_GRACE_MS }).catch(
    () => null
  );
  if (graceful === null) {
    await child.kill();
  }
}
