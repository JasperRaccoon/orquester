import assert from "node:assert/strict";
import { spawn as nodeSpawn, type ChildProcess } from "node:child_process";
import { mkdir, mkdtemp, readdir, rm, writeFile } from "node:fs/promises";
import { createServer, type IncomingMessage } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Duplex, PassThrough } from "node:stream";
import { test } from "node:test";

import { MCP_BRIDGE_ENTRY_VERSION, writeMcpBridgeEntry, type McpBridgeEntry } from "../../agent-host/boxes/mcp-bridge-registry.ts";
import type { BoxChannelHandler, BoxRequestContext } from "../contracts.ts";
import { registerMcpBridge } from "./mcp-bridge.ts";

/** Both ends of an `mcp-bridge` channel: what the box writes, and what it reads back. */
function channel(): { stream: Duplex; toHost: PassThrough; fromHost: PassThrough; closed: Promise<void> } {
  const toHost = new PassThrough();
  const fromHost = new PassThrough();
  let closedResolve!: () => void;
  const closed = new Promise<void>((resolve) => {
    closedResolve = resolve;
  });
  const stream = new Duplex({
    read() {
      // Pushed from `toHost` below.
    },
    write(chunk, _encoding, callback) {
      fromHost.write(chunk);
      callback();
    },
    final(callback) {
      fromHost.end();
      callback();
    }
  });
  toHost.on("data", (chunk: Buffer) => stream.push(chunk));
  toHost.on("end", () => stream.push(null));
  stream.on("close", closedResolve);
  return { stream, toHost, fromHost, closed };
}

function lines(stream: PassThrough): { next: () => Promise<Record<string, unknown>> } {
  let buffer = "";
  const queue: Record<string, unknown>[] = [];
  const waiters: ((value: Record<string, unknown>) => void)[] = [];
  stream.on("data", (chunk: Buffer) => {
    buffer += chunk.toString("utf8");
    let index;
    while ((index = buffer.indexOf("\n")) !== -1) {
      const line = buffer.slice(0, index);
      buffer = buffer.slice(index + 1);
      const value = JSON.parse(line) as Record<string, unknown>;
      const waiter = waiters.shift();
      if (waiter) waiter(value);
      else queue.push(value);
    }
  });
  return { next: () => (queue.length > 0 ? Promise.resolve(queue.shift()!) : new Promise((resolve) => waiters.push(resolve))) };
}

function hubCapture(): { hub: { handleChannel: (kind: string, handler: BoxChannelHandler) => void }; handler: () => BoxChannelHandler } {
  let registered: BoxChannelHandler | undefined;
  return {
    hub: {
      handleChannel: (kind, handler) => {
        assert.equal(kind, "mcp-bridge");
        registered = handler;
      }
    },
    handler: () => registered!
  };
}

const context = (boxId: string): BoxRequestContext => ({ boxId, record: { id: boxId } as BoxRequestContext["record"] });

const pathOnly = (): Record<string, string> => ({ PATH: process.env.PATH ?? "" });

function entry(overrides: Partial<McpBridgeEntry>): McpBridgeEntry {
  return {
    version: MCP_BRIDGE_ENTRY_VERSION,
    boxId: "box-1",
    serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa",
    name: "fake",
    threadId: "t1",
    target: { transport: "stdio", command: process.execPath, args: [], env: {} },
    createdAt: "2026-10-20T00:00:00.000Z",
    ...overrides
  };
}

