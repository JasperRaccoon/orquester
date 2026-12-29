/**
 * `BoxConnection` over a {@link BoxMux} that can be swapped as the link drops
 * and returns (contracts.ts: "a connection object stays valid across
 * reconnects"). Used by the hub (mux over the box's WebSocket) and by
 * `connectBoxRelay` (mux over a relay socket). Requests made while
 * disconnected wait for the next link until their timeout.
 *
 * Static imports only: this module runs inside the agent host.
 */

import { EventEmitter, once } from "node:events";
import { createServer, type AddressInfo, type Server, type Socket } from "node:net";
import { Duplex, PassThrough, Readable, Writable } from "node:stream";

import {
  BOX_NICS_EVENT,
  BOX_STREAM_FROM_BOX,
  BOX_STREAM_STDERR,
  BOX_STREAM_TO_BOX,
  type BoxAgentCapability,
  type BoxChannelSpec,
  type BoxDetachedProcInfo,
  type BoxHostToBoxMethods,
  type BoxMethodName,
  type BoxMethodParams,
  type BoxMethodResult,
  type BoxNic,
  type BoxPathMap,
  type BoxSysInfo,
  parseBoxNics
} from "@orquester/api";

import type { BoxConnection, BoxExecOptions, BoxHostForward, BoxProcess, BoxRequestOptions } from "../contracts.ts";
import { BOX_DISCONNECTED, BoxError, disconnectedError, type BoxMux, type MuxChannel } from "./mux.ts";

export const DEFAULT_REQUEST_TIMEOUT_MS = 30_000;
/** How long exec/attach/open wait for a link before failing. */
export const CHANNEL_OPEN_TIMEOUT_MS = 30_000;
/** The pause before a watch the box did not restore is asked for again; doubles up to the maximum. */
const WATCH_RETRY_MIN_MS = 1_000;
const WATCH_RETRY_MAX_MS = 60_000;

export interface LinkInfo {
  sys: BoxSysInfo;
  paths: BoxPathMap;
  agentVersion: string;
  procs: BoxDetachedProcInfo[];
  /** The latest hello's `capabilities` (absent: none, or not told — the relay does not carry them). */
  capabilities?: BoxAgentCapability[];
  /** The latest hello's `sshHostKey` (with `ssh-server`). */
  sshHostKey?: string;
  /** The latest NIC report (hello, then `sys.nics`); absent: not reported. */
  nics?: BoxNic[];
}

/** A Readable fed by one inbound stream, returning credit as it drains. */
class ChannelReadable extends Readable {
  private held = 0;
  private finished = false;
  private readonly credit: (bytes: number) => void;

  constructor(credit: (bytes: number) => void) {
    super();
    this.credit = credit;
  }

  /** Bytes after {@link finish} (a peer that sends past its eof) are dropped, never pushed after EOF. */
  feed(chunk: Buffer): void {
    if (this.finished || this.readableEnded || this.destroyed) return;
    if (this.push(chunk)) this.credit(chunk.byteLength);
    else this.held += chunk.byteLength;
  }

  override _read(): void {
    if (this.held > 0) {
      const bytes = this.held;
      this.held = 0;
      this.credit(bytes);
    }
  }

  finish(): void {
    if (this.finished) return;
    this.finished = true;
    if (!this.readableEnded && !this.destroyed) this.push(null);
  }
}

/**
 * Listens on `port` of 127.0.0.1 and of [::1], which `localhost` reaches first; 0 picks a port free on both.
 * Half-open sockets: a client's FIN travels to the box as eof, and the box's answer can still come back.
 */
async function listenOnLoopback(port: number, onClient: (client: Socket) => void): Promise<Server[]> {
  const listen = async (hostPort: number, host: string): Promise<Server> => {
    const server = createServer({ allowHalfOpen: true }, onClient);
    server.listen(hostPort, host);
    await once(server, "listening");
    return server;
  };
  const v4 = await listen(port, "127.0.0.1");
  try {
    return [v4, await listen((v4.address() as AddressInfo).port, "::1")];
  } catch (error) {
    // Any other failure: a host without IPv6.
    if ((error as NodeJS.ErrnoException).code !== "EADDRINUSE") return [v4];
    await new Promise((resolve) => v4.close(resolve));
    if (port !== 0) throw error;
    return listenOnLoopback(port, onClient);
  }
}

