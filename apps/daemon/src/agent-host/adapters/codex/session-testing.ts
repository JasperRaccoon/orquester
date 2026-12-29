/**
 * Test support: a `CodexSession` over the scripted mock app-server, its events
 * collected the way the adapter's consumer reads them.
 */

import { rmSync } from "node:fs";
import { EventEmitter, once } from "node:events";

import type { RuntimeEvent } from "@orquester/api/agent-chat";

import type { AdapterContext } from "../../adapter.ts";
import { AsyncEventQueue } from "../event-queue.ts";
import { CodexSession, type CodexSessionOptions } from "./session.ts";
import { EventCollector, createFakeContext, writeMockCodexServer, type MockConfig } from "./testing.ts";

export interface CodexSessionRig {
  session: CodexSession;
  events: EventCollector;
  received: () => ReturnType<ReturnType<typeof writeMockCodexServer>["received"]>;
  /** Push a notification; resolves once the session read past it. */
  notify(method: string, params: unknown): Promise<void>;
  waitForSent(method: string): Promise<void>;
  waitForWire(predicate: () => boolean): Promise<void>;
  stop(): Promise<void>;
  closed: () => boolean;
  logs: ReturnType<typeof createFakeContext>["logs"];
  /** Every frame the session logged, both directions, in the order it read or wrote them. */
  rawFrames: ReturnType<typeof createFakeContext>["rawFrames"];
  /** What the session handed `storeAttachment`, which answers `storedId`. */
  stored: Array<{ threadId: string; name: string; mimeType: string; bytes: string; encoding?: string }>;
}

/**
 * Its teardown goes to `cleanups`, which the caller runs in reverse after each
 * test. Without a `storedId` the context stores no attachments.
 */
export function codexSessionRig(
  cleanups: (() => void | Promise<void>)[],
  mock: Omit<MockConfig, "logPath"> & { bin?: string },
  overrides: Partial<CodexSessionOptions> = {},
  storedId?: string
): CodexSessionRig {
  const server =
    mock.bin !== undefined
      ? { bin: mock.bin, dir: null as string | null, received: () => [], notify: () => {} }
      : writeMockCodexServer(mock);
  if (server.dir !== null && server.dir !== undefined) {
    const dir = server.dir;
    cleanups.push(() => rmSync(dir, { recursive: true, force: true }));
  }

  const stored: CodexSessionRig["stored"] = [];
  const storeAttachment: AdapterContext["storeAttachment"] = async (threadId, input) => {
    stored.push({ threadId, ...input });
    return storedId!;
  };
  const { context, logs, rawFrames } = createFakeContext(storedId === undefined ? {} : { storeAttachment });
  const wire = new EventEmitter();
  const logRawFrame = context.logRawFrame;
  context.logRawFrame = (threadId, frame) => {
    logRawFrame(threadId, frame);
    wire.emit("frame");
  };
  const queue = new AsyncEventQueue<RuntimeEvent>();
  const events = new EventCollector(queue, () => wire.emit("frame"));
  let closed = false;
  let seq = 0;

  const session = new CodexSession({
    context,
    threadId: "thread-1",
    cwd: process.cwd(),
    bin: server.bin,
    env: { PATH: process.env.PATH ?? "", HOME: process.env.HOME ?? "/tmp" },
    runtimeMode: "approval-required",
    modelSelection: { model: "gpt-5.5" },
    emit: (draft) => {
      queue.push({
        ...draft,
        eventId: `ev-${++seq}`,
        threadId: "thread-1",
        createdAt: "2026-09-21T00:00:00.000Z"
      } as RuntimeEvent);
    },
    onClosed: () => {
      closed = true;
    },
    ...overrides
  });

  let stopped = false;
  const stop = async (): Promise<void> => {
    if (stopped) {
      return;
    }
    stopped = true;
    await session.stop();
    queue.close();
  };
  cleanups.push(stop);
  const waitForWire = async (predicate: () => boolean): Promise<void> => {
    while (!predicate()) await once(wire, "frame");
  };

  return {
    session,
    events,
    received: () => server.received(),
    waitForWire,
    waitForSent: (method) => waitForWire(() => rawFrames.some(({ frame }) => {
      const logged = frame as { direction: string; frame: { method?: string } };
      return logged.direction === "send" && logged.frame.method === method;
    })),
    notify: async (method, params) => {
      server.notify(method, params);
      await session.readThread();
    },
    stop,
    closed: () => closed,
    logs,
    rawFrames,
    stored
  };
}
