// What the busy-switch and limit-recovery tests share: the manual clock, and the daemon's own chat routes, faked.

import type { EventMessage } from "@orquester/api";

import type { DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse } from "../mcp/daemon-api.ts";
import type { Clock } from "../workflows/contracts.ts";

/** Manual timers: `advance` runs what came due, in order, at once. Never a real sleep. */
export class FakeClock implements Clock {
  private timers: { at: number; fn: () => void; cancelled: boolean }[] = [];
  constructor(public t: number) {}
  now(): Date {
    return new Date(this.t);
  }
  setTimeout(fn: () => void, ms: number): { cancel(): void } {
    const timer = { at: this.t + Math.max(0, ms), fn, cancelled: false };
    this.timers.push(timer);
    return { cancel: () => void (timer.cancelled = true) };
  }
  pending(): number {
    return this.timers.filter((timer) => !timer.cancelled).length;
  }
  advance(ms: number): void {
    this.t += ms;
    for (;;) {
      const due = this.timers.filter((timer) => !timer.cancelled && timer.at <= this.t).sort((a, b) => a.at - b.at)[0];
      if (!due) return;
      due.cancelled = true;
      due.fn();
    }
  }
}

/** A command as the host was sent it. */
export interface Posted {
  path: string;
  body: Record<string, unknown>;
}

/**
 * The daemon's own routes, faked: the head read, the turn / interrupt / account commands (each
 * answered from its receipt when its id was seen before), the bus.
 */
export class FakeApi implements DaemonApi {
  readonly fsRoot = "/w";
  readonly workspacesDir = "/w";
  posts: Posted[] = [];
  private readonly listeners = new Set<(event: EventMessage) => void>();
  turnAnswer: DaemonResponse = { status: 200, body: { seq: 7 } };
  /** What the host's live head read adds: laid over the answer. */
  head: Record<string, unknown> = {};
  /** Commands the host already received, by id (its receipts). */
  receipts = new Map<string, number>();
  /** An account switch the host had not seen. */
  onAccount?: (accountId: string) => void;
  /** An interrupt the host had not seen, by its body. */
  onInterrupt?: (body: Record<string, unknown>) => void;
  boxesOfChat?: DaemonApi["boxesOfChat"];

  async request(method: DaemonMethod, path: string, opts?: DaemonRequestOptions): Promise<DaemonResponse> {
    if (method === "GET" && path.endsWith("/head")) {
      return {
        status: 200,
        body: {
          head: { session: { status: "ready", activeTurnId: null }, modelSelection: { model: "claude-opus" } },
          seq: 1,
          pending: { approvals: [], userInputs: [] },
          goal: null,
          interactionMode: "default",
          startedTurnCount: 1,
          recentTurns: [],
          olderTurnCount: 0,
          runningTurn: null,
          lastSettledTurn: null,
          ...this.head
        }
      };
    }
    const body = (opts?.body ?? {}) as Record<string, unknown>;
    this.posts.push({ path, body });
    const commandId = String(body.commandId ?? "");
    if (this.receipts.has(commandId)) return { status: 200, body: { seq: this.receipts.get(commandId) } };
    if (path.endsWith("/account")) {
      this.receipts.set(commandId, 8);
      this.onAccount?.(String(body.accountId));
      return { status: 200, body: { seq: 8 } };
    }
    if (path.endsWith("/interrupt")) {
      this.receipts.set(commandId, 6);
      this.onInterrupt?.(body);
      return { status: 200, body: { seq: 6 } };
    }
    if (this.turnAnswer.status < 400) this.receipts.set(commandId, 7);
    return this.turnAnswer;
  }
  async uploadAttachment(): Promise<{ status: number; value: unknown }> {
    return { status: 500, value: null };
  }
  subscribe(listener: (event: EventMessage) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }
  /** `session.updated` of tab `id`. */
  emit(id: string): void {
    for (const listener of [...this.listeners]) {
      listener({ id: "e", channel: "sessions", type: "session.updated", createdAt: new Date(0).toISOString(), payload: { id } });
    }
  }
  async publishHtmlRender(): Promise<never> {
    throw new Error("unused");
  }
  async previewHtmlRender(): Promise<never> {
    throw new Error("unused");
  }
  /** The bodies posted to `…/<command>`. */
  sent(command: string): Record<string, unknown>[] {
    return this.posts.filter((post) => post.path.endsWith(`/${command}`)).map((post) => post.body);
  }
  interrupts(): Record<string, unknown>[] {
    return this.sent("interrupt");
  }
  turns(): Record<string, unknown>[] {
    return this.sent("turn");
  }
}
