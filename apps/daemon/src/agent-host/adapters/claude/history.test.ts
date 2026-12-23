/** Managed-account history is read by the shipped worker over a real OS pipe. */

import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { promises as fs } from "node:fs";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, before, describe, it, type TestContext } from "node:test";

import { forkClaudeAtTurn } from "./fork.ts";
import { createClaudeHistoryReader } from "./history.ts";

const SESSION_ID = "11111111-1111-4111-8111-111111111111";
let root: string;
let configDir: string;

before(async () => {
  root = await fs.mkdtemp(join(tmpdir(), "orq-claude-history-"));
  configDir = join(root, "account");
  // Claude's native projects/<encoded cwd>/<session UUID>.jsonl format.
  const project = join(configDir, "projects", root.replace(/[^a-zA-Z0-9]/g, "-"));
  await fs.mkdir(project, { recursive: true });
  const records = Array.from({ length: 512 }, (_, index) => ({
    type: index % 2 === 0 ? "user" : "assistant",
    uuid: `uuid-${index}`,
    parentUuid: index === 0 ? null : `uuid-${index - 1}`,
    sessionId: SESSION_ID,
    cwd: root,
    timestamp: "2026-09-21T12:00:00.000Z",
    message: {
      role: index % 2 === 0 ? "user" : "assistant",
      content: "x".repeat(64)
    }
  }));
  await fs.writeFile(join(project, `${SESSION_ID}.jsonl`), records.map((record) => JSON.stringify(record)).join("\n") + "\n");
});

after(async () => {
  await fs.rm(root, { recursive: true, force: true });
});

function reader() {
  return createClaudeHistoryReader({
    env: { CLAUDE_CONFIG_DIR: configDir, PATH: process.env.PATH ?? "/usr/bin" },
    cwd: root,
    hostConfigDir: join(root, "host-account")
  });
}

/** Fault only the OS process boundary; the reader still consumes a real child pipe. */
async function workerOutput(t: TestContext, output: string): Promise<void> {
  const script = join(root, "broken-worker.mjs");
  await fs.writeFile(script, `process.stdout.write(${JSON.stringify(output)});\n`);
  const spawn = childProcess.spawn;
  // Node runs the script directly, whatever launcher (`nice`) the real spawn goes through.
  const mocked = t.mock.method(childProcess, "spawn", (
    _command: string,
    _args: readonly string[],
    options: childProcess.SpawnOptions
  ) => spawn(process.execPath, [script], options));
  syncBuiltinESMExports();
  t.after(() => {
    mocked.mock.restore();
    syncBuiltinESMExports();
  });
}

function operationFailure(operation: RegExp): (error: unknown) => boolean {
  return (error) => {
    assert.ok(error instanceof Error);
    assert.ok(!(error instanceof SyntaxError));
    assert.match(error.message, operation);
    return true;
  };
}

