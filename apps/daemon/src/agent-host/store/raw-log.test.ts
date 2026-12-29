/**
 * `raw.ndjson`: the transient-frame drop list, redaction, the record
 * caps, rotation and degrade-to-no-op.
 */

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as fsp from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import {
  RawFrameLog,
  pruneRawLogDirectory
} from "./raw-log.ts";

const roots: string[] = [];
after(async () => { await Promise.all(roots.map((root) => fsp.rm(root, { recursive: true, force: true }))); });
async function tempRoot(prefix = "orq-raw-log-"): Promise<string> {
  const root = await fsp.mkdtemp(path.join(os.tmpdir(), prefix));
  roots.push(root);
  return root;
}
async function tempFile(): Promise<string> {
  return path.join(await tempRoot(), "raw.ndjson");
}

function readLines(filePath: string): unknown[] {
  const contents = fs.readFileSync(filePath, "utf8");
  return contents
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => JSON.parse(line) as unknown);
}

test("high-rate delta frames are dropped, not written", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  log.write({ type: "content_block_delta" });
  log.write({ method: "session/update" });
  log.write({ messageType: "task.progress" });
  // The runtime envelope nests the provider frame under `raw`.
  log.write({ type: "envelope", raw: { method: "message.part.delta" } });
  log.write({ type: "turn/completed" });
  log.close();
  assert.deepEqual(readLines(filePath), [{ type: "turn/completed" }]);
});

test("an MCP env map is redacted key-wise — a token shape never matches it", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  log.write({
    method: "_x.ai/mcp/servers_updated",
    servers: [
      {
        name: "centur",
        env: { CENTUR_API_KEY: "plain-text-not-token-shaped", HOME: "/home/orquester" }
      }
    ]
  });
  log.close();
  const written = readLines(filePath)[0] as {
    servers: Array<{ env: Record<string, string> }>;
  };
  assert.deepEqual(written.servers[0]?.env, {
    CENTUR_API_KEY: "[redacted]",
    HOME: "[redacted]"
  });
});

test("credential-shaped keys and text are both scrubbed", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({
    filePath,
    homeDirs: ["/var/lib/orquester"]
  });
  log.write({
    type: "auth",
    apiKey: "whatever",
    nested: { access_token: "x", note: "Authorization: Bearer abc.def-ghi" },
    cwd: "/var/lib/orquester/workspaces/p"
  });
  log.close();
  const written = readLines(filePath)[0] as Record<string, unknown>;
  assert.equal(written.apiKey, "[redacted]");
  const nested = written.nested as Record<string, unknown>;
  assert.equal(nested.access_token, "[redacted]");
  assert.equal(nested.note, "Authorization: [redacted]");
  assert.equal(written.cwd, "~/workspaces/p");
});

test("camelCase credential keys are scrubbed too: Codex's chatgptAuthTokens login and refresh frames", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  // The shapes the Codex box session sends (`account/login/start`) and answers
  // (`account/chatgptAuthTokens/refresh`); a JWT matches no textual token rule.
  const jwt = "eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjE4MDAwMDAwMDB9.c2lnbmF0dXJlLXNlY3JldA";
  log.write({
    direction: "send",
    frame: {
      id: 3,
      method: "account/login/start",
      params: { type: "chatgptAuthTokens", accessToken: jwt, chatgptAccountId: "ws-1", chatgptPlanType: null }
    }
  });
  log.write({ direction: "send", frame: { id: 1000, result: { accessToken: jwt, chatgptAccountId: "ws-1", chatgptPlanType: "pro" } } });
  log.write({
    direction: "recv",
    frame: {
      method: "x/other",
      params: {
        idToken: jwt,
        refresh_token: jwt,
        chatgptAccessToken: jwt,
        rejectedAccessToken: jwt,
        "X-Api-Key": jwt,
        APIKey: jwt,
        clientSecret: jwt,
        secretAccessKey: jwt,
        access_key: jwt,
        AWS_SECRET_ACCESS_KEY: jwt,
        credentials: { user: "u", pass: jwt },
        // Usage counts are not credentials, whatever their key says.
        usage: { input_tokens: 812, outputTokens: 40 },
        tokens: { input: 5, output: 7 },
        maxTokens: 4096,
        tokenUsage: { total: 3 },
        tokenizer: "o200k",
        headers: { "X-Custom": jwt }
      }
    }
  });
  log.close();
  const text = fs.readFileSync(filePath, "utf8");
  assert.equal(text.includes(jwt), false, "no access token reaches the file");
  const [login, refresh, other] = readLines(filePath) as { frame: { params?: Record<string, unknown>; result?: Record<string, unknown> } }[];
  assert.deepEqual(login?.frame.params, {
    type: "chatgptAuthTokens",
    accessToken: "[redacted]",
    chatgptAccountId: "ws-1",
    chatgptPlanType: null
  });
  assert.deepEqual(refresh?.frame.result, { accessToken: "[redacted]", chatgptAccountId: "ws-1", chatgptPlanType: "pro" });
  const params = other?.frame.params ?? {};
  for (const key of ["idToken", "refresh_token", "chatgptAccessToken", "rejectedAccessToken", "X-Api-Key", "APIKey", "clientSecret", "secretAccessKey", "access_key", "AWS_SECRET_ACCESS_KEY"]) {
    assert.equal(params[key], "[redacted]", key);
  }
  assert.deepEqual(params.credentials, { user: "[redacted]", pass: "[redacted]" });
  assert.deepEqual(params.usage, { input_tokens: 812, outputTokens: 40 });
  assert.deepEqual(params.tokens, { input: 5, output: 7 });
  assert.equal(params.maxTokens, 4096);
  assert.deepEqual(params.tokenUsage, { total: 3 });
  assert.equal(params.tokenizer, "o200k");
  assert.deepEqual(params.headers, { "X-Custom": "[redacted]" });
});

