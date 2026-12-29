/** What the store's test files share: temp roots removed at the end, a clock, ids, and the events they append. */

import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { after } from "node:test";

import type { AppendableDomainEvent, Clock, IdGen } from "../services.ts";

const roots: string[] = [];
after(async () => { await Promise.all(roots.map((root) => fs.rm(root, { recursive: true, force: true }))); });
export async function tempRoot(): Promise<string> {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "orq-agent-store-"));
  roots.push(root);
  return root;
}

export const threadDir = (root: string, id: string): string => path.join(root, "threads", id);
export const eventsPathOf = (root: string, id: string): string => path.join(threadDir(root, id), "events.ndjson");

export function fixedClock(iso = "2026-01-01T00:00:00.000Z"): Clock {
  return { now: () => new Date(iso), nowIso: () => iso };
}

/** The attachment sweep compares REAL file mtimes, so its clock moves relative to now. */
export function hoursFromNow(hours: number): Date {
  return new Date(Date.now() + hours * 60 * 60 * 1000);
}

export function countingIds(): IdGen {
  let n = 0;
  return {
    eventId: () => `e${++n}`,
    messageId: (prefix) => `${prefix}:${++n}`,
    // A real UUID shape is load-bearing: the attachment id pattern requires it.
    uuid: () => `00000000-0000-4000-8000-${String(++n).padStart(12, "0")}`
  };
}

export function created(threadId = "t1"): AppendableDomainEvent {
  return {
    eventId: "e-created",
    threadId,
    type: "thread.created",
    payload: {
      projectPath: "/w/p",
      cwd: "/w/p",
      title: "New thread",
      adapter: "claude",
      refId: "claude",
      accountId: "acc-1",
      home: "account",
      modelSelection: { model: "sonnet" },
      runtimeMode: "approval-required"
    },
    occurredAt: "2026-01-01T00:00:00.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  } as AppendableDomainEvent;
}

export function say(threadId: string, id: string, text: string): AppendableDomainEvent {
  return {
    eventId: `e-${id}`,
    threadId,
    type: "thread.message-sent",
    payload: { messageId: id, role: "user", text, streaming: false, turnId: null },
    occurredAt: "2026-01-01T00:00:01.000Z",
    commandId: null,
    causationEventId: null,
    metadata: {}
  } as AppendableDomainEvent;
}