test("a bridged stdio server runs on the host with its own env, piped to the box, and dies with the channel", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const server = join(appdir, "fake-mcp.mjs");
  // A stand-in stdio MCP server: answers each request with its method and the secret it sees.
  await writeFile(
    server,
    `let b = ""; process.stdin.on("data", (c) => { b += c; let i; while ((i = b.indexOf("\\n")) !== -1) { const m = JSON.parse(b.slice(0, i)); b = b.slice(i + 1);
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: m.id, result: { method: m.method, secret: process.env.FAKE_SECRET } }) + "\\n"); } });
     process.on("SIGTERM", () => process.exit(0));`,
    "utf8"
  );
  await writeMcpBridgeEntry(
    appdir,
    entry({ target: { transport: "stdio", command: process.execPath, args: [server], env: { FAKE_SECRET: "host-only" } } })
  );
  const capture = hubCapture();
  let exited!: (detail: Record<string, unknown> | undefined) => void;
  const serverExit = new Promise<Record<string, unknown> | undefined>((resolve) => {
    exited = resolve;
  });
  registerMcpBridge(capture.hub, {
    appdir,
    baseEnv: pathOnly,
    logger: {
      info: (message, detail) => {
        if (message.includes("exited")) exited(detail);
      }
    }
  });
  const link = channel();
  t.after(() => link.stream.destroy());
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, link.stream);
  const replies = lines(link.fromHost);
  link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} })}\n`);
  assert.deepEqual(await replies.next(), { jsonrpc: "2.0", id: 1, result: { method: "initialize", secret: "host-only" } });
  link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" })}\n`);
  assert.deepEqual(await replies.next(), { jsonrpc: "2.0", id: 2, result: { method: "tools/list", secret: "host-only" } });
  // The box closing the channel ends the server (SIGTERM; this one exits 0 on it).
  link.stream.destroy();
  const detail = await serverExit;
  assert.equal(detail?.code, 0);
  assert.equal(detail?.server, "fake");
});

test("an id the box's directory does not hold is refused: the channel closes, nothing runs", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  await writeMcpBridgeEntry(appdir, entry({ boxId: "box-1" }));
  const capture = hubCapture();
  let starts = 0;
  registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly, spawn: () => { starts++; throw new Error("test spawn"); } });
  const link = channel();
  // Another box naming box-1's server id.
  capture.handler()(context("box-2"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, link.stream);
  await link.closed;
  assert.equal(starts, 0, "another box cannot start the host server");
  const own = channel();
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, own.stream);
  await own.closed;
  assert.equal(starts, 1, "the stored entry is usable by its own box");
});

test("an entry whose write fails leaves no temp file with its secrets", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const dir = join(appdir, "daemon", "boxes", "mcp-bridge", "box-1");
  const { serverId } = entry({ boxId: "box-1" });
  await mkdir(join(dir, `${serverId}.json`), { recursive: true });
  await assert.rejects(writeMcpBridgeEntry(appdir, entry({ boxId: "box-1" })));
  assert.deepEqual(await readdir(dir), [`${serverId}.json`]);
});

test("a channel the box closes with an error during the lookup starts nothing", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  await writeMcpBridgeEntry(appdir, entry({ boxId: "box-1" }));
  const capture = hubCapture();
  let starts = 0;
  registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly, spawn: () => { starts++; throw new Error("test spawn"); } });
  const spec = { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" } as const;
  const gone = channel();
  capture.handler()(context("box-1"), spec, gone.stream);
  gone.stream.destroy(new Error("reset by the box"));
  await gone.closed;
  // A later channel's lookup ends after the first one's.
  const next = channel();
  capture.handler()(context("box-1"), spec, next.stream);
  await next.closed;
  assert.equal(starts, 1);
});

test("what a stdio server wrote before it exited reaches a box that reads slowly", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const args = ["-e", "process.stdout.write('x'.repeat(100000))"];
  await writeMcpBridgeEntry(appdir, entry({ target: { transport: "stdio", command: process.execPath, args, env: {} } }));
  const capture = hubCapture();
  let exited!: () => void;
  const serverExit = new Promise<void>((resolve) => {
    exited = resolve;
  });
  registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly, logger: { info: (message) => void (message.includes("exited") && exited()) } });
  let received = 0;
  const stream = new Duplex({
    read() {},
    // The link takes nothing until the server exited.
    write(chunk: Buffer, _encoding, callback) {
      received += chunk.length;
      void serverExit.then(() => callback());
    }
  });
  const done = new Promise<void>((resolve) => {
    stream.once("finish", resolve);
    stream.once("close", resolve);
  });
  t.after(() => stream.destroy());
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, stream);
  await done;
  assert.equal(received, 100_000);
});