describe("claude history worker — the payload survives the pipe", () => {
  it("can rewind an ordinary conversation twice by its original turn ids", async () => {
    const history = reader();
    const first = await forkClaudeAtTurn(history, {
      sessionId: SESSION_ID, cwd: root, firstRemovedTurnId: "uuid-6", boundaries: []
    });
    assert.ok(first.sessionId);
    const second = await forkClaudeAtTurn(history, {
      sessionId: first.sessionId, cwd: root, firstRemovedTurnId: "uuid-2", boundaries: first.retained
    });
    assert.ok(second.sessionId);
    const copy = await history.readMessages({ sessionId: second.sessionId, cwd: root });
    assert.deepEqual(copy.map((message) => message.type), ["user", "assistant"]);
    assert.deepEqual(second.retained, [{ turnId: "uuid-0", uuid: copy[0]!.uuid }]);
    assert.deepEqual(second.droppedTurnIds, ["uuid-2", "uuid-4"]);
  });

  it("never interprets a missing fork id as a rewind to an empty conversation", async (t) => {
    await workerOutput(t, JSON.stringify({ retained: [], droppedTurnIds: ["uuid-2"] }));
    await assert.rejects(
      forkClaudeAtTurn(reader(), {
        sessionId: SESSION_ID, cwd: root, firstRemovedTurnId: "uuid-2", boundaries: []
      }),
      /invalid fork/
    );
  });

  it("keeps the messages Claude linked back into the conversation across a compaction", async () => {
    const sessionId = "22222222-2222-4222-8222-222222222222";
    const project = join(configDir, "projects", root.replace(/[^a-zA-Z0-9]/g, "-"));
    const rows = [
      { type: "user", uuid: "old", parentUuid: null, message: { role: "user", content: "old" } },
      { type: "assistant", uuid: "kept", parentUuid: "old", message: { role: "assistant", content: "kept" } },
      {
        type: "system", subtype: "compact_boundary", uuid: "boundary", parentUuid: null,
        compactMetadata: {
          preservedMessages: { anchorUuid: "summary", uuids: ["kept"] },
          preservedSegment: { anchorUuid: "summary", headUuid: "kept", tailUuid: "kept" }
        }
      },
      { type: "user", uuid: "summary", parentUuid: "boundary", isCompactSummary: true, message: { role: "user", content: "summary" } },
      { type: "user", uuid: "first", parentUuid: "summary", message: { role: "user", content: "first" } },
      { type: "assistant", uuid: "reply", parentUuid: "first", message: { role: "assistant", content: "reply" } },
      { type: "user", uuid: "second", parentUuid: "reply", message: { role: "user", content: "second" } }
    ];
    const source = rows.map((row) => JSON.stringify({ ...row, sessionId, cwd: root })).join("\n") + "\n";
    const file = join(project, `${sessionId}.jsonl`);
    await fs.writeFile(file, source);
    const history = reader();
    const messages = await history.readMessages({ sessionId, cwd: root });
    assert.deepEqual(messages.map((m) => m.uuid), ["boundary", "summary", "kept", "first", "reply", "second"]);
    const fork = await forkClaudeAtTurn(history, { sessionId, cwd: root, firstRemovedTurnId: "second", boundaries: [] });
    assert.ok(fork.sessionId);
    const copied = await history.readMessages({ sessionId: fork.sessionId, cwd: root });
    assert.deepEqual(copied.map((m) => m.message), messages.slice(0, -1).map((m) => m.message));
    assert.equal(fork.retained.find((pair) => pair.turnId === "first")?.uuid, copied[3]!.uuid);
    const earlier = await forkClaudeAtTurn(history, {
      sessionId: fork.sessionId, cwd: root, firstRemovedTurnId: "first", boundaries: fork.retained
    });
    assert.ok(earlier.sessionId);
    const prefix = await history.readMessages({ sessionId: earlier.sessionId, cwd: root });
    assert.deepEqual(prefix.map((m) => m.message), messages.slice(0, 3).map((m) => m.message));
    assert.equal(await fs.readFile(file, "utf8"), source);
  });

  it("reads a transcript far larger than the pipe buffer", async () => {
    const messages = await reader().readMessages({ sessionId: SESSION_ID, cwd: root });
    assert.equal(messages.length, 512);
    assert.equal(messages.at(-1)?.uuid, "uuid-511");
    assert.ok(JSON.stringify(messages).length > 64 * 1024);
  });

  it("a truncated payload is a named refusal, not a bare SyntaxError", async (t) => {
    await workerOutput(t, '[{"type":"user","uuid":"incomplete"');
    await assert.rejects(
      () => reader().readMessages({ sessionId: SESSION_ID }),
      operationFailure(/read.*history/i)
    );
  });

  it("names an empty payload rather than throwing 'Unexpected end of JSON input'", async (t) => {
    await workerOutput(t, "");
    await assert.rejects(
      () => reader().readMessages({ sessionId: SESSION_ID }),
      operationFailure(/read.*history/i)
    );
  });

  it("names unparsable output on the fork path too", async (t) => {
    await workerOutput(t, "{not json");
    await assert.rejects(
      () => reader().fork({ sessionId: SESSION_ID, upToMessageId: "uuid-1" }),
      operationFailure(/fork.*conversation/i)
    );
  });
});
