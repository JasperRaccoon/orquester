import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { test, type TestContext } from "node:test";
import { fileURLToPath } from "node:url";

import { boxMcpSettingsPath, withRunInBox } from "@orquester/config";

import { localBoxConnection } from "../../boxes/testing.ts";
import { grokBoxMcpServers } from "../adapters/grok/box-launch.ts";
import { createGrokAdapter } from "../adapters/grok/index.ts";
import { createFakeContext, EventCollector } from "../adapters/codex/testing.ts";
import type { HostThreadBox } from "../host-protocol.ts";
import { createAgentHostBoxes } from "./index.ts";
import { readMcpBridgeEntry } from "./mcp-bridge-registry.ts";
import { recordingSync, recordingTokens, writeLoginShell, writeReplayPeer } from "./testing.ts";

const FIXTURE = join(dirname(fileURLToPath(import.meta.url)), "../../../test/fixtures/grok/02-prompt-plain-text.ndjson");

interface Frame {
  method?: string;
  params?: Record<string, unknown>;
}

test("Grok in a box: signed in through grok.com's auth provider, its config overlay in the box, host servers bridged (fixture 02 replayed)", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "grok-box-home-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  await writeLoginShell(home);
  const appdir = await mkdtemp(join(tmpdir(), "grok-box-appdir-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  // The account's own Claude-compat config, which Grok loads its servers from (host copy).
  const claudeJson = join(appdir, "claude.json");
  await writeFile(
    claudeJson,
    JSON.stringify({
      mcpServers: {
        github: { command: "gh-mcp", args: ["${HOME}"], env: { GITHUB_TOKEN: "${GITHUB_TOKEN}" } },
        "local-db": { command: "db-mcp", args: ["${HOME}"], env: { DB_PASSWORD: "db-host-secret" } }
      }
    }),
    "utf8"
  );
  // `local-db` is switched to "Run in box".
  await mkdir(dirname(boxMcpSettingsPath(appdir)), { recursive: true });
  await writeFile(boxMcpSettingsPath(appdir), JSON.stringify(withRunInBox({}, "grok", "local-db", true)), "utf8");
  const peer = writeReplayPeer(FIXTURE, {
    inspect: {
      mcpServers: [
        { name: "github", transport: "stdio", target: "gh-mcp", source: { type: "claudeJson", path: claudeJson } },
        { name: "local-db", transport: "stdio", target: "db-mcp", source: { type: "claudeJson", path: claudeJson } }
      ]
    }
  });
  t.after(() => rm(peer.dir, { recursive: true, force: true }));
  await symlink(peer.bin, join(home, ".local", "bin", "grok"));

  const connection = localBoxConnection({ sys: { home, shell: join(home, "sh"), agentPath: "/opt/orq-agent" } });
  const boxes = createAgentHostBoxes({
    appdir,
    connector: () => connection,
    tokens: recordingTokens({ accessToken: "unused", expiresAt: null }),
    sync: recordingSync(),
    logger: { debug: () => undefined, info: () => undefined, warn: () => undefined, error: () => undefined }
  });
  const fake = createFakeContext({
    boxes,
    tmpDir: () => join(appdir, "tmp"),
    buildEnv: () => ({ PATH: "/host/bin", HOME: "/var/lib/orquester", XAI_API_KEY: "xai-host", GITHUB_TOKEN: "ghp_host_secret", GROK_HOME: join(appdir, "grok-home") })
  });
  const adapter = await createGrokAdapter(fake.context);
  const events = new EventCollector(adapter.events);
  const box: HostThreadBox = {
    boxId: connection.boxId,
    socketPath: "/nonexistent/relay.sock",
    sys: connection.sys,
    paths: connection.paths,
    tooling: { pathPrepend: [], env: {}, nodeRequire: [] }
  };
  const cwd = await mkdtemp(join(tmpdir(), "grok-box-project-"));
  t.after(() => rm(cwd, { recursive: true, force: true }));
  try {
    await adapter.startSession({
      threadId: "t1",
      cwd,
      projectPath: cwd,
      home: { kind: "account", accountId: "acct-7", path: join(appdir, "grok-home") },
      box,
      modelSelection: { model: "grok-4.6" },
      runtimeMode: "approval-required"
    });
    await adapter.sendTurn({ threadId: "t1", input: "Say hi.", attachments: [], interactionMode: "default" });
    await events.waitFor((event) => event.type === "turn.completed", "turn.completed");

    const received = (await readFile(peer.logPath, "utf8"))
      .split("\n")
      .filter((line) => line.length > 0)
      .map((line) => JSON.parse(line) as Frame);
    // `authenticate` with `grok.com` runs the auth provider before `session/new`.
    const methods = received.filter((frame) => frame.method !== undefined).map((frame) => frame.method);
    assert.deepEqual(methods.slice(0, 3), ["initialize", "authenticate", "session/new"]);
    assert.deepEqual(received[1]?.params, { methodId: "grok.com" });
    const servers = (received[2]?.params?.mcpServers ?? []) as { name: string; command: string; args: string[]; env: unknown[] }[];
    assert.equal(servers.length, 2);
    // The "Run in box" server replaces the box copy's (its env blanked there) with the host's
    // definition: it runs in the box, its secret handed over in `session/new`, never a file.
    assert.deepEqual(servers[1], { name: "local-db", command: "db-mcp", args: [home], env: [{ name: "DB_PASSWORD", value: "db-host-secret" }] });
    assert.equal(servers[0]?.name, "github");
    assert.equal(servers[0]?.command, "/opt/orq-agent");
    assert.deepEqual(servers[0]?.env, []);
    const entry = await readMcpBridgeEntry(appdir, connection.boxId, servers[0]!.args[1]!);
    // References resolve where the server runs: this one here, the "Run in box" one there.
    assert.deepEqual(entry?.target, { transport: "stdio", command: "gh-mcp", args: ["/var/lib/orquester"], env: { GITHUB_TOKEN: "ghp_host_secret" } });
    // The overlay the box's Grok reads carries the login command.
    const overlay = await readFile(join(fake.context.tmpDir(), "grok-config", "t1", "orquester-grok.toml"), "utf8");
    assert.match(overlay, /\[auth\]\nauth_provider_command = '\/opt\/orq-agent' token grok --account acct-7|auth_provider_command = "'\/opt\/orq-agent' token grok --account acct-7"/);
    // This `grok inspect` lists no skills: the composer has none, and the log says why.
    assert.deepEqual((await adapter.sessionCatalog!("t1"))?.skills, []);
    assert.deepEqual(
      fake.logs.filter((log) => log.level === "warn" && log.message === "grok: could not list the skills").map((log) => log.detail),
      [{ error: "grok inspect --json in the box printed no report that reads" }]
    );
  } finally {
    await adapter.stopAll();
  }
});

/** A Grok launch in a box whose home `home` is, with a `grok` whose `inspect` runs `inspect` (shell). */
async function inspectedLaunch(t: TestContext, home: string, inspect: string) {
  const bin = join(home, ".local", "bin", "grok");
  await writeLoginShell(home);
  await writeFile(bin, `#!/bin/sh\n[ "$1" = inspect ] || exit 0\n${inspect}\n`, { mode: 0o755 });
  const connection = localBoxConnection({ sys: { home, shell: join(home, "sh"), agentPath: "/opt/orq-agent" } });
  const { context, logs } = createFakeContext();
  const boxes = createAgentHostBoxes({
    appdir: home,
    connector: () => connection,
    tokens: recordingTokens({ accessToken: "unused", expiresAt: null }),
    sync: recordingSync(),
    logger: context.logger
  });
  const launch = await boxes.launch({
    threadId: "t1",
    agent: "grok",
    box: {
      boxId: connection.boxId,
      socketPath: "/nonexistent/relay.sock",
      sys: connection.sys,
      paths: connection.paths,
      tooling: { pathPrepend: [], env: {}, nodeRequire: [] }
    },
    home: { kind: "account", accountId: "acct-7", path: join(home, "grok-home") },
    cwd: home
  });
  t.after(() => launch.close());
  return { launch, context, logs, connection };
}

test("a bridged Grok server gets the token of its bearer_token_file, in place of any other Authorization", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "grok-box-home-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const config = join(home, "config.toml");
  await writeFile(join(home, "token"), " from-file\n", "utf8");
  await writeFile(
    config,
    `[mcp_servers.tools]
url = "https://mcp.example.com/mcp"
headers = { authorization = "Bearer stale", X = "1" }
bearer_token_file = "~/token"
[mcp_servers.lost]
url = "http://localhost:7/mcp"
bearer_token_file = "\${HOME}/missing"
[mcp_servers.later]
url = "https://later.example.com/mcp"
bearer_token_file = "\${HOME}/later"
`,
    "utf8"
  );
  const listed = ["tools", "lost", "later"].map((name) => ({ name, source: { type: "config", path: config } }));
  const { launch, context, logs, connection } = await inspectedLaunch(t, home, `echo '${JSON.stringify({ mcpServers: listed })}'`);
  const servers = await grokBoxMcpServers({ launch, env: {}, hostEnv: { HOME: home }, envUnset: [], cwd: home, logger: context.logger });
  const headers = await Promise.all(
    servers.map(async (server) => {
      const target = "args" in server ? (await readMcpBridgeEntry(home, connection.boxId, server.args[1]!))?.target : undefined;
      return [server.name, target !== undefined && "headers" in target ? [target.headers, target.bearerTokenFile] : undefined];
    })
  );
  // The bridge reads the file again at each request, so one that holds no token yet is bridged too.
  assert.deepEqual(headers, [
    ["tools", [{ X: "1", Authorization: "Bearer from-file" }, join(home, "token")]],
    ["lost", [{}, join(home, "missing")]],
    ["later", [{}, join(home, "later")]]
  ]);
  assert.deepEqual(
    logs.filter((log) => log.level === "warn"),
    [["lost", "missing"], ["later", "later"]].map(([name, file]) => ({
      level: "warn",
      message: `grok: MCP server "${name}" gets no token from its bearer_token_file`,
      detail: { path: join(home, file!), problem: "ENOENT" }
    }))
  );
});

test("a `grok inspect` that fails in the box is logged with how it ended, and no server is bridged", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "grok-box-home-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const { launch, context, logs } = await inspectedLaunch(t, home, 'echo "bad config, Bearer abc.def" >&2\nexit 3');
  const servers = await grokBoxMcpServers({ launch, env: {}, hostEnv: {}, envUnset: [], cwd: home, logger: context.logger });
  assert.deepEqual(servers, []);
  const [warning, ...others] = logs.filter((log) => log.level === "warn");
  assert.deepEqual(others, []);
  assert.match(warning!.message, /could not list the box's MCP servers/);
  assert.equal((warning!.detail as Error).message, "grok inspect --json in the box exited with code 3: bad config, Bearer [redacted]");
});
