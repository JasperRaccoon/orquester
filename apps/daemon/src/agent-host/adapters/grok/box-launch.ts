/**
 * Grok adapter — `grok agent stdio` in a box.
 *
 * - The launch (`boxes/index.ts`): the System account refused, the account
 *   home (or the profile's prepared home) synced, the session's files pushed
 *   for a `session/load`, the box's `grok` resolved or installed.
 * - Login: no credential file — `orq-agent token grok --account <id>`, run by
 *   Grok itself whenever it needs a token (`launch.ts`,
 *   `GROK_AUTH_PROVIDER_COMMAND` and the overlay's `[auth]` table). The
 *   overlay is written into the box, beside the host's at the same path.
 * - MCP: Grok loads the servers of its config files (its own `config.toml`,
 *   the Claude-compat `.claude.json`/`.mcp.json`) — read by `grok inspect
 *   --json` IN the box, their definitions read from those files on the host
 *   (the source of truth; the box's are copies) or, for a project's own file,
 *   in the box. Each one that must run here becomes a same-named ACP stdio
 *   entry of the bridge, which REPLACES the config's server (session-tools.ts);
 *   a "Run in box" one is replaced the same way by its host definition, so its
 *   env and header values (blanked in the box's copy) reach Grok in memory.
 *   A bridged server's `bearer_token_file` is read by the bridge at every request, as
 *   Grok does; a "Run in box" one gets the token it holds at the launch.
 * - An Agent Profile chat: the prepared home's `config.toml` denies every plugin Grok discovers
 *   but the profile's own — discovered by `grok inspect --json` IN the box
 *   ({@link boxGrokPluginNames}), since the box's Grok loads the box's plugins. The file is
 *   rendered on this machine (the home's source of truth) once the launch is up, then synced
 *   into the box again (`BoxLaunch.syncProfile`).
 */

import { readFile } from "node:fs/promises";
import { isAbsolute, join } from "node:path";

import { boxToHostPath } from "@orquester/api";
import { parse as parseToml } from "@decimalturn/toml-patch";
import type { Skill } from "@orquester/api/agent-chat";
import { isRecord } from "@orquester/config/json";

import type { AdapterContext, StartSessionInput } from "../../adapter.ts";
import { requireBoxes, type BoxLaunch } from "../../boxes/index.ts";
import { readBearerTokenFile } from "../../boxes/mcp-bridge-registry.ts";
import { runInBox } from "../../boxes/box-tools.ts";
import { claudeMcpSpec, expandEnvReferences, expandMcpSpec, tomlMcpSpec, type McpServerSpec } from "../../boxes/mcp-plan.ts";
import { AGENT_HOST_DEADLINES } from "../../support/deadline.ts";
import { parsePluginNames, type GrokPluginNamesResult, type grokDiscoveredPluginNames } from "../../../agent-isolation/grok.ts";
import type { McpServer } from "./acp/_generated/schema.ts";
import { grokInspectFailure, parseGrokInspectSkills } from "./probe.ts";
import type { GrokBoxMcpServers } from "./session-tools.ts";

/** What `GrokSession` gets for a box start. */
export interface GrokBoxLaunch {
  launch: BoxLaunch;
  /** Removed from `orq-agent`'s own environment. */
  envUnset: readonly string[];
  /** The bridged (and "Run in box") servers and our own server's bridge, for `session/new` / `session/load`. */
  mcp: GrokBoxMcpServers;
}

/** A Grok cursor's session id (`{schemaVersion, sessionId}`), for the transcript push. */
function grokSessionRef(cursor: unknown): string | null {
  if (!isRecord(cursor) || typeof cursor.sessionId !== "string" || cursor.sessionId.length === 0) return null;
  return cursor.sessionId;
}

export async function launchGrokInBox(
  context: AdapterContext,
  input: StartSessionInput & { box: NonNullable<StartSessionInput["box"]> },
  configRoot: string | undefined
): Promise<BoxLaunch> {
  return requireBoxes(context).launch({
    threadId: input.threadId,
    agent: "grok",
    box: input.box,
    home: input.home,
    cwd: input.cwd,
    ...(input.profile !== undefined ? { profile: input.profile } : {}),
    ...(configRoot !== undefined ? { configRoot } : {}),
    resumeSessionRef: grokSessionRef(input.resumeCursor),
    signal: context.signal,
    onProgress: (message) => context.logger.info(`grok: ${message}`, { threadId: input.threadId })
  });
}

/** What `grok inspect --json` may print (the host's cap, `agent-isolation/grok.ts`). */
const INSPECT_MAX_BYTES = 8 * 1024 * 1024;
const INSPECT_TIMEOUT_MS = 30_000;
/** A config file `grok inspect` names as a server's source is read from the box up to this size. */
const CONFIG_SOURCE_MAX_BYTES = 1024 * 1024;

/**
 * `grokDiscoveredPluginNames` run in the box: the same contract (host paths and a host-built env
 * in, `{ ok, names | error }` out, never throws), with `grokBin` the box's `grok`, the env and
 * cwd mapped to the box.
 */
