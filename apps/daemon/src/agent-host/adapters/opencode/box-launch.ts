/**
 * OpenCode adapter —
 * `opencode serve` in a box.
 *
 * - The server runs in the box (`server.ts`, a box entry of the pool): its
 *   port is a free one there, its HTTP is forwarded to a loopback port here
 *   (`BoxConnection.forwardToHost`), and every client, the health check
 *   included, talks to the forwarded port.
 * - Logins: OpenCode in a box works with API-key providers only. The host's
 *   `auth.json` never goes to the box; each API key in it rides the server's
 *   `OPENCODE_CONFIG_CONTENT` (process env) as `provider.<id>.options.apiKey`.
 *   A provider signed in with OAuth refuses the launch with a clear message —
 *   its refresh token must never leave the host.
 * - MCP: the servers of the config files this server loads (the global dir,
 *   `OPENCODE_CONFIG`, `~/.opencode` and `OPENCODE_CONFIG_DIR`, a profile server's
 *   own ones) that must run here are bridged through the same
 *   `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over its config files. So
 *   do the "Run in box" ones, and what the files that stay on the host configure.
 * - Of the `OPENCODE_CONFIG` file and `~/.opencode` only the MCP servers reach the
 *   box: config sync keeps host paths, and the box's OpenCode reads `~/.opencode`
 *   from the box's own home. Their agents, commands and plugins stay on the host.
 */

import { readFile } from "node:fs/promises";
import { dirname, isAbsolute, join, resolve } from "node:path";

import { parse as parseJsonc } from "jsonc-parser";
import { isRecord } from "@orquester/config/json";

import type { AdapterContext, StartSessionInput } from "../../adapter.ts";
import { OPENCODE_HOME_CONFIG_FILES, OPENCODE_TEST_HOME_ENV } from "../../../agent-isolation/opencode-home.ts";
import { requireBoxes, type BoxLaunch } from "../../boxes/index.ts";
import { BoxLaunchError } from "../../boxes/errors.ts";
import { openCodeMcpSpec, type McpServerSpec } from "../../boxes/mcp-plan.ts";
import { checkMinimumVersion } from "../../orchestration/version-gate.ts";

/** The env changes of a keyed server (`OpenCodeServerPoolSpec`), host-shaped; none for the global one. */
export interface OpenCodeBoxServerSpec {
  env: Readonly<Record<string, string>>;
  unsetEnv: readonly string[];
}

/** The pieces a box server of the pool starts with. */
export interface OpenCodeBoxServer {
  launch: BoxLaunch;
  /** The server's box env (`boxes/box-env.ts`). */
  env: Record<string, string>;
  envUnset: readonly string[];
  /**
   * Called only when the pool really STARTS a server with these pieces: registers the bridged
   * MCP servers — owned by that server, not by any one thread, since its threads come and go —
   * and answers what to merge into `OPENCODE_CONFIG_CONTENT` (API keys and the bridged servers)
   * plus the release the pool calls when the server is gone. `spec`: what the server's pool key
   * changes in its env, and so in the config it loads.
   */
  configContent(spec: OpenCodeBoxServerSpec): Promise<{ content: Record<string, unknown>; release: () => Promise<void> }>;
}

/**
 * OpenCode's own dirs under `env`, as `xdg-basedir` resolves them (an empty value counts as unset).
 * `extraConfig` (`OPENCODE_CONFIG_DIR`) is loaded on top of `config`; a relative one is the box
 * project's own and runs there.
 */
function openCodeDirs(env: Readonly<Record<string, string>>, home: string): { config: string; extraConfig: string | null; data: string } {
  const extra = env.OPENCODE_CONFIG_DIR;
  return {
    config: join(env.XDG_CONFIG_HOME || join(home, ".config"), "opencode"),
    extraConfig: extra !== undefined && isAbsolute(extra) ? extra : null,
    data: join(env.XDG_DATA_HOME || join(home, ".local", "share"), "opencode")
  };
}

async function readJsonc(path: string, expand = async (text: string) => text): Promise<Record<string, unknown> | null> {
  try {
    const value = parseJsonc(await expand(await readFile(path, "utf8"))) as unknown;
    return isRecord(value) ? value : null;
  } catch {
    return null;
  }
}

/**
 * A config file whose `{env:VAR}` and `{file:path}` references are replaced in its text, as OpenCode
 * itself does: a bridged server's definition never reaches it. A file that cannot be read keeps
 * its reference. `env` holds the variables they name.
 */
