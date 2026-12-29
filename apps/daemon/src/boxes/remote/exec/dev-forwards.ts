/**
 * Dev servers in boxes and the Browser tab.
 *
 * The server-side Chromium stays on the host, so a dev server listening in a
 * box is reached through a HOST loopback forward (`BoxConnection.forwardToHost`).
 * For a box project:
 *
 * - `suggestions()` turns every sniffed `http(s)://localhost:<port>` (the URL
 *   watcher reads box terminal output like any other) and every listening
 *   port the box reports (`sys.ports`) into a forward, and suggests the
 *   FORWARDED address. Those ports are named by the box, so their forwards
 *   take a free host port the host picks: a box never gets to bind a host
 *   port of its choosing (one a host service or an OAuth callback would use
 *   later).
 * - A Browser tab of a box project opened or navigated to `localhost:<port>`
 *   that no forward serves gets a same-port forward (the port the tab already
 *   points at) before its page loads. When the host has that port in use, the
 *   tab loads a forward on a free one instead (`addressFor`): never what the
 *   host has there. A link or a redirect loads its address without asking, so a
 *   tab that got to the host's port that way is moved to such a forward.
 * - A page that failed to load for want of its forward (a link to another port,
 *   a box that was away) is loaded again once that is there.
 * - The host port of a forward a tab points at is remembered with its box port
 *   (`deps.saved`), so the tab reaches the same dev server after a restart.
 * - Forwards stay up while the project has open sessions or a Browser tab
 *   points at them; once the project's sessions have all ended, the forwards
 *   no tab uses are closed. A destroyed box's forwards are closed.
 *
 * Box projects whose Browser tab runs Chromium IN the box (Linux boxes,
 * `remote/browser`) need none of that: their suggestions are the box-local
 * addresses (`http://localhost:<box port>`), and no forward is made for them.
 *
 * Host projects pass through untouched.
 */

import type { EventEmitter } from "node:events";
import { readFileSync } from "node:fs";

import type { BoxListeningPort, SessionSummary } from "@orquester/api";

import type { BoxConnection, BoxHostForward, BoxHub, BoxRegistry } from "../../contracts.ts";

/** Most suggestions per project, as the URL watcher keeps. */
const MAX_SUGGESTIONS = 8;
/** Box daemons whose ports are never offered. */
const SYSTEM_LISTENERS = new Set(["sshd", "tailscaled", "orq-agent", "systemd-resolved", "systemd-resolve", "containerd", "dockerd", "rpcbind", "chronyd", "cupsd"]);
const LOOPBACK_HOSTS = new Set(["localhost", "127.0.0.1", "0.0.0.0", "[::1]", "[::]"]);
const BINDABLE_ADDRESSES = new Set(["127.0.0.1", "0.0.0.0", "::", "::1", "localhost", "*"]);

export interface BoxDevForwardDeps {
  registry: Pick<BoxRegistry, "locate" | "get" | "onChange">;
  hub: Pick<BoxHub, "get" | "onConnectionChange">;
  /** The daemon's one session list (terminals and chats): a project's open tabs keep its forwards. */
  sessions: { list(projectPath?: string): SessionSummary[]; lifecycle: EventEmitter };
  /** The Browser tabs (`BrowserManager`). */
  browsers: {
    list(projectPath?: string): BrowserTab[];
    lifecycle: EventEmitter;
    /** Loads `url` again in a tab that failed to load it. */
    retryFailedLoad(id: string, url: string): Promise<void>;
    /** Loads what `addressFor` answers for `url` in a tab that shows what the host has there. */
    replaceLoad(id: string, url: string): Promise<void>;
  };
  /** Box projects whose Browser tab runs Chromium in the box (`BoxBrowsers.runsInBox`); none when absent. */
  browserRunsInBox?: (projectPath: string) => boolean;
  /** Box ports that are Orquester's own, not a dev server (a VM browser's debugging port): never suggested. */
  ownPorts?: (boxId: string) => readonly number[];
  /**
   * Where the forwards Browser tabs point at are remembered (`boxDevForwardsPath`), and the daemon's
   * atomic JSON write. Absent: a restart forgets them.
   */
  saved?: { file: string; writeJson(file: string, value: unknown): Promise<void> };
  logger?: { warn(message: string, meta?: Record<string, unknown>): void };
}

