/**
 * Claude adapter — reading and forking native history (spec §4.5).
 *
 * `getSessionMessages` / `forkSession` read `process.env` for
 * `CLAUDE_CONFIG_DIR`, so they are run **in a child process** whenever the
 * thread's account home differs from the host's own — otherwise one thread's
 * rollback would read another account's transcripts. Forks always run in
 * the worker: the SDK parses and rewrites even very large transcripts.
 *
 * Every wait on that child has a deadline (§3.1); an expired one kills it.
 */

import * as nodePath from "node:path";
import { fileURLToPath } from "node:url";

import { getSessionMessages } from "@anthropic-ai/claude-agent-sdk";

import { withDeadline } from "../../support/deadline.ts";
import { spawnProviderChild } from "../../support/spawn.ts";
import { claudeConfigDir } from "./config-dir.ts";
import type { ClaudeForkRequest, ClaudeForkResult } from "./fork.ts";
import { locateClaudeTranscript } from "./goal-transcript.ts";
import type { ClaudeHistoryMessage } from "./rollback.ts";

const HISTORY_WORKER_PATH = nodePath.resolve(
  nodePath.dirname(fileURLToPath(import.meta.url)),
  "history-worker.mjs"
);

/** A bounded window for one history read or fork. */
const HISTORY_DEADLINE_MS = 30_000;

export interface ClaudeHistoryReader {
  /** One local worker can do the whole operation on one snapshot. */
  forkAtTurn?(input: ClaudeForkRequest): Promise<ClaudeForkResult | undefined>;
  readMessages(input: {
    sessionId: string;
    cwd?: string;
  }): Promise<ClaudeHistoryMessage[]>;
  fork(input: {
    sessionId: string;
    upToMessageId: string;
    cwd?: string;
  }): Promise<{ sessionId: string }>;
}

interface ClaudeHistoryReaderOptions {
  /** The complete child env; carries this thread's `CLAUDE_CONFIG_DIR`. */
  env: Record<string, string>;
  /** Where a spawned worker runs. */
  cwd: string;
  /** `process.env.CLAUDE_CONFIG_DIR` at host start, to decide in-process vs child. */
  hostConfigDir: string | undefined;
  /** Overridden in tests. */
  spawn?: typeof spawnProviderChild;
  nodePath?: string;
}

function collect(stream: NodeJS.ReadableStream): Promise<string> {
  return new Promise((resolve) => {
    let text = "";
    stream.setEncoding("utf8");
    stream.on("data", (chunk: string) => {
      text += chunk;
    });
    stream.on("end", () => resolve(text));
    stream.on("error", () => resolve(text));
  });
}

/**
 * A worker payload that does not parse is a **named** refusal, never a raw
 * `SyntaxError`: a truncated or empty stdout is exactly what a crashed or
 * killed worker produces, and "Unexpected end of JSON input" tells the user
 * nothing about their rewind.
 */
function parseWorkerPayload(raw: string, what: string): unknown {
  if (raw.trim().length === 0) {
    throw new Error(`Could not ${what}: the history worker produced no output.`);
  }
  try {
    return JSON.parse(raw);
  } catch {
    throw new Error(
      `Could not ${what}: the history worker's output was incomplete (${raw.length} bytes).`
    );
  }
}

export function createClaudeHistoryReader(
  options: ClaudeHistoryReaderOptions
): ClaudeHistoryReader {
  const spawn = options.spawn ?? spawnProviderChild;
  const inProcess = options.env.CLAUDE_CONFIG_DIR === options.hostConfigDir;

  const runWorker = async (
    method: "getSessionMessages" | "forkSession" | "forkAtTurn",
    sessionId: string,
    args: object,
    request?: ClaudeForkRequest
  ): Promise<string> => {
    const child = spawn({
      command: options.nodePath ?? process.execPath,
      args: [
        HISTORY_WORKER_PATH,
        method,
        sessionId,
        JSON.stringify(args)
      ],
      env: { ...options.env, ELECTRON_RUN_AS_NODE: "1" },
      cwd: options.cwd
    });
    const stdout = collect(child.stdout);
    const stderr = collect(child.stderr);
    if (request !== undefined) {
      // The boundary pairs of a long thread can exceed the OS argv limit.
      child.stdin.on("error", () => {}); // an early exit is reported below
      child.stdin.end(JSON.stringify(request));
    }
    const [reason, out, err] = await withDeadline(Promise.all([child.exited, stdout, stderr]), {
      label: `claude/history/${method}`,
      timeoutMs: HISTORY_DEADLINE_MS,
      onTimeout: () => {
        void child.kill();
      }
    });
    if (reason.kind !== "exit" || reason.code !== 0) {
      throw new Error(err.trim().length > 0 ? err.trim() : `Claude history command failed.`);
    }
    return out;
  };

  const projectDirFor = async (sessionId: string, cwd: string) => {
    const file = await locateClaudeTranscript({ configDir: claudeConfigDir(options.env), cwd, sessionId });
    return file === undefined ? undefined : nodePath.dirname(file);
  };

  return {
    async forkAtTurn(input) {
      const projectDir = await projectDirFor(input.sessionId, input.cwd);
      if (projectDir === undefined) return undefined;
      const raw = await runWorker("forkAtTurn", input.sessionId, { projectDir, dir: input.cwd }, input);
      const result = parseWorkerPayload(raw, "fork the Claude conversation") as ClaudeForkResult;
      if (
        !Array.isArray(result?.retained) ||
        !Array.isArray(result.droppedTurnIds) ||
        result.retained.some((pair) =>
          typeof pair?.turnId !== "string" || !pair.turnId || typeof pair.uuid !== "string" || !pair.uuid
        ) ||
        result.droppedTurnIds.some((id) => typeof id !== "string" || !id) ||
        (result.droppedTurnIds[0] ?? null) !== input.firstRemovedTurnId ||
        (result.sessionId === null
          ? input.firstRemovedTurnId === null || result.retained.length !== 0
          : typeof result.sessionId !== "string" || !result.sessionId || result.sessionId === input.sessionId)
      ) {
        throw new Error("Claude returned an invalid fork result.");
      }
      return result;
    },

    async readMessages({ sessionId, cwd }) {
      const readOptions = {
        ...(cwd !== undefined ? { dir: cwd } : {}),
        includeSystemMessages: true
      };
      if (inProcess) {
        const messages = await withDeadline(getSessionMessages(sessionId, readOptions), {
          label: "claude/history/getSessionMessages",
          timeoutMs: HISTORY_DEADLINE_MS
        });
        return messages as unknown as ClaudeHistoryMessage[];
      }
      const raw = await runWorker("getSessionMessages", sessionId, readOptions);
      const parsed = parseWorkerPayload(raw, "read the Claude conversation history");
      return Array.isArray(parsed) ? (parsed as ClaudeHistoryMessage[]) : [];
    },

    async fork({ sessionId, upToMessageId, cwd }) {
      const projectDir = await projectDirFor(sessionId, cwd ?? options.cwd);
      const forkOptions = {
        dir: cwd ?? options.cwd,
        projectDir,
        upToMessageId
      };
      const raw = await runWorker("forkSession", sessionId, forkOptions);
      const parsed = parseWorkerPayload(raw, "fork the Claude conversation");
      const forked =
        parsed !== null && typeof parsed === "object"
          ? (parsed as { sessionId?: unknown }).sessionId
          : undefined;
      if (typeof forked !== "string" || forked.length === 0 || forked === sessionId) {
        throw new Error("Claude fork did not return a new session id.");
      }
      return { sessionId: forked };
    }
  };
}