/** A Writable that sends stream 0 of a channel (eof on end). */
function channelWritable(channel: MuxChannel): Writable {
  return new Writable({
    write(chunk: Buffer, _encoding, callback) {
      channel.send(BOX_STREAM_TO_BOX, chunk).then(
        () => callback(),
        // Writing to a channel that already ended is not an error the caller can act on.
        () => callback()
      );
    },
    final(callback) {
      channel.sendEof(BOX_STREAM_TO_BOX);
      callback();
    }
  });
}

/** A Duplex over a channel: writes → stream 0, reads ← stream 1. */
export function channelDuplex(channel: MuxChannel): Duplex {
  let held = 0;
  let ended = false;
  const duplex: Duplex = new Duplex({
    read() {
      if (held > 0) {
        const bytes = held;
        held = 0;
        channel.consumed(bytes);
      }
    },
    write(chunk: Buffer, _encoding, callback) {
      if (channel.closed) {
        // Like writing to a socket the peer already closed: nothing to deliver to.
        callback();
        return;
      }
      channel.send(BOX_STREAM_TO_BOX, chunk).then(
        () => callback(),
        () => callback()
      );
    },
    final(callback) {
      channel.sendEof(BOX_STREAM_TO_BOX);
      callback();
    },
    destroy(error, callback) {
      // After a graceful end of both directions the box sends `close`; a
      // close from here would race its last writes. Anything else aborts.
      if (error || !(duplex.readableEnded && duplex.writableFinished)) {
        channel.close(error ? { code: "ABORTED", message: error.message } : undefined);
      }
      callback(error);
    }
  });
  channel.onData = (stream, chunk) => {
    if (stream !== BOX_STREAM_FROM_BOX || ended) return;
    if (duplex.push(chunk)) channel.consumed(chunk.byteLength);
    else held += chunk.byteLength;
  };
  channel.onEof = (stream) => {
    if (stream === BOX_STREAM_FROM_BOX && !ended) {
      ended = true;
      duplex.push(null);
    }
  };
  // The box sends `close` once both directions are done (or on failure); the
  // host only closes to abort (destroy). Buffered output is still delivered.
  channel.onClose = (error) => {
    if (error && error.code !== BOX_DISCONNECTED && !ended) {
      ended = true;
      duplex.destroy(error);
      return;
    }
    if (!ended) {
      ended = true;
      duplex.push(null);
    }
    const settle = (): void => {
      if (!duplex.destroyed) duplex.destroy();
    };
    if (duplex.readableEnded) settle();
    else duplex.once("end", settle);
  };
  return duplex;
}

/**
 * A process in the box (contracts.ts `BoxProcess`). `outputOffset` is the
 * detached-output offset reached so far (stdout + stderr bytes, plus any
 * `droppedBytes` an attach reported), for a later `attach`.
 *
 * A detached process (`procId` set) whose channel is lost with the link —
 * also before it opened, or when no link came back in time to open it —
 * emits `detached`, never `error`: the process may be running in the box.
 */
export class RemoteBoxProcess extends EventEmitter implements BoxProcess {
  readonly stdin: Writable;
  readonly stdout: ChannelReadable;
  readonly stderr: ChannelReadable;
  readonly procId: string | null;
  pid: number | null = null;
  exitCode: number | null = null;
  signalCode: NodeJS.Signals | null = null;
  killed = false;
  outputOffset: number;

  private channel: MuxChannel | null = null;
  private done = false;
  /** `spawn` was emitted. */
  private spawned = false;
  /** The abort was reported as `error`. */
  private aborted = false;
  /** Takes the abort listener off the signal. */
  private offAbort: (() => void) | null = null;
  private pendingSize: { cols: number; rows: number } | null = null;
  private pendingSignals: string[] = [];