interface BrowserTab {
  id: string;
  projectPath: string;
  url: string;
}

interface ForwardEntry {
  boxPort: number;
  projectPath: string;
  /** The host port asked for; undefined: one the host picks. */
  asked: number | undefined;
  forward: Promise<BoxHostForward>;
  /** Settled host port (once listening). */
  hostPort: number | null;
}

/** A forward a Browser tab points at, whose host port is not the box port's number. */
interface SavedForward {
  boxId: string;
  boxPort: number;
  hostPort: number;
}

function isPort(value: unknown): value is number {
  return Number.isInteger(value) && (value as number) > 0 && (value as number) < 65536;
}

/** The forwards read from `deps.saved.file` (a missing or unreadable file: none). */
function readSavedForwards(file: string | undefined): SavedForward[] {
  if (!file) return [];
  let forwards: unknown;
  try {
    forwards = (JSON.parse(readFileSync(file, "utf8")) as { forwards?: unknown } | null)?.forwards;
  } catch {
    return [];
  }
  if (!Array.isArray(forwards)) return [];
  return forwards.flatMap((entry: unknown) => {
    const { boxId, boxPort, hostPort } = (entry ?? {}) as Partial<Record<keyof SavedForward, unknown>>;
    return typeof boxId === "string" && boxId && isPort(boxPort) && isPort(hostPort) ? [{ boxId, boxPort, hostPort }] : [];
  });
}

/** `{ scheme, port }` of a loopback URL, or null for anything else. */
function loopbackTarget(url: string): { scheme: "http" | "https"; port: number } | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return null;
  if (!LOOPBACK_HOSTS.has(parsed.hostname.toLowerCase()) && !LOOPBACK_HOSTS.has(parsed.host.toLowerCase())) return null;
  const scheme = parsed.protocol === "https:" ? "https" : "http";
  const port = parsed.port ? Number(parsed.port) : scheme === "https" ? 443 : 80;
  return isPort(port) ? { scheme, port } : null;
}

function boxNotConnected(): Error {
  return Object.assign(new Error("The project's box is not connected."), { status: 409, code: "BOX_NOT_READY" });
}

/** Whether the forward has, or asked for, this host port. */
function servesHostPort(entry: ForwardEntry, hostPort: number): boolean {
  return entry.hostPort === hostPort || entry.asked === hostPort;
}

/** Listening ports worth offering: user-range, reachable on loopback, not a system daemon. */
function offerablePorts(ports: readonly BoxListeningPort[]): number[] {
  const out = new Set<number>();
  for (const entry of ports) {
    if (entry.port < 1024 || !BINDABLE_ADDRESSES.has(entry.address)) continue;
    const command = entry.command?.split(/[\\/]/).pop()?.toLowerCase() ?? "";
    if (SYSTEM_LISTENERS.has(command)) continue;
    out.add(entry.port);
  }
  return [...out].sort((a, b) => a - b);
}

export class BoxDevForwards {
  /** boxId → its forwards; one box port can have two (a host-picked port and its own number). */
  private readonly forwards = new Map<string, Set<ForwardEntry>>();
  /** The forwards tabs point at, as last written to `deps.saved.file`. */
  private saved: SavedForward[];
  /** Tab id → the host ports it asked for that could not be forwarded, each logged once. */
  private readonly refusedPorts = new Map<string, Set<number>>();
  /** The writes of `deps.saved.file`, in order. */
  private saveQueue: Promise<void> = Promise.resolve();
  private readonly unsubscribe: (() => void)[] = [];