export function boxGrokPluginNames(launch: BoxLaunch): typeof grokDiscoveredPluginNames {
  return async (options): Promise<GrokPluginNamesResult> => {
    const { env, unset } = launch.env(options.env);
    let result;
    try {
      result = await runInBox(launch.connection, {
        command: options.grokBin,
        args: options.args ?? ["inspect", "--json"],
        env,
        envUnset: unset,
        cwd: launch.toBox(options.cwd),
        timeoutMs: options.timeoutMs ?? INSPECT_TIMEOUT_MS,
        maxOutputBytes: INSPECT_MAX_BYTES + 1,
        label: "grok inspect in the box"
      });
    } catch (error) {
      return { ok: false, error: `grok inspect in the box did not finish: ${error instanceof Error ? error.message : String(error)}` };
    }
    if (result.code !== 0) {
      return { ok: false, error: grokInspectFailure(result, " in the box") };
    }
    if (Buffer.byteLength(result.stdout) > INSPECT_MAX_BYTES) {
      return { ok: false, error: `grok inspect --json printed more than ${INSPECT_MAX_BYTES} bytes` };
    }
    return parsePluginNames(result.stdout);
  };
}

/** The skills `grok inspect` lists in the box, under the box env and cwd given. Rejects with why there are none to read. */
export async function boxGrokSkills(launch: BoxLaunch, env: Record<string, string>, cwd: string): Promise<Skill[]> {
  const result = await runInBox(launch.connection, {
    command: launch.bin,
    args: ["inspect", "--json"],
    env,
    cwd,
    timeoutMs: AGENT_HOST_DEADLINES.probeMs,
    maxOutputBytes: INSPECT_MAX_BYTES,
    label: "grok inspect in the box"
  });
  const skills = result.code === 0 ? parseGrokInspectSkills(result.stdout) : null;
  if (skills === null) throw new Error(grokInspectFailure(result, " in the box"));
  return skills;
}

/** A config file: the host's copy when it has one (the source of truth), else the box's. */
export async function readConfigSource(
  launch: Pick<BoxLaunch, "paths" | "connection">,
  boxPath: string
): Promise<{ text: string; onHost: boolean } | null> {
  const hostPath = boxToHostPath(launch.paths, boxPath);
  if (hostPath !== null) {
    try {
      return { text: await readFile(hostPath, "utf8"), onHost: true };
    } catch {
      // Not on the host: a project's own file, which lives in the box.
    }
  }
  try {
    const info = await launch.connection.request("fs.stat", { path: boxPath });
    if (info === null || info.kind !== "file" || info.size > CONFIG_SOURCE_MAX_BYTES) return null;
    // Bounded by the stat's size: the box sends no more than that.
    const stream = await launch.connection.readFile(boxPath, { length: info.size });
    const chunks: Buffer[] = [];
    let total = 0;
    for await (const chunk of stream) {
      const buffer = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk as Uint8Array);
      total += buffer.length;
      if (total > CONFIG_SOURCE_MAX_BYTES) {
        stream.destroy();
        return null;
      }
      chunks.push(buffer);
    }
    return { text: Buffer.concat(chunks).toString("utf8"), onHost: false };
  } catch {
    return null;
  }
}

/** A server's `[mcp_servers.<name>]` table in a `config.toml`. */
function tomlServer(text: string, name: string): unknown {
  try {
    const doc = parseToml(text) as unknown;
    const servers = isRecord(doc) ? doc.mcp_servers : undefined;
    return isRecord(servers) ? servers[name] : undefined;
  } catch {
    return undefined;
  }
}

/** The file a server names with `bearer_token_file`, and its token; none (logged) when it holds no usable one. */
interface HostBearerToken {
  /** Absent when the config names no absolute path. */
  file?: string;
  token?: string;
}

/**
 * The file a host `config.toml` names with `bearer_token_file` (absolute or `~/`, with `${VAR}`)
 * and its token; undefined when the server names none.
 */
async function hostBearerToken(
  text: string,
  name: string,
  env: Record<string, string>,
  logger: AdapterContext["logger"]
): Promise<HostBearerToken | undefined> {
  const entry = tomlServer(text, name);
  if (!isRecord(entry) || typeof entry.bearer_token_file !== "string") return undefined;
  const named = expandEnvReferences(entry.bearer_token_file.trim(), env);
  const path = named.startsWith("~/") && env.HOME !== undefined ? join(env.HOME, named.slice(2)) : named;
  let problem = "the path is not absolute and does not start with ~/";
  if (isAbsolute(path)) {
    const read = await readBearerTokenFile(path);
    if ("token" in read) return { file: path, token: read.token };
    problem = read.problem;
  }
  logger.warn(`grok: MCP server "${name}" gets no token from its bearer_token_file`, { path, problem });
  return isAbsolute(path) ? { file: path } : {};
}