  constructor(connection: LinkedBoxConnection, spec: BoxChannelSpec, procId: string | null, fromOffset: number, signal?: AbortSignal) {
    super();
    this.procId = procId;
    this.outputOffset = fromOffset;
    let resolveChannel!: (channel: MuxChannel) => void;
    let rejectChannel!: (error: Error) => void;
    const channelReady = new Promise<MuxChannel>((resolve, reject) => {
      resolveChannel = resolve;
      rejectChannel = reject;
    });
    channelReady.catch(() => undefined);
    const ready = channelReady.then((channel) => channel.opened);
    ready.catch(() => undefined);
    const credit = (bytes: number): void => this.channel?.consumed(bytes);
    this.stdout = new ChannelReadable(credit);
    this.stderr = new ChannelReadable(credit);
    this.stdin = new Writable({
      write: (chunk: Buffer, _encoding, callback) => {
        ready.then(() => this.channel!.send(BOX_STREAM_TO_BOX, chunk)).then(
          () => callback(),
          () => callback()
        );
      },
      final: (callback) => {
        ready.then(
          () => {
            this.channel?.sendEof(BOX_STREAM_TO_BOX);
            callback();
          },
          () => callback()
        );
      }
    });
    if (signal) {
      const onAbort = (): void => {
        if (this.done) return;
        this.aborted = true;
        this.kill("SIGTERM");
        this.emit("error", Object.assign(new Error("The operation was aborted"), { name: "AbortError", code: "ABORT_ERR" }));
      };
      if (signal.aborted) queueMicrotask(onAbort);
      else signal.addEventListener("abort", onAbort, { once: true });
      this.offAbort = () => signal.removeEventListener("abort", onAbort);
    }
    connection.openMuxChannel(spec, CHANNEL_OPEN_TIMEOUT_MS).then(
      (channel) => {
        this.wire(channel);
        resolveChannel(channel);
        channel.opened.then(
          () => this.reportOpen(),
          (error: Error) => this.failOrDetach(error)
        );
      },
      (error: Error) => {
        rejectChannel(error);
        this.failOrDetach(error);
      }
    );
  }

  /**
   * Reports the open once. Frames that came in the same chunk as `opened` are handled before
   * `channel.opened` calls back, so they call it too: a short process spawns before it exits.
   */
  private reportOpen(): void {
    const channel = this.channel;
    const info = channel?.openedInfo;
    if (this.spawned || !channel || !info) return;
    this.spawned = true;
    this.pid = info.pid ?? null;
    if (info.droppedBytes) this.outputOffset += info.droppedBytes;
    if (this.pendingSize) channel.resize(this.pendingSize.cols, this.pendingSize.rows);
    for (const name of this.pendingSignals) channel.signal(name);
    this.pendingSignals = [];
    this.emit("spawn");
  }

  /** A failure before the channel opened: a lost link only detaches a detached process. */
  private failOrDetach(error: Error): void {
    if (this.procId !== null && (error as BoxError).code === BOX_DISCONNECTED) {
      this.detach();
      return;
    }
    this.fail(error);
  }

  private detach(): void {
    if (this.done) return;
    this.end();
    this.emit("detached");
  }

  private wire(channel: MuxChannel): void {
    this.channel = channel;
    channel.onData = (stream, chunk) => {
      this.reportOpen();
      this.outputOffset += chunk.byteLength;
      if (stream === BOX_STREAM_FROM_BOX) this.stdout.feed(chunk);
      else if (stream === BOX_STREAM_STDERR) this.stderr.feed(chunk);
    };
    channel.onEof = (stream) => {
      this.reportOpen();
      if (stream === BOX_STREAM_FROM_BOX) this.stdout.finish();
      else if (stream === BOX_STREAM_STDERR) this.stderr.finish();
    };
    channel.onExit = (code, signal) => {
      this.reportOpen();
      this.finishWith(code, (signal as NodeJS.Signals | null) ?? null);
    };
    channel.onClose = (error) => {
      this.reportOpen();
      if (this.done) return;
      if (error && error.code !== BOX_DISCONNECTED && error.code !== "CLOSED") {
        this.fail(error);
        return;
      }
      // The link dropped (or the box gave up) before `exit`.
      if (this.procId !== null) {
        this.detach();
        return;
      }
      this.end();
      this.signalCode = "SIGHUP";
      this.emit("exit", null, "SIGHUP");
    };
  }

  /** Nothing more comes from the box: no abort is reported from here on. */
  private end(): void {
    this.done = true;
    this.offAbort?.();
    this.offAbort = null;
    this.stdout.finish();
    this.stderr.finish();
  }

  private finishWith(code: number | null, signal: NodeJS.Signals | null): void {
    if (this.done) return;
    this.exitCode = code;
    this.signalCode = signal;
    this.end();
    this.emit("exit", code, signal);
  }

  private fail(error: Error): void {
    if (this.done) return;
    this.end();
    // An aborted process already said why it ends; a listener taken with `once` is gone.
    if (!this.aborted) this.emit("error", error);
  }