function readConfig(path: string, env: Record<string, string>, home: string): Promise<Record<string, unknown> | null> {
  return readJsonc(path, async (raw) => {
    const text = raw.replace(/\{env:([^}]+)\}/g, (_whole, name: string) => env[name] ?? "");
    let out = "";
    let end = 0;
    for (const match of text.matchAll(/\{file:([^}]+)\}/g)) {
      const named = match[1]!;
      const file = named.startsWith("~/") ? join(home, named.slice(2)) : resolve(dirname(path), named);
      const content = await readFile(file, "utf8").catch(() => null);
      out += text.slice(end, match.index) + (content === null ? match[0] : JSON.stringify(content.trim()).slice(1, -1));
      end = match.index + match[0].length;
    }
    return out + text.slice(end);
  });
}

/** An `mcp` entry with `disabled` spelled as `enabled`, so a later file's switch wins over an earlier one's in either spelling. */
function withEnabledSpelling(entry: unknown): unknown {
  if (!isRecord(entry) || entry.enabled !== undefined || typeof entry.disabled !== "boolean") return entry;
  const { disabled, ...rest } = entry;
  return { ...rest, enabled: !disabled };
}

/**
 * The `mcp` entries of the config a server started with `env` loads, deep-merged in OpenCode's order
 * (1.19.5): the files of the global dir, `OPENCODE_CONFIG`, `~/.opencode`, then `OPENCODE_CONFIG_DIR`.
 * The project's own `opencode.json` lives in the box and runs there, as a relative
 * `OPENCODE_CONFIG` does. `references`: the variables `{env:VAR}` reads. `hostOnly`: the names that a
 * file which never reaches the box configures.
 */
async function configuredMcpEntries(
  env: Record<string, string>,
  home: string,
  references: Record<string, string>
): Promise<{ entries: Record<string, unknown>; hostOnly: Set<string> }> {
  const dirs = openCodeDirs(env, home);
  const homeDir = join(env[OPENCODE_TEST_HOME_ENV] || home, ".opencode");
  const hostFiles = OPENCODE_HOME_CONFIG_FILES.map((name) => join(homeDir, name));
  if (env.OPENCODE_CONFIG !== undefined && isAbsolute(env.OPENCODE_CONFIG)) hostFiles.unshift(env.OPENCODE_CONFIG);
  const { extraConfig } = dirs;
  const files = [
    ...["config.json", "opencode.json", "opencode.jsonc"].map((name) => join(dirs.config, name)),
    ...hostFiles,
    ...(extraConfig !== null ? OPENCODE_HOME_CONFIG_FILES.map((name) => join(extraConfig, name)) : [])
  ];
  let entries: Record<string, unknown> = {};
  const hostOnly = new Set<string>();
  for (const file of files) {
    const mcp = (await readConfig(file, references, home))?.mcp;
    if (!isRecord(mcp)) continue;
    if (hostFiles.includes(file)) for (const name of Object.keys(mcp)) hostOnly.add(name);
    entries = mergeRecords(entries, Object.fromEntries(Object.entries(mcp).map(([name, entry]) => [name, withEnabledSpelling(entry)])));
  }
  return { entries, hostOnly };
}

/**
 * The host's `auth.json`: API keys to hand the box's server, or the OAuth providers that refuse
 * a box launch. A missing file is no login at all (the provider env decides).
 */
async function openCodeBoxLogins(dataDir: string): Promise<{ apiKeys: Record<string, string>; oauth: string[] }> {
  const auth = await readJsonc(join(dataDir, "auth.json"));
  const apiKeys: Record<string, string> = {};
  const oauth: string[] = [];
  for (const [provider, entry] of Object.entries(auth ?? {})) {
    if (!isRecord(entry)) continue;
    if (entry.type === "api" && typeof entry.key === "string" && entry.key.length > 0) apiKeys[provider] = entry.key;
    else if (entry.type === "oauth" || entry.type === "wellknown") oauth.push(provider);
  }
  return { apiKeys, oauth };
}

function openCodeSessionRef(cursor: unknown): string | null {
  return isRecord(cursor) && typeof cursor.sessionId === "string" && cursor.sessionId.length > 0 ? cursor.sessionId : null;
}

/**
 * Launch into the box: sync, the box's `opencode` (installed on first use), its version gate,
 * the API-key logins and the MCP bridge. Throws a {@link BoxLaunchError} the chat shows.
 */