  constructor(private readonly deps: BoxDevForwardDeps) {
    this.saved = readSavedForwards(deps.saved?.file);
    const sweep = (): void => void this.sweep();
    const onTabClosed = ({ id }: { id: string }): void => {
      this.refusedPorts.delete(id);
      this.rememberTabs();
      sweep();
    };
    deps.sessions.lifecycle.on("closed", sweep);
    deps.sessions.lifecycle.on("exited", sweep);
    deps.browsers.lifecycle.on("closed", onTabClosed);
    const onBrowser = (tab: BrowserTab): void => {
      this.rememberTabs();
      void this.followBrowser(tab);
    };
    deps.browsers.lifecycle.on("created", onBrowser);
    deps.browsers.lifecycle.on("updated", onBrowser);
    this.unsubscribe.push(
      () => {
        deps.sessions.lifecycle.off("closed", sweep);
        deps.sessions.lifecycle.off("exited", sweep);
        deps.browsers.lifecycle.off("closed", onTabClosed);
        deps.browsers.lifecycle.off("created", onBrowser);
        deps.browsers.lifecycle.off("updated", onBrowser);
      },
      deps.registry.onChange((boxId) => {
        const record = deps.registry.get(boxId);
        if (!record || record.state === "destroyed") void this.closeBox(boxId);
      }),
      // A box that (re)connects: its persisted tabs' forwards come back.
      deps.hub.onConnectionChange((boxId, connected) => {
        if (connected) void this.restore(boxId);
      })
    );
  }

  /** Stop listening, close every forward and finish the queued writes (daemon shutdown, tests). */
  async dispose(): Promise<void> {
    for (const off of this.unsubscribe.splice(0)) off();
    await Promise.all([...this.forwards.keys()].map((boxId) => this.closeBox(boxId)));
    await this.saveQueue;
  }

  private connectionFor(projectPath: string): { boxId: string; connection: BoxConnection } | null {
    const location = this.deps.registry.locate(projectPath);
    if (location.kind !== "box") return null;
    const connection = location.connection ?? this.deps.hub.get(location.boxId);
    return connection?.connected ? { boxId: location.boxId, connection } : null;
  }

  /**
   * The Browser tab's suggestions for a project. Host projects: `sniffed` as
   * is. Box projects: the forwarded addresses of the sniffed ports, then the
   * box's other listening ports; none while the box is away. A box project
   * whose Chromium runs in the box gets the same ports at their box-local
   * address, with no forward.
   */
  async suggestions(projectPath: string, sniffed: readonly string[]): Promise<string[]> {
    const location = this.deps.registry.locate(projectPath);
    if (location.kind !== "box") return [...sniffed];
    const target = this.connectionFor(projectPath);
    if (!target) return [];
    const wanted: { scheme: "http" | "https"; port: number }[] = [];
    // Marked seen up front: Orquester's own listeners in the box are never offered.
    const seen = new Set<number>(this.deps.ownPorts?.(target.boxId) ?? []);
    for (const url of sniffed) {
      const loop = loopbackTarget(url);
      if (loop && !seen.has(loop.port)) {
        seen.add(loop.port);
        wanted.push(loop);
      }
    }
    try {
      for (const port of offerablePorts(await target.connection.request("sys.ports", {}, { timeoutMs: 10_000 }))) {
        if (!seen.has(port)) {
          seen.add(port);
          wanted.push({ scheme: "http", port });
        }
      }
    } catch (error) {
      this.deps.logger?.warn("box port list failed", { boxId: target.boxId, error: error instanceof Error ? error.message : String(error) });
    }
    if (this.deps.browserRunsInBox?.(projectPath)) {
      return wanted.slice(0, MAX_SUGGESTIONS).map(({ scheme, port }) => `${scheme}://localhost:${port}`);
    }
    const out: string[] = [];
    for (const { scheme, port } of wanted.slice(0, MAX_SUGGESTIONS)) {
      try {
        const hostPort = await this.ensure(target.boxId, target.connection, projectPath, port);
        out.push(`${scheme}://localhost:${hostPort}`);
      } catch (error) {
        this.deps.logger?.warn("box port forward failed", { boxId: target.boxId, port, error: error instanceof Error ? error.message : String(error) });
      }
    }
    return out;
  }

  /** The host port forwarding to `boxPort` of the project's box (made on first use). */
  async hostPortFor(projectPath: string, boxPort: number): Promise<number> {
    const target = this.connectionFor(projectPath);
    if (!target) throw boxNotConnected();
    return this.ensure(target.boxId, target.connection, projectPath, boxPort);
  }