  kill(signal: NodeJS.Signals = "SIGTERM"): boolean {
    if (this.done) return false;
    this.killed = true;
    if (this.channel && this.pid !== null) this.channel.signal(signal);
    else this.pendingSignals.push(signal);
    return true;
  }

  resize(cols: number, rows: number): void {
    if (this.done) return;
    if (this.channel && this.pid !== null) this.channel.resize(cols, rows);
    else this.pendingSize = { cols, rows };
  }
}

type Waiter = { resolve: (mux: BoxMux) => void; reject: (error: Error) => void; cleanup: () => void };

export interface LinkedBoxConnectionOptions {
  /** Re-issue active `fs.watch` requests on every new link. */
  replay?: boolean;
  /** A new link's box failed to restore this watch, which is asked for again until it does. Told once per link. */
  onWatchLost?: (watchId: string, error: Error) => void;
}

export class LinkedBoxConnection implements BoxConnection {
  readonly boxId: string;
  private info: LinkInfo;
  private mux: BoxMux | null = null;
  private waiters = new Set<Waiter>();
  private readonly events = new EventEmitter();
  private readonly status = new EventEmitter();
  private readonly anyEvent = new Set<(name: string, data: unknown) => void>();
  private readonly watches = new Map<string, BoxMethodParams<BoxHostToBoxMethods, "fs.watch">>();
  /** Those of `watches` the box may not have, from a new link until it answered for them. */
  private readonly unrestored = new Set<string>();
  /** Counts the links attached: a watch is restored for the latest one only, also when a relay socket's one mux is attached again. */
  private attachments = 0;
  private readonly replay: boolean;
  private readonly onWatchLost: LinkedBoxConnectionOptions["onWatchLost"];

  constructor(boxId: string, info: LinkInfo, options: LinkedBoxConnectionOptions = {}) {
    this.boxId = boxId;
    this.info = info;
    this.replay = options.replay ?? false;
    this.onWatchLost = options.onWatchLost;
    this.events.setMaxListeners(0);
    this.status.setMaxListeners(0);
  }

  get sys(): BoxSysInfo {
    return this.info.sys;
  }
  get paths(): BoxPathMap {
    return this.info.paths;
  }
  get agentVersion(): string {
    return this.info.agentVersion;
  }
  get connected(): boolean {
    return this.mux !== null && !this.mux.isShutDown;
  }
  get capabilities(): readonly BoxAgentCapability[] {
    return this.info.capabilities ?? [];
  }
  get sshHostKey(): string | null {
    return this.info.sshHostKey ?? null;
  }
  get nics(): readonly BoxNic[] | null {
    return this.info.nics ?? null;
  }

  detachedProcs(): BoxDetachedProcInfo[] {
    return this.info.procs.map((proc) => ({ ...proc }));
  }

  /** Whether `mux` is the link this connection is attached to. */
  currentLinkIs(mux: BoxMux): boolean {
    return this.mux === mux;
  }

  /** The live mux, if any (the relay passes channels through it). */
  currentMux(): BoxMux | null {
    return this.connected ? this.mux : null;
  }

  /** A link is up. `replay` re-issues active watches on it. */
  attachLink(mux: BoxMux, info: LinkInfo, options: { replay?: boolean } = {}): void {
    this.mux = mux;
    this.attachments += 1;
    this.info = info;
    for (const waiter of [...this.waiters]) {
      this.waiters.delete(waiter);
      waiter.cleanup();
      waiter.resolve(mux);
    }
    this.status.emit("status", true);
    if (options.replay ?? this.replay) for (const watchId of this.watches.keys()) this.unrestored.add(watchId);
    for (const watchId of this.unrestored) void this.restoreWatch(mux, watchId);
  }

  /** Update what the latest hello said without a reconnect. */
  updateInfo(info: LinkInfo): void {
    this.info = info;
  }

  /** The link dropped. */
  detachLink(mux?: BoxMux): void {
    if (mux && this.mux !== mux) return;
    if (this.mux === null) return;
    this.mux = null;
    this.status.emit("status", false);
  }