export async function prepareOpenCodeBoxServer(input: {
  context: AdapterContext;
  start: Pick<StartSessionInput, "threadId" | "home" | "cwd" | "profile" | "resumeCursor"> & { box: NonNullable<StartSessionInput["box"]> };
  /** The project's launcher env (`buildEnv`), host-shaped. */
  hostEnv: Record<string, string>;
}): Promise<OpenCodeBoxServer> {
  const { context, start, hostEnv } = input;
  const home = hostEnv.HOME ?? start.home.path;
  const dirs = openCodeDirs(hostEnv, home);
  const logins = await openCodeBoxLogins(dirs.data);
  if (logins.oauth.length > 0) {
    throw new BoxLaunchError(
      "BOX_UNSUPPORTED",
      `OpenCode in a box works with API-key providers only, and ${logins.oauth.join(", ")} ${logins.oauth.length === 1 ? "is" : "are"} signed in with OAuth here. Sign ${logins.oauth.length === 1 ? "it" : "them"} in with an API key (opencode auth login), or run this project's chats on the host.`
    );
  }
  const launch = await requireBoxes(context).launch({
    threadId: start.threadId,
    agent: "opencode",
    box: start.box,
    home: start.home,
    cwd: start.cwd,
    ...(start.profile !== undefined ? { profile: start.profile } : {}),
    configRoot: dirs.config,
    // A profile's server loads its prepared dir in place of the launcher's extra one.
    ...(dirs.extraConfig !== null && start.profile === undefined ? { extraConfigRoots: [dirs.extraConfig] } : {}),
    resumeSessionRef: openCodeSessionRef(start.resumeCursor),
    signal: context.signal,
    onProgress: (message) => context.logger.info(`opencode: ${message}`, { threadId: start.threadId })
  });
  try {
    const { env, unset } = launch.env(hostEnv);
    const versionLine = (await launch.version(unset)) ?? "";
    const version = /(\d+\.\d+\.\d+[^\s]*)/.exec(versionLine)?.[1] ?? null;
    const gate = checkMinimumVersion({ adapter: "opencode", version });
    if (!gate.ok) {
      throw launch.versionRefused(`In the box: ${gate.message ?? "this OpenCode is too old for chat."}`);
    }
    const provider = Object.fromEntries(Object.entries(logins.apiKeys).map(([id, key]) => [id, { options: { apiKey: key } }]));
    return {
      launch,
      env,
      envUnset: unset,
      configContent: async (spec) => {
        const serverEnv = { ...hostEnv };
        for (const name of spec.unsetEnv) delete serverEnv[name];
        Object.assign(serverEnv, spec.env);
        const specs = Object.entries((await configuredMcpEntries(serverEnv, home, serverEnv)).entries).flatMap(
          ([name, entry]) => openCodeMcpSpec(name, entry) ?? []
        );
        const plan = await launch.bridgeMcpServers(specs, { owner: "caller" });
        const mcp: Record<string, unknown> = {};
        // A "Run in box" server's values are blanked in the box's files, and what a host-only file says is
        // in none of them. The rest stays with those files: the box project's own config wins over them.
        // References name the box's variables: never a credential the box env leaves out.
        const { entries, hostOnly } = await configuredMcpEntries(serverEnv, home, launch.env(serverEnv).env);
        for (const { name } of [...plan.inBox, ...plan.direct.filter((server) => hostOnly.has(server.name))]) mcp[name] = entries[name];
        for (const name of hostOnly) {
          const entry = entries[name];
          if (isRecord(entry) && entry.enabled === false) mcp[name] = { enabled: false };
        }
        for (const server of plan.bridged) {
          const local = { type: "local", command: [server.command, ...server.args], enabled: true };
          if (server.target.transport === "stdio") {
            // Merged over the config's entry: its environment's values blanked, never carried into the box.
            mcp[server.name] = { ...local, environment: Object.fromEntries(Object.keys(server.target.env).map((key) => [key, ""])) };
          } else {
            // A remote entry cannot become a local one under its own name: off, and bridged beside it.
            mcp[server.name] = { enabled: false };
            mcp[`${server.name}_host`] = local;
          }
        }
        return {
          content: {
            ...(Object.keys(mcp).length > 0 ? { mcp } : {}),
            ...(Object.keys(provider).length > 0 ? { provider } : {})
          },
          release: plan.release
        };
      }
    };
  } catch (error) {
    await launch.close();
    throw error;
  }
}

/** Deep-merge `extra` over a JSON config text (`OPENCODE_CONFIG_CONTENT`); objects merge, the rest replaces. */
export function mergeOpenCodeConfigContent(base: string, extra: Record<string, unknown>): string {
  let parsed: unknown;
  try {
    parsed = JSON.parse(base) as unknown;
  } catch {
    parsed = {};
  }
  return JSON.stringify(mergeRecords(isRecord(parsed) ? parsed : {}, extra));
}

function mergeRecords(base: Record<string, unknown>, extra: Record<string, unknown>): Record<string, unknown> {
  const out = { ...base };
  for (const [key, value] of Object.entries(extra)) {
    const left = out[key];
    out[key] = isRecord(left) && isRecord(value) ? mergeRecords(left, value) : value;
  }
  return out;
}