test("a long string is capped per record", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  log.write({ type: "result", text: "x".repeat(65_536 + 500) });
  log.close();
  const written = readLines(filePath)[0] as { text: string };
  assert.ok(written.text.endsWith("…[truncated]"));
  assert.ok(written.text.length < 65_536 + 100);
});

test("a cyclic frame is bounded by the depth cap, not fatal", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  const cyclic: Record<string, unknown> = { type: "loop" };
  cyclic.self = cyclic;
  log.write(cyclic);
  log.write({ type: "fine" });
  log.close();
  const lines = readLines(filePath);
  assert.equal(lines.length, 2, "the cycle terminates at the depth cap and still writes");
  assert.ok(JSON.stringify(lines[0]).length < 10_000, "cyclic input stays bounded");
  assert.deepEqual(lines[1], { type: "fine" });
});

test("the file rotates past 10 MiB and keeps at most 10 generations", async () => {
  const filePath = await tempFile();
  // Existing bytes may be from a previous host; rotation is bounded even on reopen.
  fs.writeFileSync(filePath, "old");
  fs.truncateSync(filePath, 10 * 1024 * 1024);
  for (let generation = 1; generation <= 9; generation += 1) {
    fs.writeFileSync(`${filePath}.${generation}`, `generation ${generation}`);
  }
  const log = new RawFrameLog({ filePath });
  log.write({ type: "turn/completed" });
  log.close();
  assert.deepEqual(readLines(filePath), [{ type: "turn/completed" }]);
  assert.equal(fs.statSync(`${filePath}.1`).size, 10 * 1024 * 1024);
  assert.equal(fs.readFileSync(`${filePath}.9`, "utf8"), "generation 8");
  assert.equal(fs.readdirSync(path.dirname(filePath)).length, 10);
  assert.equal(fs.statSync(filePath).mode & 0o777, 0o600);
});

test("a writer that cannot open its file degrades to a no-op", async () => {
  const dir = await tempRoot("orq-raw-log-");
  // A directory where the file should be: every write fails.
  const filePath = path.join(dir, "raw.ndjson");
  fs.mkdirSync(filePath);
  const log = new RawFrameLog({ filePath });
  log.write({ type: "turn/completed" });
  log.flush();
  assert.doesNotThrow(() => { log.write({ type: "later" }); log.flush(); });
  // And it stays quiet rather than throwing on every later frame.
  log.write({ type: "turn/completed" });
  log.close();
});

test("the buffer thresholds flush without waiting for the timer", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  // Each record is capped at 64 K chars, so the byte threshold needs ~17 of
  // them — which is still well under the record threshold.
  const big = { type: "payload", blob: "z".repeat(65_536 * 2) };
  log.write(big);
  assert.equal(fs.existsSync(filePath), false, "one record is still buffered");
  for (let i = 0; i < 20; i += 1) {
    log.write(big);
  }
  assert.ok(fs.statSync(filePath).size > 0, "past 1 MiB the buffer flushes itself");
  log.close();
});