  /** Ask for the watch until the box has it, the link is gone or nobody wants it. */
  private async restoreWatch(mux: BoxMux, watchId: string): Promise<void> {
    const attachment = this.attachments;
    const wanted = (): boolean => this.connected && this.attachments === attachment && this.unrestored.has(watchId);
    for (let pause = WATCH_RETRY_MIN_MS; wanted(); pause = Math.min(pause * 2, WATCH_RETRY_MAX_MS)) {
      try {
        const params = this.watches.get(watchId);
        await mux.request("fs.watch", params, { timeoutMs: DEFAULT_REQUEST_TIMEOUT_MS });
        if (wanted()) this.unrestored.delete(watchId);
        return;
      } catch (error) {
        if (!wanted()) return;
        if (pause === WATCH_RETRY_MIN_MS) this.onWatchLost?.(watchId, error as Error);
      }
      await new Promise<void>((resolve) => setTimeout(resolve, pause).unref());
    }
  }

  /** Feed a box event (from the mux's `onEvent`). */
  emitEvent(name: string, data: unknown): void {
    if (name === BOX_NICS_EVENT) {
      const nics = parseBoxNics((data as { nics?: unknown } | null)?.nics);
      if (nics) this.info = { ...this.info, nics };
    }
    this.events.emit(name, data);
    for (const listener of this.anyEvent) listener(name, data);
  }

  /** Every event, for the relay. */
  onAnyEvent(listener: (name: string, data: unknown) => void): () => void {
    this.anyEvent.add(listener);
    return () => this.anyEvent.delete(listener);
  }

  /** Wait for a link until `deadline` (epoch ms). */
  waitMux(deadline: number, signal?: AbortSignal): Promise<BoxMux> {
    const current = this.currentMux();
    if (current) return Promise.resolve(current);
    if (signal?.aborted) return Promise.reject(new BoxError("ABORTED", "Aborted"));
    return new Promise((resolve, reject) => {
      const waiter: Waiter = {
        resolve,
        reject,
        cleanup: () => {
          clearTimeout(timer);
          signal?.removeEventListener("abort", onAbort);
        }
      };
      const onAbort = (): void => {
        this.waiters.delete(waiter);
        waiter.cleanup();
        reject(new BoxError("ABORTED", "Aborted"));
      };
      const timer = setTimeout(() => {
        this.waiters.delete(waiter);
        waiter.cleanup();
        reject(new BoxError(BOX_DISCONNECTED, `Box ${this.boxId} did not reconnect in time`));
      }, Math.max(0, deadline - Date.now()));
      signal?.addEventListener("abort", onAbort, { once: true });
      this.waiters.add(waiter);
    });
  }

  /** Fail every waiter (the connection is being thrown away). */
  rejectWaiters(error: Error): void {
    for (const waiter of [...this.waiters]) {
      this.waiters.delete(waiter);
      waiter.cleanup();
      waiter.reject(error);
    }
  }

  request<K extends BoxMethodName<BoxHostToBoxMethods>>(
    method: K,
    params: BoxMethodParams<BoxHostToBoxMethods, K>,
    options?: BoxRequestOptions
  ): Promise<BoxMethodResult<BoxHostToBoxMethods, K>> {
    return this.requestRaw(method, params, options) as Promise<BoxMethodResult<BoxHostToBoxMethods, K>>;
  }

  async requestRaw(method: string, params: unknown, options: BoxRequestOptions = {}): Promise<unknown> {
    const timeoutMs = options.timeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    const deadline = Date.now() + timeoutMs;
    // An unwatch ends the replayed watch at once, reached or not: a request that cannot get
    // to the box now must not see the watch re-created on the next link (a dropped link ends
    // every box-side watch anyway).
    if (method === "fs.unwatch") this.track(method, params);
    const mux = await this.waitMux(deadline, options.signal);
    const result = await mux.request(method, params, { timeoutMs: Math.max(1, deadline - Date.now()), signal: options.signal });
    this.track(method, params);
    return result;
  }

  private track(method: string, params: unknown): void {
    const p = params as Record<string, unknown>;
    switch (method) {
      case "fs.watch":
        this.watches.set(String(p.watchId), params as BoxMethodParams<BoxHostToBoxMethods, "fs.watch">);
        this.unrestored.delete(String(p.watchId));
        break;
      case "fs.unwatch":
        this.watches.delete(String(p.watchId));
        this.unrestored.delete(String(p.watchId));
        break;
    }
  }

  /** @internal Open a channel on the current (or next) link. */
  async openMuxChannel(spec: BoxChannelSpec, timeoutMs: number): Promise<MuxChannel> {
    const mux = await this.waitMux(Date.now() + timeoutMs);
    return mux.open(spec);
  }