/** `spec` with its `bearer_token_file` and that file's token, which replaces any other `Authorization`. */
function withBearerToken(spec: McpServerSpec, bearer: HostBearerToken | undefined): McpServerSpec {
  if (bearer === undefined || spec.transport === "stdio") return spec;
  const headers = Object.fromEntries(Object.entries(spec.headers ?? {}).filter(([header]) => header.toLowerCase() !== "authorization"));
  if (bearer.token !== undefined) headers.Authorization = `Bearer ${bearer.token}`;
  return { ...spec, headers, ...(bearer.file !== undefined ? { bearerTokenFile: bearer.file } : {}) };
}

/** One server's definition out of the file `grok inspect` named as its source, its variable references expanded from `env`. */
function definitionIn(text: string, path: string, name: string, cwd: string, env: Record<string, string>): McpServerSpec | null {
  if (path.endsWith(".toml")) {
    const spec = tomlMcpSpec(name, tomlServer(text, name), env);
    return spec === null ? null : expandMcpSpec(spec, env);
  }
  try {
    const doc = JSON.parse(text) as unknown;
    if (!isRecord(doc)) return null;
    const top = isRecord(doc.mcpServers) ? doc.mcpServers[name] : undefined;
    const project = isRecord(doc.projects) ? doc.projects[cwd] : undefined;
    const local = isRecord(project) && isRecord(project.mcpServers) ? project.mcpServers[name] : undefined;
    const spec = claudeMcpSpec(name, top !== undefined ? top : local);
    return spec === null ? null : expandMcpSpec(spec, env);
  } catch {
    return null;
  }
}

/**
 * The servers Grok would load in the box, planned and registered for the bridge — and each
 * "Run in box" one given again with its host definition ({@link inBoxAcpServer}). A failing
 * inspect leaves every server as the box's config has it (logged): the session still starts.
 */
export async function grokBoxMcpServers(input: {
  launch: BoxLaunch;
  /** The box env. */
  env: Record<string, string>;
  /** The env a host launch would get: a server that runs on the host is resolved from it. */
  hostEnv: Record<string, string>;
  envUnset: readonly string[];
  /** Host cwd. */
  cwd: string;
  logger: AdapterContext["logger"];
}): Promise<McpServer[]> {
  const { launch } = input;
  let listed: unknown;
  try {
    const result = await runInBox(launch.connection, {
      command: launch.bin,
      args: ["inspect", "--json"],
      env: input.env,
      envUnset: input.envUnset,
      cwd: launch.toBox(input.cwd),
      timeoutMs: 30_000,
      maxOutputBytes: 8 * 1024 * 1024,
      label: "grok inspect in the box"
    });
    if (result.code !== 0) throw new Error(grokInspectFailure(result, " in the box"));
    listed = JSON.parse(result.stdout) as unknown;
  } catch (error) {
    input.logger.warn("grok: could not list the box's MCP servers; they run in the box as configured there", error);
    return [];
  }
  const servers = isRecord(listed) && Array.isArray(listed.mcpServers) ? listed.mcpServers : [];
  const specs: McpServerSpec[] = [];
  const inBoxSpecs = new Map<string, McpServerSpec>();
  const files = new Map<string, Awaited<ReturnType<typeof readConfigSource>>>();
  for (const entry of servers) {
    if (!isRecord(entry) || typeof entry.name !== "string") continue;
    const source = isRecord(entry.source) ? entry.source : {};
    // A plugin's servers live with the plugin (synced into the box); they run there.
    if (source.type === "plugin" || typeof source.path !== "string") continue;
    if (!files.has(source.path)) files.set(source.path, await readConfigSource(launch, source.path));
    const file = files.get(source.path) ?? null;
    if (file === null) continue;
    const inBox = definitionIn(file.text, source.path, entry.name, input.cwd, input.env);
    if (inBox === null) continue;
    // Only the host's own config names a file of the host's.
    const bearer = file.onHost && source.path.endsWith(".toml") ? await hostBearerToken(file.text, entry.name, input.hostEnv, input.logger) : undefined;
    inBoxSpecs.set(entry.name, withBearerToken(inBox, bearer));
    // A box file never names a variable the box env leaves out (the host's credentials).
    const spec = file.onHost ? definitionIn(file.text, source.path, entry.name, input.cwd, input.hostEnv) : inBox;
    if (spec !== null) specs.push(withBearerToken(spec, bearer));
  }
  const plan = await launch.bridgeMcpServers(specs);
  return [
    ...plan.bridged.map((server): McpServer => ({ name: server.name, command: server.command, args: server.args, env: [] })),
    ...plan.inBox.map((server) => inBoxAcpServer(inBoxSpecs.get(server.name) ?? server))
  ];
}

/**
 * A "Run in box" server as a same-named ACP entry that replaces the config's: the box's copy of
 * the file has its env and header values blanked, so the host's definition (with them) rides the
 * `session/new` / `session/load` request into Grok's memory — never a file in the box.
 */
function inBoxAcpServer(server: McpServerSpec): McpServer {
  const pairs = (values: Record<string, string> | undefined) =>
    Object.entries(values ?? {}).map(([name, value]) => ({ name, value }));
  if (server.transport === "stdio") {
    return { name: server.name, command: server.command ?? "", args: server.args ?? [], env: pairs(server.env) };
  }
  return { type: server.transport, name: server.name, url: server.url ?? "", headers: pairs(server.headers) };
}
