/**
 * Checkpoints — the git runner for a repository in a box:
 * the same bounded runner (`git.ts`: permits, timeouts, output caps,
 * transient retries), with each git child started in the box through
 * `orq-agent` and the capture's few file operations sent there too. The
 * hidden refs therefore live in the box's repository, beside its checkout.
 *
 * Paths: the service names the HOST path of the project (identical in a POSIX
 * box); a path git itself printed (the common dir, a temp index) is already a
 * box path. An absolute POSIX path is mapped with `hostToBoxPath`; anything
 * else is the box's own.
 */

import { readFile } from "node:fs/promises";

import { hostToBoxPath, type BoxPathMap } from "@orquester/api";
import { boxesStorePath } from "@orquester/config";

import type { BoxConnection } from "../../boxes/contracts.ts";
import { spawnBoxChild } from "../boxes/remote-child.ts";
import { createGitRunner, type GitRunner } from "./git.ts";

/** A path the service or git named, as the box knows it. */
function boxPath(paths: BoxPathMap, path: string): string {
  return path.startsWith("/") ? hostToBoxPath(paths, path) : path;
}

/**
 * Whether the box is gone for good, and every ref in its repositories with it: its record in
 * `boxes.json` says `destroyed` or was pruned. False when the file does not read.
 */
export async function isBoxGone(appdir: string, boxId: string): Promise<boolean> {
  try {
    const { boxes } = JSON.parse(await readFile(boxesStorePath(appdir), "utf8")) as { boxes: Record<string, { state?: unknown }> };
    return !Object.hasOwn(boxes, boxId) || boxes[boxId]?.state === "destroyed";
  } catch {
    return false;
  }
}

export function createBoxGitRunner(input: {
  connection: BoxConnection;
  /** The box's login PATH (`boxes/box-tools.ts`), in the box's syntax. */
  path: string;
}): GitRunner {
  const { connection } = input;
  const paths = connection.paths;
  return createGitRunner({
    gitEnv: {
      [connection.sys.os === "win32" ? "Path" : "PATH"]: input.path,
      GIT_TERMINAL_PROMPT: "0"
    },
    spawn: ({ args, env, unset, cwd }) =>
      spawnBoxChild({
        connection,
        command: "git",
        args,
        env: env.GIT_INDEX_FILE === undefined ? env : { ...env, GIT_INDEX_FILE: boxPath(paths, env.GIT_INDEX_FILE) },
        envUnset: unset,
        cwd: boxPath(paths, cwd)
      }),
    files: {
      rm: async (path) => {
        await connection.request("fs.rm", { path: boxPath(paths, path), recursive: false, force: true });
      },
      exists: async (path) => (await connection.request("fs.stat", { path: boxPath(paths, path) })) !== null
    }
  });
}
