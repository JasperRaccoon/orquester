import assert from "node:assert/strict";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { createServer, type Server } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test, type TestContext } from "node:test";

import { boxMcpSettingsPath, withRunInBox } from "@orquester/config";

import { localBoxConnection } from "../../boxes/testing.ts";
import { createFakeContext } from "../adapters/codex/testing.ts";
import { prepareOpenCodeBoxServer, type OpenCodeBoxServerSpec } from "../adapters/opencode/box-launch.ts";
import { OpenCodeServerPool } from "../adapters/opencode/server.ts";
import { makePeer } from "../adapters/opencode/testing/peer.ts";
import type { HostThreadBox, HostThreadProfile, HostThreadServerPool } from "../host-protocol.ts";
import { BoxLaunchError, createAgentHostBoxes } from "./index.ts";
import { readMcpBridgeEntry } from "./mcp-bridge-registry.ts";
import { recordingSync, recordingTokens, writeLoginShell } from "./testing.ts";

const quiet = { debug: () => undefined, info: () => undefined, warn: () => undefined, error: () => undefined };

async function setup(t: TestContext, auth: Record<string, unknown>) {
  const home = await mkdtemp(join(tmpdir(), "opencode-box-home-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  await writeLoginShell(home);
  const peer = makePeer();
  await symlink(peer.bin, join(home, ".local", "bin", "opencode"));
  // The host's own OpenCode config and logins (the source of truth; never synced).
  const xdg = await mkdtemp(join(tmpdir(), "opencode-box-xdg-"));
  t.after(() => rm(xdg, { recursive: true, force: true }));
  await mkdir(join(xdg, "config", "opencode"), { recursive: true });
  await mkdir(join(xdg, "data", "opencode"), { recursive: true });
  await writeFile(
    join(xdg, "config", "opencode", "opencode.json"),
    JSON.stringify({ mcp: { github: { type: "local", command: ["gh-mcp", "--stdio"], environment: { GITHUB_TOKEN: "{env:GH_PAT}", KEY: "{file:./key.txt}" } } } }),
    "utf8"
  );
  await writeFile(join(xdg, "config", "opencode", "key.txt"), 'a "quoted" key\n', "utf8");
  await writeFile(join(xdg, "data", "opencode", "auth.json"), JSON.stringify(auth), "utf8");
  const appdir = await mkdtemp(join(tmpdir(), "opencode-box-appdir-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const connection = localBoxConnection({ sys: { home, shell: join(home, "sh"), agentPath: "/opt/orq-agent" } });
  const sync = recordingSync();
  const boxes = createAgentHostBoxes({
    appdir,
    connector: () => connection,
    tokens: recordingTokens({ accessToken: "unused", expiresAt: null }),
    sync,
    logger: quiet
  });
  const fake = createFakeContext({ boxes, tmpDir: () => join(appdir, "tmp") });
  const box: HostThreadBox = {
    boxId: connection.boxId,
    socketPath: "/nonexistent/relay.sock",
    sys: connection.sys,
    paths: connection.paths,
    tooling: { pathPrepend: [], env: {}, nodeRequire: [] }
  };
  const hostEnv = {
    PATH: process.env.PATH ?? "",
    HOME: home,
    XDG_CONFIG_HOME: join(xdg, "config"),
    XDG_DATA_HOME: join(xdg, "data"),
    GH_PAT: "ghp_host_secret",
    MOCK_REPORT_ENV: "OPENCODE_CONFIG_CONTENT"
  };
  return { peer, appdir, connection, sync, fake, box, hostEnv };
}

function boxPool(onStderr?: (line: string) => void) {
  const abort = new AbortController();
  const pool = new OpenCodeServerPool({
    logger: quiet,
    resolveBin: () => Promise.reject(new Error("a box server never resolves the host's binary")),
    buildEnv: () => {
      throw new Error("a box server never builds the host's env");
    },
    signal: abort.signal,
    onStderr: (_projectDir, line) => onStderr?.(line.text)
  });
  return { pool, abort };
}

/** The host commands the bridged servers of a config content's `mcp` run, by name. */
async function hostCommands(appdir: string, boxId: string, mcp: unknown): Promise<Record<string, string>> {
  const commands: Record<string, string> = {};
  for (const [name, { command }] of Object.entries((mcp ?? {}) as Record<string, { command?: string[] }>)) {
    const target = (await readMcpBridgeEntry(appdir, boxId, command?.[2] ?? ""))?.target;
    if (target?.transport === "stdio") commands[name] = target.command;
  }
  return commands;
}

/** The `mcp` of the config content a box server with `spec` would start with, and the host commands it bridges. */
async function configuredMcp({ appdir, connection, fake, box, hostEnv }: Awaited<ReturnType<typeof setup>>, spec: Partial<OpenCodeBoxServerSpec> = {}) {
  const server = await prepareOpenCodeBoxServer({
    context: fake.context,
    start: { threadId: "t1", home: { kind: "system", path: hostEnv.HOME }, cwd: hostEnv.HOME, box },
    hostEnv
  });
  const { content, release } = await server.configContent({ env: {}, unsetEnv: [], ...spec });
  const commands = await hostCommands(appdir, connection.boxId, content.mcp);
  await release();
  return { mcp: content.mcp as Record<string, unknown>, commands };
}

/** Starts a box server the way a chat does and answers the host commands its config content bridges, by name. */
async function bridgedCommands(
  { appdir, connection, fake, box, hostEnv }: Awaited<ReturnType<typeof setup>>,
  chat: { profile?: HostThreadProfile; serverPool?: HostThreadServerPool }
): Promise<Record<string, string>> {
  const { pool, abort } = boxPool();
  try {
    const server = await prepareOpenCodeBoxServer({
      context: fake.context,
      start: { threadId: "t1", home: { kind: "system", path: hostEnv.HOME }, cwd: hostEnv.HOME, box, ...(chat.profile !== undefined ? { profile: chat.profile } : {}) },
      hostEnv
    });
    const handle = await pool.acquire(hostEnv.HOME, chat.serverPool, server);
    const reported = await handle.client(hostEnv.HOME).get<{ OPENCODE_CONFIG_CONTENT: string }>("/__peer/env", { label: "peer env", timeoutMs: 10_000 });
    const { mcp } = JSON.parse(reported?.OPENCODE_CONFIG_CONTENT ?? "{}") as { mcp?: unknown };
    const commands = await hostCommands(appdir, connection.boxId, mcp);
    handle.release();
    return commands;
  } finally {
    await pool.stopAll();
    abort.abort();
  }
}

const localServer = (command: string) => ({ type: "local", command: [command] });

test("OpenCode in a box refuses a host whose OpenCode is signed in with OAuth", async (t) => {
  const { peer, fake, box, hostEnv } = await setup(t, { anthropic: { type: "oauth", refresh: "never-leaves", access: "x", expires: 0 } });
  try {
    await assert.rejects(
      prepareOpenCodeBoxServer({
        context: fake.context,
        start: { threadId: "t1", home: { kind: "system", path: hostEnv.HOME }, cwd: "/w/p", box },
        hostEnv
      }),
      (error: unknown) => error instanceof BoxLaunchError && error.code === "BOX_UNSUPPORTED" && /anthropic/.test(error.message)
    );
  } finally {
    peer.cleanup();
  }
});

test("opencode serve runs in the box, reached through a forwarded port; API keys and bridged servers ride its config content", async (t) => {
  const { peer, appdir, connection, fake, box, hostEnv } = await setup(t, { openrouter: { type: "api", key: "sk-or-host-key" } });
  const project = await mkdtemp(join(tmpdir(), "opencode-box-project-"));
  t.after(() => rm(project, { recursive: true, force: true }));
  const { pool, abort } = boxPool();
  try {
    const server = await prepareOpenCodeBoxServer({
      context: fake.context,
      start: { threadId: "t1", home: { kind: "system", path: hostEnv.HOME }, cwd: project, box },
      hostEnv
    });
    let released!: () => void;
    const registrationsReleased = new Promise<void>((resolve) => { released = resolve; });
    const configContent = server.configContent;
    server.configContent = async (spec) => {
      const config = await configContent(spec);
      return { ...config, release: async () => { await config.release(); released(); } };
    };
    const handle = await pool.acquire(project, undefined, server);
    assert.equal(handle.pid, undefined);
    assert.match(handle.url, /^http:\/\/127\.0\.0\.1:\d+$/);
    // The health check already passed through the forward; the peer reports the env it got.
    const reported = await handle.client(project).get<{ OPENCODE_CONFIG_CONTENT: string }>("/__peer/env", { label: "peer env", timeoutMs: 10_000 });
    const content = JSON.parse(reported?.OPENCODE_CONFIG_CONTENT ?? "{}") as {
      provider?: Record<string, { options: { apiKey: string } }>;
      mcp?: Record<string, { type: string; command: string[]; environment: Record<string, string> }>;
    };
    assert.equal(content.provider?.openrouter?.options.apiKey, "sk-or-host-key");
    const github = content.mcp?.github;
    assert.equal(github?.type, "local");
    assert.deepEqual(github?.command.slice(0, 2), ["/opt/orq-agent", "mcp-bridge"]);
    assert.deepEqual(github?.environment, { GITHUB_TOKEN: "", KEY: "" });
    // The bridge replaces the CLI that would have resolved the config's `{env:}` and `{file:}`.
    const entry = await readMcpBridgeEntry(appdir, connection.boxId, github!.command[2]!);
    assert.deepEqual(entry?.target, { transport: "stdio", command: "gh-mcp", args: ["--stdio"], env: { GITHUB_TOKEN: "ghp_host_secret", KEY: 'a "quoted" key' } });
    handle.release();
    await pool.stopAll();
    // The server's bridge registrations went with it.
    const serverId = github!.command[2]!;
    await registrationsReleased;
    assert.equal(await readMcpBridgeEntry(appdir, connection.boxId, serverId), null);
  } finally {
    abort.abort();
    await pool.stopAll();
    peer.cleanup();
  }
});

test("an OpenCode server in a box whose port was taken before it bound it is started on another one, its bridges kept", async (t) => {
  const { peer, appdir, connection, fake, box, hostEnv } = await setup(t, {});
  t.after(() => peer.cleanup());
  // The first server's port, bound here before that server binds it.
  let taken: Server | undefined;
  const { pool, abort } = boxPool((line) => {
    const [, port, pid] = /will bind port (\d+) \(pid (\d+)\)/.exec(line) ?? [];
    if (pid === undefined) return;
    const bind = () => void process.kill(Number(pid), "SIGUSR2");
    if (taken === undefined) taken = createServer().listen(Number(port), "127.0.0.1", bind);
    else bind();
  });
  try {
    const start = { threadId: "t1", home: { kind: "system" as const, path: hostEnv.HOME }, cwd: hostEnv.HOME, box };
    const server = await prepareOpenCodeBoxServer({ context: fake.context, start, hostEnv: { ...hostEnv, MOCK_MODE: "late" } });
    const handle = await pool.acquire(hostEnv.HOME, undefined, server);
    assert.ok(taken !== undefined);
    const reported = await handle.client(hostEnv.HOME).get<{ OPENCODE_CONFIG_CONTENT: string }>("/__peer/env", { label: "peer env", timeoutMs: 10_000 });
    const { mcp } = JSON.parse(reported?.OPENCODE_CONFIG_CONTENT ?? "{}") as { mcp?: unknown };
    assert.deepEqual(await hostCommands(appdir, connection.boxId, mcp), { github: "gh-mcp" });
    handle.release();
  } finally {
    await pool.stopAll();
    abort.abort();
    taken?.close();
  }
});

test("a profile chat's OpenCode in a box is bridged the profile's MCP servers, never the Global config's", async (t) => {
  const s = await setup(t, {});
  const preparedDir = join(s.appdir, "prepared");
  await mkdir(join(preparedDir, "opencode"), { recursive: true });
  await writeFile(join(preparedDir, "opencode", "opencode.json"), JSON.stringify({ mcp: { tracker: localServer("tracker-mcp") } }), "utf8");
  try {
    const commands = await bridgedCommands(s, {
      profile: { profileId: "p1", revision: "1", preparedDir },
      serverPool: { key: "profile:p1", env: { XDG_CONFIG_HOME: join(preparedDir, "xdg"), OPENCODE_CONFIG_DIR: join(preparedDir, "opencode") } }
    });
    assert.deepEqual(commands, { tracker: "tracker-mcp" });
  } finally {
    s.peer.cleanup();
  }
});

test("OpenCode in a box is bridged the servers of the OPENCODE_CONFIG file and of ~/.opencode, merged between the global dir and OPENCODE_CONFIG_DIR", async (t) => {
  const s = await setup(t, {});
  const homeDir = join(s.hostEnv.HOME, ".opencode");
  const extraDir = join(s.appdir, "extra");
  const custom = join(s.appdir, "custom.json");
  await mkdir(homeDir);
  await mkdir(extraDir);
  await writeFile(custom, JSON.stringify({ mcp: { github: localServer("custom-gh"), a: localServer("custom"), b: localServer("custom") } }), "utf8");
  await writeFile(join(homeDir, "opencode.jsonc"), JSON.stringify({ mcp: { a: localServer("home"), b: localServer("home") } }), "utf8");
  await writeFile(join(extraDir, "opencode.json"), JSON.stringify({ mcp: { b: localServer("extra") } }), "utf8");
  Object.assign(s.hostEnv, { OPENCODE_CONFIG: custom, OPENCODE_CONFIG_DIR: extraDir });
  try {
    assert.deepEqual((await configuredMcp(s)).commands, { github: "custom-gh", a: "home", b: "extra" });
    const elsewhere = { env: { OPENCODE_TEST_HOME: s.appdir }, unsetEnv: ["OPENCODE_CONFIG"] };
    assert.deepEqual((await configuredMcp(s, elsewhere)).commands, { github: "gh-mcp", b: "extra" });
  } finally {
    s.peer.cleanup();
  }
});

test("OpenCode in a box is handed what its files lack of the servers that are not bridged, with the box's variables in their references", async (t) => {
  const s = await setup(t, {});
  const wiki = { type: "remote", url: "https://wiki.example.com/mcp", enabled: true };
  await writeFile(join(s.hostEnv.XDG_CONFIG_HOME, "opencode", "opencode.jsonc"), JSON.stringify({ mcp: { wiki } }), "utf8");
  await mkdir(join(s.hostEnv.HOME, ".opencode"));
  const docs = { type: "remote", url: "https://docs.example.com/mcp" };
  const linter = { type: "local", command: ["lint-mcp"], environment: { TOKEN: "{env:GITHUB_TOKEN}", MODE: "{env:LINT_MODE}" } };
  await writeFile(join(s.hostEnv.HOME, ".opencode", "opencode.json"), JSON.stringify({ mcp: { docs, linter, github: { disabled: true } } }), "utf8");
  await mkdir(dirname(boxMcpSettingsPath(s.appdir)), { recursive: true });
  await writeFile(boxMcpSettingsPath(s.appdir), JSON.stringify(withRunInBox({}, "opencode", "linter", true)), "utf8");
  Object.assign(s.hostEnv, { GITHUB_TOKEN: "ghp_host_only", LINT_MODE: "strict" });
  try {
    assert.deepEqual((await configuredMcp(s)).mcp, {
      docs,
      linter: { ...linter, environment: { TOKEN: "", MODE: "strict" } },
      github: { enabled: false }
    });
  } finally {
    s.peer.cleanup();
  }
});

test("an OpenCode server switched on or off by a later config file follows that file, in either spelling", async (t) => {
  const s = await setup(t, {});
  const globalDir = join(s.hostEnv.XDG_CONFIG_HOME, "opencode");
  const earlier = { github: { enabled: false }, off: { ...localServer("off-mcp"), enabled: true }, on: { ...localServer("on-mcp"), enabled: false } };
  const later = { off: { disabled: true }, on: { disabled: false } };
  await writeFile(join(globalDir, "opencode.json"), JSON.stringify({ mcp: earlier }), "utf8");
  await writeFile(join(globalDir, "opencode.jsonc"), JSON.stringify({ mcp: later }), "utf8");
  try {
    assert.deepEqual((await configuredMcp(s)).commands, { on: "on-mcp" });
  } finally {
    s.peer.cleanup();
  }
});

test("OpenCode in a box is bridged the servers of every config file it merges, OPENCODE_CONFIG_DIR's on top of the global dir's", async (t) => {
  const s = await setup(t, {});
  const globalDir = join(s.hostEnv.XDG_CONFIG_HOME, "opencode");
  const extraDir = join(s.appdir, "extra");
  await mkdir(extraDir);
  await writeFile(join(globalDir, "config.json"), JSON.stringify({ mcp: { old: localServer("old-mcp"), github: localServer("overridden") } }), "utf8");
  await writeFile(join(globalDir, "opencode.jsonc"), `// mine\n${JSON.stringify({ mcp: { docs: localServer("docs-mcp") } })}`, "utf8");
  await writeFile(join(extraDir, "opencode.json"), JSON.stringify({ mcp: { docs: localServer("extra-docs-mcp"), extra: localServer("extra-mcp") } }), "utf8");
  Object.assign(s.hostEnv, { OPENCODE_CONFIG_DIR: extraDir });
  try {
    assert.deepEqual(await bridgedCommands(s, {}), { old: "old-mcp", github: "gh-mcp", docs: "extra-docs-mcp", extra: "extra-mcp" });
    assert.deepEqual(s.sync.calls[0]?.detail, { agent: "opencode", configRoots: [globalDir, extraDir], threadId: "t1" });
  } finally {
    s.peer.cleanup();
  }
});