  /**
   * The forward of `boxPort` (made on first use). Without `hostPort` — every port the box names
   * (sniffed from its output, reported as listening) — it takes a free port the host picks: the box
   * never chooses which host loopback port gets bound. `hostPort` is only for a port a Browser tab
   * already points at.
   */
  private ensure(boxId: string, connection: BoxConnection, projectPath: string, boxPort: number, hostPort?: number): Promise<number> {
    let entries = this.forwards.get(boxId);
    if (!entries) {
      entries = new Set();
      this.forwards.set(boxId, entries);
    }
    const existing = [...entries].find((entry) => entry.boxPort === boxPort && (hostPort === undefined || servesHostPort(entry, hostPort)));
    if (existing) return existing.forward.then((forward) => forward.hostPort);
    const entry: ForwardEntry = {
      boxPort,
      projectPath,
      asked: hostPort,
      hostPort: null,
      forward: hostPort === undefined ? connection.forwardToHost(boxPort) : connection.forwardToHost(boxPort, { hostPort })
    };
    entries.add(entry);
    const own = entries;
    return entry.forward.then(
      (forward) => {
        entry.hostPort = forward.hostPort;
        return forward.hostPort;
      },
      (error: unknown) => {
        own.delete(entry);
        throw error;
      }
    );
  }

  /**
   * The address a tab of the project loads for `url` (`BrowserManager.setBeforeLoad`), once a forward
   * serves it: `url` itself, or for a `localhost:<port>` of a box project whose number the host has in
   * use, a forward on a free port. Rejects when the box cannot be reached: whatever the host has on
   * that port is not what the tab asks for.
   */
  async addressFor(projectPath: string, url: string): Promise<string> {
    const port = this.forwardedPort(projectPath, url);
    if (port === null) return url;
    const target = this.connectionFor(projectPath);
    if (!target) throw boxNotConnected();
    const boxPort = this.boxPortOf(target.boxId, port) ?? port;
    try {
      await this.ensure(target.boxId, target.connection, projectPath, boxPort, port);
      return url;
    } catch {
      // The host has that port in use, or may not bind it.
    }
    try {
      const address = new URL(url);
      address.hostname = "localhost";
      address.port = String(await this.ensure(target.boxId, target.connection, projectPath, boxPort));
      return address.href;
    } catch (error) {
      this.deps.logger?.warn("box port forward failed", { boxId: target.boxId, port: boxPort, error: error instanceof Error ? error.message : String(error) });
      throw error;
    }
  }

  /** The loopback port of `url` in a box project that needs a forward to reach it: not when its Chromium runs in the box, whose `localhost` it already is. */
  private forwardedPort(projectPath: string, url: string): number | null {
    const loop = loopbackTarget(url);
    if (!loop || this.deps.registry.locate(projectPath).kind !== "box" || this.deps.browserRunsInBox?.(projectPath)) return null;
    return loop.port;
  }

  /**
   * A box project's tab on `localhost:<port>`: a forward serves that host port. With none yet, it is
   * the remembered forward of that port, else the box port of the same number. The tab loads again
   * if it failed without the forward: one made just now, or (`reconnected`) one whose box is back.
   * A tab on a port the host has in use gets a forward on a free one. Never rejects.
   */
  private async followBrowser(tab: BrowserTab, reconnected = false): Promise<void> {
    const port = this.forwardedPort(tab.projectPath, tab.url);
    const target = port === null ? null : this.connectionFor(tab.projectPath);
    if (port === null || !target) return;
    const listening = [...(this.forwards.get(target.boxId) ?? [])].some((entry) => entry.hostPort === port);
    const boxPort = this.boxPortOf(target.boxId, port) ?? port;
    const failed = (error: unknown): void =>
      this.deps.logger?.warn("box port forward failed", { boxId: target.boxId, port, error: error instanceof Error ? error.message : String(error) });
    // Reconnected, also with the port in use on the host: `addressFor` finds a tab refused meanwhile another one.
    let retry = reconnected;
    try {
      await this.ensure(target.boxId, target.connection, tab.projectPath, boxPort, port);
      retry ||= !listening;
    } catch (error) {
      const refused = this.refusedPorts.get(tab.id) ?? new Set<number>();
      this.refusedPorts.set(tab.id, refused);
      if (!refused.has(port)) failed(error);
      refused.add(port);
      await this.deps.browsers.replaceLoad(tab.id, tab.url).catch(failed);
    }
    if (retry) await this.deps.browsers.retryFailedLoad(tab.id, tab.url).catch(failed);
  }