test("a bridged HTTP server is reached from the host with its headers; the box never sees them", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const seen: { authorization: string | undefined; body: unknown }[] = [];
  const http = createServer((request: IncomingMessage, response) => {
    let body = "";
    request.on("data", (chunk: Buffer) => {
      body += chunk.toString("utf8");
    });
    request.on("end", () => {
      if (request.method !== "POST") {
        response.writeHead(405).end();
        return;
      }
      const message = JSON.parse(body) as { id?: number; method: string };
      seen.push({ authorization: request.headers.authorization, body: message });
      if (message.id === undefined) {
        response.writeHead(202).end();
        return;
      }
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-06-18", echoed: message.method } }));
    });
  });
  await new Promise<void>((resolve) => http.listen(0, "127.0.0.1", resolve));
  const port = (http.address() as AddressInfo).port;
  try {
    await writeMcpBridgeEntry(
      appdir,
      entry({
        name: "orquester",
        target: { transport: "http", url: `http://127.0.0.1:${port}/mcp`, headers: { Authorization: "Bearer session-credential" } }
      })
    );
    const capture = hubCapture();
    registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly });
    const link = channel();
    capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, link.stream);
    const replies = lines(link.fromHost);
    link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "box", version: "1" } } })}\n`);
    assert.deepEqual(await replies.next(), { jsonrpc: "2.0", id: 1, result: { protocolVersion: "2025-06-18", echoed: "initialize" } });
    link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
    link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", id: 2, method: "tools/list" })}\n`);
    assert.deepEqual(await replies.next(), { jsonrpc: "2.0", id: 2, result: { protocolVersion: "2025-06-18", echoed: "tools/list" } });
    assert.equal(seen.length, 3);
    assert.ok(seen.every((request) => request.authorization === "Bearer session-credential"));
    link.stream.destroy();
  } finally {
    await new Promise<void>((resolve) => http.close(() => resolve()));
  }
});

test("a bridged HTTP server gets the token its bearer_token_file holds at each request", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const http = createServer((request: IncomingMessage, response) => {
    let body = "";
    request.on("data", (chunk: Buffer) => (body += chunk.toString("utf8")));
    request.on("end", () => {
      const { id } = JSON.parse(body) as { id: number };
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ jsonrpc: "2.0", id, result: { authorization: request.headers.authorization ?? null } }));
    });
  });
  await new Promise<void>((resolve) => http.listen(0, "127.0.0.1", resolve));
  t.after(() => http.close());
  const url = `http://127.0.0.1:${(http.address() as AddressInfo).port}/mcp`;
  const file = join(appdir, "token");
  await writeFile(file, "first\n");
  const target = { transport: "http" as const, url, headers: { Authorization: "Bearer first" }, bearerTokenFile: file };
  await writeMcpBridgeEntry(appdir, entry({ target }));
  const capture = hubCapture();
  const problems: unknown[] = [];
  registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly, logger: { warn: (_message, detail) => problems.push(detail?.problem) } });
  const link = channel();
  t.after(() => link.stream.destroy());
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, link.stream);
  const replies = lines(link.fromHost);
  const sent = async (id: number) => {
    link.toHost.write(`${JSON.stringify({ jsonrpc: "2.0", id, method: "tools/list" })}\n`);
    return ((await replies.next()).result as { authorization: string | null }).authorization;
  };
  assert.equal(await sent(1), "Bearer first");
  await writeFile(file, "rotated\n");
  assert.equal(await sent(2), "Bearer rotated");
  await writeFile(file, "not\na token");
  assert.equal(await sent(3), null);
  assert.deepEqual(problems, ["the file holds no usable token"]);
});