test("the record threshold flushes on its own too", async () => {
  const filePath = await tempFile();
  const log = new RawFrameLog({ filePath });
  for (let i = 0; i < 512; i += 1) {
    log.write({ type: "turn/completed", i });
  }
  assert.equal(readLines(filePath).length, 512);
  log.close();
});

// --- the host-wide ceiling ----------------------------------------

async function seedThreadLog(
  threadsRoot: string,
  threadId: string,
  fileName: string,
  bytes: number,
  ageMs = 0
): Promise<string> {
  const dir = path.join(threadsRoot, threadId);
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, fileName);
  fs.writeFileSync(file, "");
  fs.truncateSync(file, bytes);
  if (ageMs > 0) {
    const when = (Date.now() - ageMs) / 1000;
    fs.utimesSync(file, when, when);
  }
  return file;
}

test("the ceiling is enforced ACROSS threads, which rotation alone cannot do", async () => {
  // Rotation bounds one thread at about 100 MiB; only this sweep bounds the sum over threads.
  const threadsRoot = await tempRoot("orq-raw-ceiling-");
  for (let i = 0; i < 6; i += 1) {
    // t0 is the OLDEST, so oldest-first eviction takes it before t5.
    await seedThreadLog(threadsRoot, `t${i}`, "raw.ndjson.1", 128 * 1024 * 1024, (6 - i) * 60_000);
  }
  const result = pruneRawLogDirectory({ threadsRoot });
  assert.equal(result.deleted, 2);
  assert.equal(result.totalBytes, 512 * 1024 * 1024);

  // Oldest first: t0's rung goes before t5's.
  assert.equal(fs.existsSync(path.join(threadsRoot, "t0", "raw.ndjson.1")), false);
  assert.equal(fs.existsSync(path.join(threadsRoot, "t5", "raw.ndjson.1")), true);
});

test("a live file whose thread has an open writer is never unlinked", async () => {
  const threadsRoot = await tempRoot("orq-raw-ceiling-");
  const live = await seedThreadLog(threadsRoot, "live", "raw.ndjson", 300 * 1024 * 1024, 600_000);
  const idle = await seedThreadLog(threadsRoot, "idle", "raw.ndjson", 300 * 1024 * 1024, 300_000);

  pruneRawLogDirectory({
    threadsRoot,
    liveThreadIds: new Set(["live"])
  });
  assert.equal(fs.existsSync(live), true, "a file the host is appending to must survive");
  assert.equal(fs.existsSync(idle), false, "an idle thread's live file is fair game");
});

test("another host's thread is never pruned, by age or by the ceiling (host updates)", async () => {
  const threadsRoot = await tempRoot("orq-raw-ceiling-");
  const theirsLive = await seedThreadLog(threadsRoot, "theirs", "raw.ndjson", 600 * 1024 * 1024, 600_000);
  const theirsStale = await seedThreadLog(threadsRoot, "theirs", "raw.ndjson.3", 100, 30 * 24 * 60 * 60 * 1000);
  const ours = await seedThreadLog(threadsRoot, "ours", "raw.ndjson", 300 * 1024 * 1024, 300_000);

  pruneRawLogDirectory({ threadsRoot, skip: (threadId) => threadId === "theirs" });
  assert.equal(fs.existsSync(theirsLive), true, "the host that writes it may be appending to it");
  assert.equal(fs.existsSync(theirsStale), true);
  assert.equal(fs.existsSync(ours), true, "its bytes do not count towards this host's ceiling either");
});

test("a rung past the age bound is removed even when the ceiling is not reached", async () => {
  const threadsRoot = await tempRoot("orq-raw-ceiling-");
  const stale = await seedThreadLog(
    threadsRoot,
    "t1",
    "raw.ndjson.2",
    100,
    30 * 24 * 60 * 60 * 1000
  );
  const fresh = await seedThreadLog(threadsRoot, "t1", "raw.ndjson.1", 100);
  const result = pruneRawLogDirectory({ threadsRoot });
  assert.equal(fs.existsSync(stale), false);
  assert.equal(fs.existsSync(fresh), true);
  assert.equal(result.deleted, 1);
});

test("a missing threads root is not an error", () => {
  const result = pruneRawLogDirectory({ threadsRoot: path.join(os.tmpdir(), "orq-nope-xyz") });
  assert.deepEqual(result, { deleted: 0, totalBytes: 0 });
});

