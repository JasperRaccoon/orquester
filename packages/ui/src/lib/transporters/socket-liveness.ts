/**
 * Tells a dead WebSocket from a quiet one. A socket can die without a `close`
 * event (a mobile OS, a NAT or a proxy drops it without a word) while
 * `readyState` still reads OPEN.
 *
 * Any inbound frame proves the socket alive. After {@link IDLE_MS} without one
 * the client pings; nothing at all within the deadline means it is dead. The
 * deadline is armed only by a ping, so the late timers of a hidden tab never
 * drop a healthy socket, and a big frame still arriving on a slow link counts
 * as soon as its message does.
 */
// Adapted from T3 Code (MIT): packages/client-runtime/src/rpc/session.ts
const IDLE_MS = 20_000;
const CHECK_MS = 5_000;
const IDLE_PONG_MS = 10_000;
/** After a wake the user is looking at the page: decide sooner. */
const WAKE_PONG_MS = 4_000;

export class SocketLiveness {
  private lastHeardAt = Date.now();
  private deadline: ReturnType<typeof setTimeout> | null = null;
  private readonly timer: ReturnType<typeof setInterval>;

  constructor(
    private readonly ping: () => void,
    private readonly dead: () => void
  ) {
    this.timer = setInterval(() => {
      if (Date.now() - this.lastHeardAt >= IDLE_MS) this.probe(IDLE_PONG_MS);
    }, CHECK_MS);
  }

  /** A frame arrived. */
  heard(): void {
    this.lastHeardAt = Date.now();
    this.clearDeadline();
  }

  /** The page came back (visible, focused, online). */
  wake(): void {
    this.probe(WAKE_PONG_MS);
  }

  stop(): void {
    clearInterval(this.timer);
    this.clearDeadline();
  }

  private probe(withinMs: number): void {
    if (this.deadline) return;
    this.deadline = setTimeout(() => {
      this.stop();
      this.dead();
    }, withinMs);
    this.ping();
  }

  private clearDeadline(): void {
    if (this.deadline) clearTimeout(this.deadline);
    this.deadline = null;
  }
}
