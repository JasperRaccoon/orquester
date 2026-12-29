/**
 * Claude adapter — the native-history worker.
 *
 * The SDK's history helpers (`getSessionMessages`, `forkSession`) read
 * `process.env` for `CLAUDE_CONFIG_DIR`. The agent host serves several
 * accounts at once, so changing its own environment to read one thread's
 * history would move every other thread's too. This file is therefore run as
 * a **child process** with that one account's env, exactly as T3 does
 * (`apps/server/src/claudeHistoryWorker.ts` + `claude-history-worker.ts`).
 *
 * Usage: `node history-worker.mjs <method> <sessionId> <jsonArgs>`
 * The forkAtTurn method also reads its boundary pairs as JSON on stdin.
 * Prints the JSON result on stdout. Failures exit non-zero with a message on stderr.
 *
 * Plain JavaScript on purpose: it is started for every history read of a
 * managed account (each resume, each rewind), and booting it through
 * `--import tsx` cost seconds per start — enough, on a loaded host, to blow
 * the read's deadline and leave a resumed chat without its history.
 *
 * The SDK import here is static, though this file is not bound by the host's rule against lazy
 * `import()`: that is about the process that survives a deploy, and this is a short-lived child.
 */

import { open, rename, rm } from "node:fs/promises";
import { join } from "node:path";
import { text } from "node:stream/consumers";
import { pipeline } from "node:stream/promises";

import { forkSession, getSessionMessages, importSessionToStore } from "@anthropic-ai/claude-agent-sdk";
// Node 24 strips the types of this pure planner without a tsx boot.
import { forkClaudeAtTurn } from "./fork.ts";

// getSessionMessages displays a preserved segment AFTER its summary, but
// forkSession cuts in file order. At the end of that segment the summary
// must be included too, or Claude reopens the pre-compaction conversation.
function forkPoint(entries, uuid) {
  for (let i = entries.length - 1; i >= 0; i--) {
    const row = entries[i];
    if (row.uuid === uuid) break;
    if (row.type !== "system" || row.subtype !== "compact_boundary") continue;
    const { preservedMessages, preservedSegment } = row.compactMetadata ?? {};
    if (Array.isArray(preservedMessages?.uuids) && preservedMessages.uuids.at(-1) === uuid) {
      return preservedMessages.anchorUuid ?? uuid;
    }
    if (preservedSegment?.tailUuid === uuid) return preservedSegment.anchorUuid ?? uuid;
  }
  return uuid;
}

/**
 * SDK 0.3.278 remaps parentUuid in a fork but leaves compactMetadata pointing
 * into the parent. Both Claude and getSessionMessages then lose the preserved
 * segment. Use the SDK's own old → new pairs, including for the summary
 * anchor, which comes AFTER its boundary. Only touch the new fork's links.
 */
function remapCompactions(entries, sourceId) {
  const boundaries = entries.filter((row) => row.type === "system" && row.subtype === "compact_boundary");
  if (boundaries.length === 0) return;
  const ids = new Map();
  for (const row of entries) {
    if (row.forkedFrom?.sessionId === sourceId && typeof row.forkedFrom.messageUuid === "string") {
      ids.set(row.forkedFrom.messageUuid, row.uuid);
    }
  }
  const remap = (id) => ids.get(id) ?? id;
  for (const row of boundaries) {
    if (!row.compactMetadata) continue;
    // The SDK may share nested metadata with its source entry.
    row.compactMetadata = structuredClone(row.compactMetadata);
    const messages = row.compactMetadata.preservedMessages;
    if (Array.isArray(messages?.uuids)) {
      messages.anchorUuid = remap(messages.anchorUuid);
      messages.uuids = messages.uuids.map(remap);
    }
    const segment = row.compactMetadata.preservedSegment;
    if (segment && typeof segment === "object") {
      segment.anchorUuid = remap(segment.anchorUuid);
      segment.headUuid = remap(segment.headUuid);
      segment.tailUuid = remap(segment.tailUuid);
    }
  }
}

/** Publish only a complete, verified fork. Keep the parent untouched. */
async function writeFork(file, entries) {
  const pending = file + ".tmp";
  const handle = await open(pending, "wx", 0o600);
  try {
    await pipeline(
      function* () {
        for (const entry of entries) yield JSON.stringify(entry) + "\n";
      },
      handle.createWriteStream()
    );
    await rename(pending, file);
  } catch (error) {
    await handle.close().catch(() => {});
    await rm(pending, { force: true }).catch(() => {});
    throw error;
  }
}

/**
 * Read one snapshot. The SDK still selects the chain, cuts it and mints
 * every uuid. Its SessionStore hook lets us repair the new batch and read
 * the fork back through the same SDK before publishing it.
 */
async function forkHistory(sessionId, { projectDir, ...options }, request) {
  if (projectDir === undefined) return forkSession(sessionId, options);
  const transcripts = new Map();
  const sessionStore = {
    async load(key) {
      return transcripts.get(key.sessionId) ?? null;
    },
    async append(key, entries) {
      const transcript = transcripts.get(key.sessionId) ?? [];
      for (const entry of entries) transcript.push(entry);
      transcripts.set(key.sessionId, transcript);
    }
  };
  await importSessionToStore(sessionId, sessionStore, { dir: options.dir, includeSubagents: false });
  const fork = async ({ upToMessageId }) => {
    const result = await forkSession(sessionId, {
      dir: options.dir,
      upToMessageId: forkPoint(transcripts.get(sessionId), upToMessageId),
      sessionStore
    });
    const entries = transcripts.get(result.sessionId);
    if (!entries?.length || result.sessionId === sessionId) throw new Error("Claude returned no fork transcript.");
    remapCompactions(entries, sessionId);
    return result;
  };
  const result = request === undefined
    ? await fork(options)
    : await forkClaudeAtTurn({
        readMessages: ({ sessionId }) =>
          getSessionMessages(sessionId, { dir: options.dir, includeSystemMessages: true, sessionStore }),
        fork
      }, request);
  if (result.sessionId !== null) {
    await writeFork(join(projectDir, result.sessionId + ".jsonl"), transcripts.get(result.sessionId));
  }
  return result;
}

/**
 * Await pipe flush before allowing the worker to exit.
 * @param {string} text
 * @returns {Promise<void>}
 */
function writeAll(text) {
  return new Promise((resolve, reject) => {
    process.stdout.write(text, (error) => {
      if (error) reject(error);
      else resolve();
    });
  });
}

async function main() {
  const [method, sessionId, rawArgs] = process.argv.slice(2);
  if (method === undefined || sessionId === undefined) {
    throw new Error("usage: history-worker <getSessionMessages|forkSession|forkAtTurn> <sessionId> [json]");
  }
  const args = rawArgs === undefined ? {} : JSON.parse(rawArgs);
  const options = args !== null && typeof args === "object" ? args : {};

  if (method === "getSessionMessages") {
    const messages = await getSessionMessages(sessionId, options);
    await writeAll(JSON.stringify(messages));
    return;
  }
  if (method === "forkSession" || method === "forkAtTurn") {
    const request = method === "forkAtTurn" ? JSON.parse(await text(process.stdin)) : undefined;
    const result = await forkHistory(sessionId, options, request);
    await writeAll(JSON.stringify(result));
    return;
  }
  throw new Error(`unknown history method '${method}'`);
}

main().then(
  () => {
    // No `process.exit()`: the write above is flushed, but stdout may still
    // hold queued bytes and the loop must be allowed to drain them.
    process.exitCode = 0;
  },
  (error) => {
    process.stderr.write(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  }
);