  exec(options: BoxExecOptions): BoxProcess {
    const spec: BoxChannelSpec = {
      kind: "exec",
      command: options.command,
      args: options.args ?? [],
      ...(options.cwd !== undefined ? { cwd: options.cwd } : {}),
      ...(options.env !== undefined ? { env: options.env } : {}),
      ...(options.envUnset !== undefined ? { envUnset: options.envUnset } : {}),
      ...(options.pty !== undefined ? { pty: options.pty } : {}),
      ...(options.detach !== undefined ? { detach: options.detach } : {}),
      ...(options.shell !== undefined ? { shell: options.shell } : {}),
      ...(options.session !== undefined ? { session: options.session } : {})
    };
    return new RemoteBoxProcess(this, spec, options.detach?.procId ?? null, 0, options.signal);
  }

  attach(procId: string, fromOffset: number): BoxProcess {
    return new RemoteBoxProcess(this, { kind: "attach", procId, fromOffset }, procId, fromOffset);
  }

  async openChannel(spec: BoxChannelSpec): Promise<Duplex> {
    const channel = await this.openMuxChannel(spec, CHANNEL_OPEN_TIMEOUT_MS);
    const duplex = channelDuplex(channel);
    // `opened` and a failing `close` can arrive together, before the caller
    // holds the duplex (and its error listener): keep the error to throw it.
    let early: BoxError | null = null;
    const onClose = channel.onClose;
    channel.onClose = (error) => {
      if (error && error.code !== BOX_DISCONNECTED && early === null) early = error;
      onClose?.(error);
    };
    duplex.on("error", () => undefined);
    try {
      await channel.opened;
    } catch (error) {
      duplex.destroy();
      throw error;
    }
    if (early !== null) {
      duplex.destroy();
      throw early;
    }
    channel.onClose = onClose;
    duplex.removeAllListeners("error");
    return duplex;
  }

  openTcp(port: number, host?: string): Promise<Duplex> {
    return this.openChannel(host === undefined ? { kind: "tcp", port } : { kind: "tcp", host, port });
  }

  async forwardToHost(boxPort: number, options: { hostPort?: number } = {}): Promise<BoxHostForward> {
    const sockets = new Set<Socket>();
    const servers = await listenOnLoopback(options.hostPort ?? 0, (client) => {
      sockets.add(client);
      client.once("close", () => sockets.delete(client));
      // A reset, also before the channel opened: `close` follows and does the rest.
      client.on("error", () => undefined);
      client.pause();
      this.openTcp(boxPort).then(
        (upstream) => {
          if (client.destroyed) {
            upstream.destroy();
            return;
          }
          client.pipe(upstream).pipe(client);
          client.resume();
          upstream.on("error", () => client.destroy());
          client.once("close", () => upstream.destroy());
          upstream.once("close", () => client.end());
        },
        () => client.destroy()
      );
    });
    return {
      hostPort: (servers[0]!.address() as AddressInfo).port,
      boxPort,
      close: async () => {
        for (const socket of sockets) socket.destroy();
        await Promise.all(servers.map((server) => new Promise((resolve) => server.close(resolve))));
      }
    };
  }

  /**
   * A download channel (file-read, tar-read): stream 1 as a Readable; errors on a failed close.
   * A `file-read` with a `length` never yields more than `length` bytes: a box that sends
   * more ends the stream with an error instead of growing the host's buffers.
   */
  private async openDownload(spec: BoxChannelSpec, signal?: AbortSignal): Promise<Readable> {
    const channel = await this.openMuxChannel(spec, CHANNEL_OPEN_TIMEOUT_MS);
    const readable = new ChannelReadable((bytes) => channel.consumed(bytes));
    let gotEof = false;
    let returned = false;
    /** A failing close that came before the caller held the stream (with `opened`). */
    let early: BoxError | null = null;
    const limit = spec.kind === "file-read" && spec.length !== undefined ? spec.length : Number.POSITIVE_INFINITY;
    let received = 0;
    channel.onData = (stream, chunk) => {
      if (stream !== BOX_STREAM_FROM_BOX) return;
      received += chunk.byteLength;
      if (received > limit) {
        const error = new BoxError("TOO_LONG", `The box sent more than the ${limit} bytes asked for`);
        channel.close({ code: error.code, message: error.message });
        if (returned) readable.destroy(error);
        else {
          early = error;
          readable.destroy();
        }
        return;
      }
      readable.feed(chunk);
    };
    channel.onEof = (stream) => {
      if (stream === BOX_STREAM_FROM_BOX) gotEof = true;
    };
    channel.onClose = (error) => {
      if (gotEof && !error) readable.finish();
      // Before the caller holds the stream the failure surfaces through `opened`
      // (or, if `opened` came first, from this call).
      else if (!returned) {
        early ??= error;
        readable.destroy();
      } else readable.destroy(error ?? disconnectedError());
    };
    readable.once("close", () => channel.close());
    if (signal) {
      const onAbort = (): void => {
        readable.destroy(new BoxError("ABORTED", "Aborted"));
      };
      signal.addEventListener("abort", onAbort, { once: true });
      readable.once("close", () => signal.removeEventListener("abort", onAbort));
    }
    try {
      await channel.opened;
    } catch (error) {
      readable.destroy();
      throw error;
    }
    if (early !== null) throw early;
    returned = true;
    return readable;
  }

