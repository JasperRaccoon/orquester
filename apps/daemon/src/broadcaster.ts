import type { EventMessage, EventsHelloPayload } from "@orquester/api";
import { randomUUID } from "node:crypto";

interface Sink {
  send(data: string): void;
}

/** What is kept for a client that reconnects: the latest events, up to this many and this much text. */
const REPLAY_MAX_EVENTS = 2000;
const REPLAY_MAX_CHARS = 4 * 1024 * 1024;

/**
 * Fan-out for daemon events to every connected `/events` client, so multiple
 * clients (or reconnects) stay in sync on session lifecycle changes. Events are
 * numbered, and the recent ones kept, so a client whose stream dropped for a
 * moment gets what it missed instead of loading everything again ({@link resume}).
 */
export class Broadcaster {
  private sinks = new Set<Sink>();
  /** Names this numbering: another daemon process starts over at 1. */
  private readonly epoch = randomUUID();
  private seq = 0;
  /** The latest events, consecutive, ending at `seq`. */
  private recent: string[] = [];
  private recentChars = 0;

  add(sink: Sink): void {
    this.sinks.add(sink);
  }

  remove(sink: Sink): void {
    this.sinks.delete(sink);
  }

  /** The numbering and its last event. */
  position(): { epoch: string; seq: number } {
    return { epoch: this.epoch, seq: this.seq };
  }

  /** What a client that last saw event `after` of `epoch` is told first, and the events it missed. */
  resume(after: number, epoch: string | undefined): { hello: EventsHelloPayload; missed: string[] } {
    const count = this.seq - after;
    const resumed = epoch === this.epoch && Number.isSafeInteger(after) && count >= 0 && count <= this.recent.length;
    return {
      hello: { ...this.position(), resumed },
      missed: resumed ? this.recent.slice(this.recent.length - count) : []
    };
  }

  publish(channel: string, type: string, payload: unknown): void {
    this.seq += 1;
    const event: EventMessage = {
      id: randomUUID(),
      channel,
      type,
      createdAt: new Date().toISOString(),
      payload,
      seq: this.seq
    };
    const data = JSON.stringify(event);
    this.recent.push(data);
    this.recentChars += data.length;
    while (this.recent.length > REPLAY_MAX_EVENTS || this.recentChars > REPLAY_MAX_CHARS) {
      this.recentChars -= this.recent.shift()!.length;
    }
    for (const sink of this.sinks) {
      try {
        sink.send(data);
      } catch {
        this.sinks.delete(sink);
      }
    }
  }
}