  /** The box port that `hostPort` forwards to, or did when a tab last pointed at it. */
  private boxPortOf(boxId: string, hostPort: number): number | undefined {
    const live = [...(this.forwards.get(boxId) ?? [])].find((entry) => servesHostPort(entry, hostPort));
    return (live ?? this.saved.find((entry) => entry.boxId === boxId && entry.hostPort === hostPort))?.boxPort;
  }

  /** Write the forwards the Browser tabs point at when they changed (same-port ones need no record); a failed write is logged. */
  private rememberTabs(): void {
    const target = this.deps.saved;
    if (!target) return;
    const next = new Map<string, SavedForward>();
    for (const tab of this.deps.browsers.list()) {
      const loop = loopbackTarget(tab.url);
      const location = loop && this.deps.registry.locate(tab.projectPath);
      if (!loop || location?.kind !== "box") continue;
      const boxPort = this.boxPortOf(location.boxId, loop.port);
      if (boxPort !== undefined && boxPort !== loop.port) next.set(`${location.boxId}:${loop.port}`, { boxId: location.boxId, boxPort, hostPort: loop.port });
    }
    const forwards = [...next.values()];
    if (JSON.stringify(forwards) === JSON.stringify(this.saved)) return;
    this.saved = forwards;
    this.saveQueue = this.saveQueue
      .then(() => target.writeJson(target.file, { version: 1, forwards }))
      .catch((error: unknown) => {
        this.deps.logger?.warn("box dev-server forwards could not be saved", { error: error instanceof Error ? error.message : String(error) });
      });
  }

  /** Re-create the forwards persisted Browser tabs of box projects (or of one box) point at (after a restart or reconnect), and load those that failed without. */
  async restore(boxId?: string): Promise<void> {
    const inBox = (tab: BrowserTab): boolean => {
      const location = this.deps.registry.locate(tab.projectPath);
      return location.kind === "box" && (boxId === undefined || location.boxId === boxId);
    };
    await Promise.all(this.deps.browsers.list().filter(inBox).map((tab) => this.followBrowser(tab, true)));
  }

  /** Host ports Browser tabs of `projectPath` currently point at. */
  private portsInUse(projectPath: string): Set<number> {
    const ports = new Set<number>();
    for (const tab of this.deps.browsers.list(projectPath)) {
      const loop = loopbackTarget(tab.url);
      if (loop) ports.add(loop.port);
    }
    return ports;
  }

  /** Close the forwards of projects with no open session, except those a Browser tab uses. */
  async sweep(): Promise<void> {
    const closing: Promise<void>[] = [];
    for (const [boxId, entries] of this.forwards) {
      for (const entry of entries) {
        if (this.deps.sessions.list(entry.projectPath).some((session) => session.status === "running")) continue;
        if (entry.hostPort !== null && this.portsInUse(entry.projectPath).has(entry.hostPort)) continue;
        entries.delete(entry);
        closing.push(entry.forward.then((forward) => forward.close()).catch(() => undefined));
      }
      if (entries.size === 0) this.forwards.delete(boxId);
    }
    await Promise.all(closing);
  }

  private async closeBox(boxId: string): Promise<void> {
    const entries = this.forwards.get(boxId);
    if (!entries) return;
    this.forwards.delete(boxId);
    await Promise.all([...entries].map((entry) => entry.forward.then((forward) => forward.close()).catch(() => undefined)));
  }

  /** Live forwards, for tests and status: box id, box port, host port. */
  list(): { boxId: string; boxPort: number; hostPort: number | null; projectPath: string }[] {
    return [...this.forwards].flatMap(([boxId, entries]) =>
      [...entries].map((entry) => ({ boxId, boxPort: entry.boxPort, hostPort: entry.hostPort, projectPath: entry.projectPath }))
    );
  }
}