  /** An upload channel (file-write, tar-write): resolves on eof(1)+close, rejects on a failed close. */
  private async upload(spec: BoxChannelSpec, source: Readable): Promise<void> {
    // Take hold of the source right away: a child process's stdout that has
    // no reader when the child exits is drained and discarded by Node.
    const staged = new PassThrough();
    source.once("error", (error) => staged.destroy(error));
    source.pipe(staged);
    // A source that fails before the channel opened is told below.
    staged.on("error", () => undefined);
    let channel: MuxChannel;
    try {
      channel = await this.openMuxChannel(spec, CHANNEL_OPEN_TIMEOUT_MS);
    } catch (error) {
      source.destroy();
      staged.destroy();
      throw error;
    }
    let committed = false;
    let fail!: (error: Error) => void;
    const done = new Promise<void>((resolve, reject) => {
      fail = reject;
      channel.onEof = (stream) => {
        if (stream === BOX_STREAM_FROM_BOX) committed = true;
      };
      channel.onClose = (error) => {
        if (committed && !error) resolve();
        else reject(error ?? new BoxError("WRITE_FAILED", "The box closed the upload without committing it"));
      };
    });
    done.catch(() => undefined);
    try {
      await channel.opened;
    } catch (error) {
      source.destroy();
      staged.destroy();
      throw error;
    }
    const sink = channelWritable(channel);
    const sourceFailed = (error: Error): void => {
      // Nothing was committed: the box drops its temp file on close.
      channel.close({ code: "SOURCE_FAILED", message: error.message });
      fail(error);
    };
    if (staged.errored) {
      sourceFailed(staged.errored);
      throw staged.errored;
    }
    staged.once("error", sourceFailed);
    staged.pipe(sink);
    try {
      await done;
    } catch (error) {
      staged.unpipe(sink);
      source.destroy();
      staged.destroy();
      throw error;
    }
  }

  readFile(path: string, options: { offset?: number; length?: number; signal?: AbortSignal } = {}): Promise<Readable> {
    return this.openDownload(
      {
        kind: "file-read",
        path,
        ...(options.offset !== undefined ? { offset: options.offset } : {}),
        ...(options.length !== undefined ? { length: options.length } : {})
      },
      options.signal
    );
  }

  writeFile(path: string, data: Readable | Uint8Array | string, options: { mode?: number; mkdirs?: boolean } = {}): Promise<void> {
    const source = typeof data === "string" || data instanceof Uint8Array ? Readable.from([Buffer.from(data)]) : data;
    return this.upload(
      {
        kind: "file-write",
        path,
        ...(options.mode !== undefined ? { mode: options.mode } : {}),
        ...(options.mkdirs !== undefined ? { mkdirs: options.mkdirs } : {})
      },
      source
    );
  }

  readTar(path: string, options: { exclude?: string[] } = {}): Promise<Readable> {
    return this.openDownload({ kind: "tar-read", path, ...(options.exclude ? { exclude: options.exclude } : {}) });
  }

  writeTar(path: string, tar: Readable, options: { compression?: "gzip" } = {}): Promise<void> {
    return this.upload({ kind: "tar-write", path, ...(options.compression ? { compression: options.compression } : {}) }, tar);
  }

  onEvent(name: string, listener: (data: unknown) => void): () => void {
    this.events.on(name, listener);
    return () => this.events.off(name, listener);
  }

  onStatus(listener: (connected: boolean) => void): () => void {
    this.status.on("status", listener);
    return () => this.status.off("status", listener);
  }
}