test("a channel closed while its SSE server has not answered yet ends the connection to that server", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  let asked!: () => void;
  const reached = new Promise<void>((resolve) => (asked = resolve));
  let dropped!: () => void;
  const left = new Promise<void>((resolve) => (dropped = resolve));
  const http = createServer((_request, response) => {
    response.once("close", dropped);
    asked();
  });
  await new Promise<void>((resolve) => http.listen(0, "127.0.0.1", resolve));
  t.after(() => http.close());
  const url = `http://127.0.0.1:${(http.address() as AddressInfo).port}/sse`;
  await writeMcpBridgeEntry(appdir, entry({ target: { transport: "sse", url, headers: {} } }));
  const capture = hubCapture();
  registerMcpBridge(capture.hub, { appdir, baseEnv: pathOnly });
  const link = channel();
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId: "server-id-aaaaaaaaaaaaaaaaaaaaaaaa" }, link.stream);
  await reached;
  link.stream.destroy();
  await left;
});

test("a box holds at most maxChannelsPerBox open bridges: more are refused until one ends; other boxes are not affected", async (t) => {
  const appdir = await mkdtemp(join(tmpdir(), "mcp-bridge-"));
  t.after(() => rm(appdir, { recursive: true, force: true }));
  const serverId = "server-id-aaaaaaaaaaaaaaaaaaaaaaaa";
  // A stdio server that runs until its stdin ends (the channel closing).
  const target = {
    transport: "stdio" as const,
    command: process.execPath,
    args: ["-e", "process.stdin.resume(); process.stdin.on('end', () => process.exit(0))"],
    env: {}
  };
  await writeMcpBridgeEntry(appdir, entry({ boxId: "box-1", serverId, target }));
  await writeMcpBridgeEntry(appdir, entry({ boxId: "box-2", serverId, target }));
  const children: ChildProcess[] = [];
  t.after(async () => {
    await Promise.all(children.map(async (child) => {
      if (child.exitCode !== null || child.signalCode !== null) return;
      const exited = new Promise<void>((resolve) => child.once("exit", () => resolve()));
      child.kill("SIGKILL");
      await exited;
    }));
  });
  const spawned: (() => void)[] = [];
  const capture = hubCapture();
  registerMcpBridge(capture.hub, {
    appdir,
    maxChannelsPerBox: 2,
    spawn: ((...args: Parameters<typeof nodeSpawn>) => {
      const child = nodeSpawn(...args);
      children.push(child);
      spawned.shift()?.();
      return child;
    }) as typeof nodeSpawn,
    baseEnv: pathOnly
  });
  const open = async (boxId: string): Promise<ReturnType<typeof channel>> => {
    const link = channel();
    const started = new Promise<void>((resolve) => spawned.push(resolve));
    capture.handler()(context(boxId), { kind: "mcp-bridge", serverId }, link.stream);
    await started;
    return link;
  };
  const first = await open("box-1");
  const second = await open("box-1");
  // The third of box-1 is refused at once: closed, nothing spawned.
  const refused = channel();
  let unexpectedSpawn!: () => void;
  const started = new Promise<void>((resolve) => spawned.push((unexpectedSpawn = resolve)));
  capture.handler()(context("box-1"), { kind: "mcp-bridge", serverId }, refused.stream);
  await Promise.race([refused.closed, started]);
  const pending = spawned.indexOf(unexpectedSpawn);
  if (pending !== -1) spawned.splice(pending, 1);
  assert.equal(children.length, 2);
  // Another box has its own allowance.
  const other = await open("box-2");
  assert.equal(children.length, 3);
  // One of box-1's ends: a new one is accepted again.
  first.stream.destroy();
  await first.closed;
  const fourth = await open("box-1");
  assert.equal(children.length, 4);
  const exits = children.map((child) =>
    child.exitCode !== null || child.signalCode !== null ? Promise.resolve() : new Promise<void>((resolve) => child.once("exit", () => resolve()))
  );
  for (const link of [second, other, fourth]) link.stream.destroy();
  await Promise.all(exits);
});
