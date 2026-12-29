import { backoffDelayMs } from "../connection/backoff";

type ChannelFrame = { t: "sub"; id: string } | { t: "unsub"; id: string } | { t: "ping" };

/**
 * One WebSocket that carries every subscription of one kind for one daemon,
 * redials with backoff and re-subscribes. It dials from its constructor, so a
 * subclass must not declare fields: they would be initialised after that.
 */
export abstract class ReconnectingWsChannel<Handlers, ClientFrame, ServerFrame extends { t: string }> {
  private ws: WebSocket | null = null;
  protected readonly subs = new Map<string, Handlers>();
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private attempts = 0;
  /** Pending ping deadline from {@link wake}; a pong (or reconnect) clears it. */
  private pongTimer: ReturnType<typeof setTimeout> | null = null;

  constructor(
    protected readonly wsUrl: string,
    private credential?: string
  ) {
    this.connect();
  }

  /** A server frame for a subscription that is still held. */
  protected abstract deliver(handlers: Handlers, frame: ServerFrame): void;
  protected deliverBinary(_data: ArrayBuffer): void {}
  /** The socket opened; nothing is re-subscribed yet. */
  protected opened(): void {}
  /** The socket was lost, not replaced by a reconnect of this channel. */
  protected lost(_code: number | null): void {}

  /** Update the credential (e.g. after auth) and reconnect if it changed. */
  setCredential(credential?: string): void {
    if (credential === this.credential) {
      return;
    }
    this.credential = credential;
    this.reconnect();
  }

  open(id: string, handlers: Handlers): { close(): void } {
    this.subs.set(id, handlers);
    this.send({ t: "sub", id });
    return {
      close: () => {
        if (this.subs.delete(id)) {
          this.send({ t: "unsub", id });
        }
      }
    };
  }

  /** Dropped while offline: subscriptions are sent again on reconnect, input is lost. */
  send(frame: ClientFrame | ChannelFrame): void {
    if (this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(JSON.stringify(frame));
    }
  }

  /**
   * The page regained visibility/focus/network. Mobile browsers freeze hidden
   * tabs and kill their sockets — often WITHOUT delivering `close` (the
   * half-dead state: readyState still reads OPEN while frames go nowhere). So:
   * a pending backoff timer is short-circuited to redial NOW, a dead socket is
   * torn down and redialed, and an apparently-open socket must answer a ping
   * within the deadline or it is force-reconnected. Safe to call aggressively:
   * on re-subscribe the daemon sends the current state again.
   */
  wake(): void {
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
      this.attempts = 0;
      this.connect();
      return;
    }
    const ws = this.ws;
    if (!ws || ws.readyState === WebSocket.CLOSING || ws.readyState === WebSocket.CLOSED) {
      this.attempts = 0;
      this.reconnect();
      return;
    }
    if (ws.readyState === WebSocket.CONNECTING || this.pongTimer) {
      // Handshake or a previous wake's probe already in flight — let it resolve.
      return;
    }
    this.send({ t: "ping" });
    this.pongTimer = setTimeout(() => {
      this.pongTimer = null;
      this.attempts = 0;
      this.reconnect();
    }, 2500);
  }

  private clearPongDeadline(): void {
    if (this.pongTimer) {
      clearTimeout(this.pongTimer);
      this.pongTimer = null;
    }
  }

  private connect(): void {
    let ws: WebSocket;
    try {
      ws = new WebSocket(this.credential
        ? `${this.wsUrl}?token=${encodeURIComponent(this.credential)}`
        : this.wsUrl);
    } catch {
      this.scheduleReconnect();
      return;
    }
    ws.binaryType = "arraybuffer";
    this.ws = ws;

    ws.onopen = () => {
      this.attempts = 0;
      this.opened();
      for (const id of this.subs.keys()) this.send({ t: "sub", id });
    };

    ws.onmessage = (event: MessageEvent) => {
      if (typeof event.data !== "string") {
        this.deliverBinary(event.data);
        return;
      }
      let frame: ServerFrame & { id: string };
      try {
        frame = JSON.parse(event.data);
      } catch {
        return;
      }
      if (frame.t === "pong") {
        this.clearPongDeadline();
        return;
      }
      const handlers = this.subs.get(frame.id);
      if (handlers) this.deliver(handlers, frame);
    };

    ws.onclose = (event: CloseEvent) => {
      // Superseded by an explicit reconnect (wake/credential change): this close
      // is expected — scheduling another dial here would double-connect.
      if (this.ws !== ws) {
        return;
      }
      this.ws = null;
      this.lost(typeof event?.code === "number" ? event.code : null);
      // A wake-probe deadline racing this close would tear down the redial.
      this.clearPongDeadline();
      this.scheduleReconnect();
    };

    ws.onerror = () => {
      try {
        ws.close();
      } catch {
        /* ignore */
      }
    };
  }

  private reconnect(): void {
    this.clearPongDeadline();
    if (this.reconnectTimer) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
    const old = this.ws;
    this.ws = null;
    try {
      old?.close();
    } catch {
      /* ignore */
    }
    this.connect();
  }

  private scheduleReconnect(): void {
    if (this.reconnectTimer) {
      return;
    }
    // Shared jittered backoff: after a daemon restart, terminals and screencasts
    // of every client must not redial in the same instant.
    const delay = backoffDelayMs(this.attempts);
    this.attempts += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connect();
    }, delay);
  }
}
