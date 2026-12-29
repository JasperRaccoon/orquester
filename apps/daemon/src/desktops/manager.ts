import { randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import { readFile } from "node:fs/promises";
import { createConnection } from "node:net";
import { sep } from "node:path";
import type { Duplex } from "node:stream";
import {
  DESKTOP_NOT_RUNNING_CODE,
  DESKTOP_UNAVAILABLE_CODE,
  type DesktopActionEventPayload,
  type DesktopActionLogResponse,
  type DesktopActionResponse,
  type DesktopAppSummary,
  type DesktopClosedPayload,
  type DesktopController,
  type DesktopHostStatus,
  type DesktopSize,
  type DesktopStatus,
  type DesktopSummary,
  type DesktopVideoBackend,
  type DesktopVoxlStatus,
  type DesktopVoxlStream,
  type DesktopWindow,
  type DesktopWindowAction,
  type DesktopWindowsPayload,
  type RecentLaunch
} from "@orquester/api";
import { headChars } from "@orquester/api/agent-chat";
import {
  DESKTOP_DEFAULT_RENDER_THREADS,
  DESKTOP_DEFAULT_SIZE,
  DESKTOP_MAX_EXITED_APPS,
  DESKTOP_MAX_RECENT_LAUNCHES,
  type DesktopAppRecord,
  type DesktopRecord,
  type RecentLaunchRecord,
  desktopRecordSchema,
  desktopRecordVideo,
  desktopRuntimeDir
} from "@orquester/config";
import { errorText } from "../error-text.ts";
import { KeyedQueue } from "../keyed-queue.ts";
import type { DesktopAudioHub, DesktopAudioSpawn } from "./audio.ts";
import {
  type DesktopScreenshotEncoder,
  DesktopAutomationService,
  automationEngineUnavailable,
  screenshotEncoderUnavailable
} from "./automation-service.ts";
import type { DesktopAutomationTarget, OpenDesktopAutomation } from "./automation/types.ts";
import { type DesktopBoxes, type DesktopGroupOwner, type DesktopHost, type DesktopWatch, LocalDesktopHost, waitFor } from "./desktop-host.ts";
import { DesktopError } from "./errors.ts";
import {
  CLIENT_CONF_CONTENT,
  DESKTOP_HOST_WINDOW,
  DESKTOP_SESSION_PREFIX,
  type DesktopLayout,
  appEnvFileContent,
  appFile,
  appWindowName,
  defaultPaContent,
  desktopLayout,
  desktopSessionName,
  hostScriptArgs
} from "./host-env.ts";
import { DesktopHostInstallError } from "./host-status.ts";
import { type ReconciledDesktop, reconcile } from "./reconcile.ts";
import { DesktopScreenshotStore } from "./screenshots.ts";
import { DesktopStore } from "./store.ts";
import { DesktopWindowNotFoundError, DesktopWindowTracker, type DesktopWindowTrackerOptions } from "./windows.ts";
import { VOXL_WINDOW } from "./voxl.ts";
import { DesktopVoxlStreams, parseIntText, type VoxlLease } from "./voxl-streams.ts";
import { x11SocketPath } from "./x11/connection.ts";
import { newXauthority } from "./x11/xauth.ts";

// (In its own module so the automation service can throw it without importing the manager.)
export { DesktopError };

/** The tmux calls the manager makes (the daemon's `Tmux`, or a fake in tests). */
export interface DesktopTmux {
  newServiceSession(opts: {
    name: string;
    cwd: string;
    env: Record<string, string>;
    bin: string;
    args: string[];
    windowName?: string;
  }): Promise<void>;
  newServiceWindow(opts: {
    session: string;
    name: string;
    cwd: string;
    env: Record<string, string>;
    bin: string;
    args: string[];
  }): Promise<void>;
  listServiceSessions(prefix: string): Promise<string[]>;
  listServiceWindows(session: string): Promise<Array<{ name: string; panePid: number }>>;
  killServiceSession(name: string): Promise<void>;
}

export interface DesktopManagerOptions {
  /** `<appdir>` — the config path helpers take it. */
  baseDir: string;
  /** `<appdir>/daemon/desktops.json`. */
  indexFile: string;
  tmux: DesktopTmux;
  hostStatus: () => Promise<DesktopHostStatus>;
  /** Installs the host's missing desktop packages and resolves with the new status (absent: not offered). */
  installHost?: () => Promise<DesktopHostStatus>;
  audio?: Pick<DesktopAudioHub, "stopDesktop">;
  /** The env apps start from (default: the session base env with the session PATH). */
  baseEnv?: () => Record<string, string>;
  /** Whether a `/dev/dri/renderD*` node exists (default: probed). */
  renderNode?: () => boolean;
  createTracker?: (options: DesktopWindowTrackerOptions) => DesktopWindowTracker;
  /** How long a new host has to write `ready` (default 15 s). */
  readyTimeoutMs?: number;
  /** SIGTERM → SIGKILL grace for an app, and the bound on waits while stopping (default 5 s). */
  stopGraceMs?: number;
  /** Where the short socket fallback dirs go (default os.tmpdir()). */
  tmpDir?: string;
  /** boxes: desktops in Linux VMs (Ephemeral AI VMs). Absent: every desktop runs on this machine. */
  boxes?: DesktopBoxes;
  logger?: Pick<Console, "warn" | "error">;
  now?: () => Date;
  // Automation (automation-service.ts). index.ts passes the engine
  // (`automation/engine.ts`) and the image workers' encoder; without them every action is refused
  // (503 DESKTOP_AUTOMATION_UNAVAILABLE).
  /** Opens a desktop's automation engine (tests: a fake). */
  openAutomation?: OpenDesktopAutomation;
  /** Encodes a capture as an action's screenshot, in the image workers. */
  encodeScreenshot?: DesktopScreenshotEncoder;
  // voxl (voxl-streams.ts)
  /** This host's voxl (absent: none). A VM desktop gets this binary copied into its VM. */
  voxlStatus?: () => Promise<DesktopVoxlStatus>;
  /** How long voxl keeps running after its last viewer left (default 30 s). */
  voxlIdleStopMs?: number;
}

export interface DesktopManagerEvents {
  created: [DesktopSummary];
  updated: [DesktopSummary];
  closed: [DesktopClosedPayload];
  windows: [DesktopWindowsPayload];
  /** An automation action was logged (`desktop.action`). */
  action: [DesktopActionEventPayload];
}

/** Validated create input: paths are realpaths inside the fs root (the routes' job). */
export interface CreateDesktopInput {
  /** As the client spells it (kept for the UI's project key). */
  projectPath: string;
  /** Its realpath inside the fs root. */
  projectRealPath: string;
  title?: string;
  size?: DesktopSize;
  renderThreads?: number;
  app?: LaunchAppInput;
  /** boxes: the Linux VM the project lives in (the routes contained the paths there); absent: this machine. */
  boxId?: string;
  /** The video backend; absent: `voxl` when the host has a working voxl, else `rfb`. */
  video?: DesktopVideoBackend;
}

/** Validated launch input: `cwd` is a realpath inside the fs root. */
export interface LaunchAppInput {
  command: string;
  cwd: string;
  env: Record<string, string>;
}

/** What the manager knows about one desktop beyond its record. Records are the only persisted part. */
interface Runtime {
  record: DesktopRecord;
  status: DesktopStatus;
  error?: string;
  tracker: DesktopWindowTracker | null;
  windows: DesktopWindow[];
  activeWindowId: string | null;
  dirWatcher: DesktopWatch | null;
  appsWatcher: DesktopWatch | null;
  /** SIGKILL timers of apps asked to stop gracefully. */
  killTimers: Map<string, NodeJS.Timeout>;
  /** Stops owed to an app: asked for before its pgid was known, or a kill the VM's link dropped under (appId → force). */
  pendingStops: Map<string, boolean>;
  /** Lifecycle operations run one at a time per desktop. */
  queue: Promise<unknown>;
  /** Bumped when a host starts, comes up or is taken down: what was seen of an older state is ignored. */
  generation: number;
  syncing: boolean;
  syncAgain: boolean;
  /** boxes: not reconciled against its VM since the daemon started (the VM was not connected yet). */
  awaitingBox: boolean;
  /** boxes: the VM's link dropped while the desktop ran there (its processes keep running). */
  linkDown: boolean;
  /**
   * boxes: what runs in the VM is not known for sure any more — its link dropped (the VM may
   * have rebooted meanwhile), or a kill could not reach it — so the next connect reconciles it
   * again: a desktop whose processes are gone ends stopped, leftovers of a stopped one are killed.
   */
  reconcilePending: boolean;
  /** boxes: what a `starting` desktop is waiting on (the install's latest line, the VM). */
  statusDetail?: string;
  /** boxes: the pending coalesced `updated` for install progress. */
  progressTimer: NodeJS.Timeout | null;
  /** boxes: ends the installs asked for so far (also a queued restart's); a stop or a close replaces it. */
  install: AbortController;
}

/** A desktop to reconcile, as it was before its machine was read: what an operation changed meanwhile is not undone. */
interface ReconcileTarget {
  rt: Runtime;
  generation: number;
  /** (An app launched meanwhile has no window in the listing yet.) */
  knownApps: Set<string>;
}

/** The last state seen of a box with desktops, so only changes act. */
type BoxLinkState = "connected" | "disconnected" | "gone";

const READY_TIMEOUT_MS = 15_000;
const STOP_GRACE_MS = 5_000;
/** The wait of a started host for its window manager, which a healthy one ends within a moment. */
const WINDOW_MANAGER_TIMEOUT_MS = 5_000;
/** The tail of an app log the log route returns, and of host.log in an error. */
const APP_LOG_TAIL_BYTES = 64 * 1024;
const HOST_LOG_ERROR_TAIL_BYTES = 2048;
/** Install progress goes out at most this often. */
const PROGRESS_EMIT_MS = 250;
const MAX_STATUS_DETAIL = 300;
const BOX_UNREACHABLE = "The VM is not connected right now; try again once it is back.";

/**
 * The daemon's desktops: one tmux service session per
 * desktop (`orqsvc-desktop-<id>`) whose `host` window runs desktop-host.sh and
 * whose `app-<appId>` windows run app-run.sh. Everything the scripts report
 * arrives through files in the desktop dir (`ready`, `host.exit`,
 * `apps/<appId>.{pgid,exit}`), watched with fs.watch — never polled. Desktops
 * outlive the daemon; `reattach()` rebuilds their state from tmux and those
 * files on boot.
 *
 * boxes: a desktop of a Linux box project runs entirely in the box — the same
 * scripts, session and files, reached through the box's {@link DesktopHost}.
 * Its record names the box; it is reconciled once the box connects, rides out
 * link drops (`box.connected: false`, everything keeps running there), and
 * ends stopped when the box is gone.
 *
 * Emits `created`/`updated` (the whole summary), `closed` and `windows`.
 */
export class DesktopManager extends EventEmitter<DesktopManagerEvents> {
  private readonly desktops = new Map<string, Runtime>();
  private recent: Record<string, RecentLaunchRecord[]> = {};
  private readonly store: DesktopStore;
  private readonly readyTimeoutMs: number;
  private readonly stopGraceMs: number;
  private readonly logger: Pick<Console, "warn" | "error">;
  private readonly now: () => Date;
  private stopped = false;
  /** This machine. */
  private readonly local: LocalDesktopHost;
  /** boxes: per box, the last link state acted on, and its passes, one at a time. */
  private readonly boxStates = new Map<string, BoxLinkState>();
  private readonly boxPasses = new KeyedQueue();
  /** boxes: boxes whose link dropped since their last pass (each such drop gets a reconcile). */
  private readonly boxesDropped = new Set<string>();
  private readonly unsubscribeBoxes: () => void;
  /** Agents' eyes and hands on running desktops, who controls each, and what they did. */
  private readonly automation: DesktopAutomationService;
  /** The voxl process of each running `voxl` desktop, started while someone watches. */
  private readonly voxl: DesktopVoxlStreams;

  constructor(private readonly options: DesktopManagerOptions) {
    super();
    this.logger = options.logger ?? console;
    this.now = options.now ?? (() => new Date());
    this.readyTimeoutMs = options.readyTimeoutMs ?? READY_TIMEOUT_MS;
    this.stopGraceMs = options.stopGraceMs ?? STOP_GRACE_MS;
    this.local = new LocalDesktopHost({
      baseDir: options.baseDir,
      tmux: options.tmux,
      baseEnv: options.baseEnv,
      renderNode: options.renderNode,
      tmpDir: options.tmpDir,
      voxl: options.voxlStatus
    });
    this.voxl = new DesktopVoxlStreams({
      changed: (id) => {
        const rt = this.desktops.get(id);
        if (rt) this.emitUpdated(rt);
      },
      logger: this.logger,
      readyTimeoutMs: options.readyTimeoutMs,
      stopGraceMs: options.stopGraceMs,
      idleStopMs: options.voxlIdleStopMs
    });
    this.store = new DesktopStore({ file: options.indexFile, logger: this.logger });
    this.store.setSnapshot(() => ({
      desktops: [...this.desktops.values()].map((rt) => rt.record),
      recent: this.recent
    }));
    this.unsubscribeBoxes = options.boxes?.onChange((boxId) => this.boxChanged(boxId)) ?? (() => {});
    this.automation = new DesktopAutomationService({
      open: options.openAutomation ?? automationEngineUnavailable,
      encode: options.encodeScreenshot ?? screenshotEncoderUnavailable,
      screenshots: new DesktopScreenshotStore(options.baseDir, this.logger),
      desktop: (id) => {
        const rt = this.desktops.get(id);
        return rt ? { target: () => this.automationTarget(rt), windows: () => rt.windows } : undefined;
      },
      controlChanged: (id) => {
        const rt = this.desktops.get(id);
        if (rt) this.emitUpdated(rt);
      },
      actionLogged: (payload) => this.emit("action", payload),
      now: this.now,
      logger: this.logger
    });
  }

  /**
   * Read the index. Every desktop starts `stopped` until `reattach()` finds its
   * host; a VM desktop starts `starting` until its VM connects.
   */
  async load(): Promise<void> {
    const file = await this.store.load();
    this.desktops.clear();
    this.boxStates.clear();
    for (const record of file.desktops) {
      const rt = newRuntime(record);
      if (record.box) {
        rt.status = "starting";
        rt.awaitingBox = true;
        rt.statusDetail = "Waiting for the VM to connect…";
      }
      this.desktops.set(record.id, rt);
    }
    this.recent = file.recent;
  }

  hostStatus(): Promise<DesktopHostStatus> {
    return this.options.hostStatus();
  }

  /** Installs what desktops are missing on this host (apt-get as root); the new status. */
  async installHost(): Promise<DesktopHostStatus> {
    if (!this.options.installHost) {
      throw new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, "This daemon cannot install the desktop packages.");
    }
    try {
      return await this.options.installHost();
    } catch (error) {
      if (!(error instanceof DesktopHostInstallError)) throw error;
      throw error.reason === "unavailable"
        ? new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, error.message, error.hint)
        : new DesktopError(500, "DESKTOP_INSTALL_FAILED", error.message);
    }
  }

  /** boxes: the desktop stack in a box as it is now (never installs). */
  async boxHostStatus(boxId: string): Promise<DesktopHostStatus> {
    if (!this.options.boxes) {
      throw new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, "VM desktops are not available on this daemon.");
    }
    return this.options.boxes.status(boxId);
  }

  // ---------------------------------------------------------------------------
  // Reads
  // ---------------------------------------------------------------------------

  /** Every desktop (of `projectPath` when given), in tab order. */
  list(projectPath?: string, projectRealPath?: string): DesktopSummary[] {
    return [...this.desktops.values()]
      .filter(
        (rt) =>
          projectPath === undefined ||
          rt.record.projectPath === projectPath ||
          (projectRealPath !== undefined && realProjectPath(rt.record) === projectRealPath)
      )
      .sort((a, b) => a.record.order - b.record.order || a.record.createdAt.localeCompare(b.record.createdAt))
      .map((rt) => this.summary(rt));
  }

  get(id: string): DesktopSummary | undefined {
    const rt = this.desktops.get(id);
    return rt ? this.summary(rt) : undefined;
  }

  /** The project's recent launches, newest first. */
  recentLaunches(projectPath: string): RecentLaunch[] {
    return (this.recent[projectPath] ?? []).map((launch) => ({
      command: launch.command,
      cwd: launch.cwd,
      env: { ...launch.env },
      lastUsedAt: launch.lastUsedAt
    }));
  }

  /** The last 64 KiB of an app's output ("" when it has none yet). */
  async appLog(id: string, appId: string): Promise<string> {
    const rt = this.mustGet(id);
    if (!rt.record.apps.some((app) => app.id === appId)) {
      throw new DesktopError(404, "DESKTOP_APP_NOT_FOUND", "No such app in this desktop.");
    }
    return this.reachable(rt).readTail(appFile(this.layout(rt.record), appId, "log"), APP_LOG_TAIL_BYTES);
  }

  /** The RFB socket of a RUNNING desktop on this machine, else null (the relay's lookup). */
  vncSocketPath(id: string): string | null {
    const rt = this.desktops.get(id);
    return rt?.status === "running" && rt.record.box === null ? this.layout(rt.record).vncSocket : null;
  }

  /** boxes: how the relay reaches a RUNNING VM desktop's RFB socket (through the box link), else null. */
  vncStream(id: string): (() => Promise<Duplex>) | null {
    const rt = this.desktops.get(id);
    if (rt?.status !== "running" || rt.record.box === null) return null;
    const machine = this.hostOf(rt);
    if (!machine?.connected || !machine.connectUnix) return null;
    const path = this.layout(rt.record).vncSocket;
    return () => machine.connectUnix!(path);
  }

  /**
   * How the voxl relay gets a running `voxl` desktop's voxl (started for the viewer, or shared), else
   * null (not running, RFB, its VM out of reach). The lease's `release()` goes with the viewer.
   */
  voxlUpstream(id: string): (() => Promise<VoxlLease>) | null {
    const rt = this.desktops.get(id);
    if (rt?.status !== "running" || desktopRecordVideo(rt.record) !== "voxl") return null;
    if (rt.record.box !== null && (rt.linkDown || !this.hostOf(rt)?.connected)) return null;
    return () => this.voxl.acquire(id);
  }

  /**
   * The pulse socket of a running desktop with audio (and, in a VM, how to
   * start the encoder there), the reason when it has none, null when not
   * running (or its VM is not connected).
   */
  audioSource(id: string): { pulseSocketPath: string; spawn?: DesktopAudioSpawn } | { unavailable: string } | null {
    const rt = this.desktops.get(id);
    if (rt?.status !== "running") return null;
    if (rt.record.box !== null) {
      const machine = this.hostOf(rt);
      if (!machine?.connected) return null;
      if (rt.record.audio !== true || !machine.audioSpawn) {
        return { unavailable: "This desktop was started without sound (PulseAudio or ffmpeg with pulse and libopus is missing in the VM)." };
      }
      return { pulseSocketPath: this.layout(rt.record).pulseSocket, spawn: machine.audioSpawn };
    }
    if (rt.record.audio !== true) {
      return { unavailable: "This desktop was started without sound (PulseAudio or ffmpeg with pulse and libopus is missing)." };
    }
    return { pulseSocketPath: this.layout(rt.record).pulseSocket };
  }

  // ---------------------------------------------------------------------------
  // Lifecycle
  // ---------------------------------------------------------------------------

  /**
   * Create a desktop and start its host; resolves once it is running or
   * has failed (status `error`, with the tail of host.log). `created` goes out
   * first, while it is still `starting`, so every client opens the tab at once.
   *
   * boxes: in a VM whose desktop stack is incomplete, the missing packages are
   * installed first while the tab shows `starting` with the install's progress
   * (`statusDetail`); an install that cannot happen drops the tab again and
   * throws 409 DESKTOP_UNAVAILABLE with its hint.
   */
  async create(input: CreateDesktopInput): Promise<DesktopSummary> {
    const boxId = input.boxId ?? null;
    const machine = boxId === null ? this.local : this.boxHost(boxId);
    const host = boxId === null ? await this.options.hostStatus() : await this.boxHostStatus(boxId);
    if (boxId === null && !host.available) throw unavailable(host);
    this.requireWritable();
    const id = this.newId();
    const dir = machine.desktopDir(id);
    const video = input.video ?? (await this.defaultVideo());
    const siblings = [...this.desktops.values()].filter((rt) => rt.record.projectPath === input.projectPath);
    const record = desktopRecordSchema.parse({
      id,
      projectPath: input.projectPath,
      projectRealPath: input.projectRealPath,
      title: input.title?.trim() || "Desktop",
      order: siblings.reduce((max, rt) => Math.max(max, rt.record.order + 1), 0),
      createdAt: this.now().toISOString(),
      display: null,
      size: input.size ?? { ...DESKTOP_DEFAULT_SIZE },
      renderThreads: clampThreads(input.renderThreads ?? DESKTOP_DEFAULT_RENDER_THREADS, machine.parallelism),
      socketDir: await machine.socketFallback(dir, id),
      apps: [],
      // Whether this host runs PulseAudio (a passthrough field: older builds keep it).
      audio: host.audioAvailable,
      box: boxId === null ? null : { id: boxId, dir },
      video
    });
    const rt = newRuntime(record);
    rt.status = "starting";
    this.desktops.set(id, rt);
    void this.store.persist();
    this.emit("created", this.summary(rt));
    // A stop (or close) while the VM installs bumps this: the start is then off.
    const generation = rt.generation;
    if (boxId !== null && needsInstall(host)) {
      let installed: DesktopHostStatus | null;
      try {
        installed = await this.installInBox(rt, boxId, rt.install.signal);
      } catch (error) {
        if (this.isCurrent(rt)) {
          this.desktops.delete(id);
          void this.store.persist();
          this.emit("closed", { id });
        }
        throw error;
      }
      if (installed) rt.record.audio = installed.audioAvailable;
    }
    await this.enqueue(rt, async () => {
      // (Closed or stopped while its VM was installing.)
      if (this.isCurrent(rt) && rt.status === "starting" && rt.generation === generation) await this.startHost(rt);
    });
    // (startHost moved the status on; TS still holds the "starting" assigned above.)
    if (input.app && (rt.status as DesktopStatus) === "running") {
      await this.launchApp(id, input.app).catch((error) =>
        this.logger.warn(`Desktop ${id}: first app failed to launch`, error)
      );
    }
    return this.summary(rt);
  }

  /** Stop the host and every app, keeping the record as `stopped` (the tab stays, offering Restart). */
  async stop(id: string): Promise<DesktopSummary> {
    const rt = this.mustGet(id);
    // Before the queue, where a restart may be waiting for the install (a stop out of reach is refused below).
    if (this.hostOf(rt)?.connected) giveUpInstall(rt);
    await this.enqueue(rt, async () => {
      if (!this.isCurrent(rt)) return;
      // A VM desktop is stopped in its VM, so the VM must be reachable (close works without).
      this.reachable(rt);
      await this.teardown(rt);
      rt.status = "stopped";
      rt.error = undefined;
      void this.store.persist();
      this.emitUpdated(rt);
    });
    return this.summary(rt);
  }

  /** Start a new host for a stopped (or failed) desktop, same record and size; apps are not relaunched. */
  async restart(id: string): Promise<DesktopSummary> {
    const rt = this.mustGet(id);
    // Taken before the queue: a stop or a close asked for while this waits its turn counts too.
    const { signal } = rt.install;
    await this.enqueue(rt, async () => {
      if (!this.isCurrent(rt)) return;
      if (rt.status !== "stopped" && rt.status !== "error") {
        throw new DesktopError(409, "DESKTOP_NOT_STOPPED", "Only a stopped desktop can be restarted.");
      }
      if (rt.record.box !== null) {
        await this.restartInBox(rt, rt.record.box.id, signal);
        return;
      }
      const host = await this.options.hostStatus();
      if (!host.available) throw unavailable(host);
      this.requireWritable();
      rt.record.audio = host.audioAvailable;
      rt.status = "starting";
      rt.error = undefined;
      this.emitUpdated(rt);
      await this.startHost(rt);
    });
    return this.summary(rt);
  }

  /**
   * Switch the video backend (PATCH): only the stream changes — a running voxl is stopped for
   * `rfb`; for `voxl` the stream becomes available and voxl starts with its first viewer. The
   * desktop and its apps keep running. `voxl` on a voxl desktop whose stream is `unavailable`
   * looks for voxl again at once (also after the streams stopped retrying a crashing one).
   */
  async update(id: string, request: { video?: DesktopVideoBackend }): Promise<DesktopSummary> {
    const rt = this.mustGet(id);
    await this.enqueue(rt, async () => {
      if (!this.isCurrent(rt) || request.video === undefined) return;
      if (request.video === desktopRecordVideo(rt.record)) {
        if (request.video === "voxl" && this.voxl.state(id)?.state === "unavailable") this.attachVoxl(rt);
        return;
      }
      this.requireWritable();
      rt.record.video = request.video;
      void this.store.persist();
      if (request.video === "voxl") this.attachVoxl(rt);
      else await this.voxl.detach(id, { kill: true });
      this.emitUpdated(rt);
    });
    return this.summary(rt);
  }

  /** A new desktop's backend when the request names none: voxl where the host has a working one. */
  private async defaultVideo(): Promise<DesktopVideoBackend> {
    try {
      return (await this.options.voxlStatus?.())?.available === true ? "voxl" : "rfb";
    } catch {
      return "rfb";
    }
  }

  /**
   * boxes: `restart` of a VM desktop — installs what its VM is missing first
   * (as `create` does), then starts the host there. An install that cannot
   * happen leaves it `error` with the reason and throws 409.
   */
  private async restartInBox(rt: Runtime, boxId: string, signal: AbortSignal): Promise<void> {
    this.reachable(rt);
    this.requireWritable();
    let host: DesktopHostStatus | null = await this.boxHostStatus(boxId);
    rt.status = "starting";
    rt.error = undefined;
    this.emitUpdated(rt);
    if (needsInstall(host)) {
      try {
        host = await this.installInBox(rt, boxId, signal);
      } catch (error) {
        const hint = error instanceof DesktopError && error.hint ? `\n${error.hint}` : "";
        rt.status = "error";
        rt.error = `${errorText(error)}${hint}`;
        this.emitUpdated(rt);
        throw error;
      }
      if (!host) {
        rt.status = "stopped";
        this.emitUpdated(rt);
        return;
      }
    }
    rt.record.audio = host.audioAvailable;
    await this.startHost(rt);
  }

  /**
   * boxes: install the VM's missing desktop packages for a `starting` desktop,
   * its progress in `statusDetail` (coalesced updates). Resolves with the VM's
   * status once complete, with null when a stop or a close gave it up (`signal`);
   * throws a DesktopError when the VM cannot get them.
   */
  private async installInBox(rt: Runtime, boxId: string, signal: AbortSignal): Promise<DesktopHostStatus | null> {
    const boxes = this.options.boxes;
    if (!boxes) throw new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, "VM desktops are not available on this daemon.");
    rt.statusDetail = "Checking the desktop packages in the VM…";
    this.emitUpdated(rt);
    try {
      const host = await boxes.ensure(boxId, (line) => {
        const detail = headChars(line.trim(), MAX_STATUS_DETAIL);
        if (!detail) return;
        rt.statusDetail = detail;
        if (rt.progressTimer) return;
        rt.progressTimer = setTimeout(() => {
          rt.progressTimer = null;
          if (rt.status === "starting") this.emitUpdated(rt);
        }, PROGRESS_EMIT_MS);
        rt.progressTimer.unref?.();
      }, signal);
      if (!host.available) throw unavailable(host, "in the VM");
      return host;
    } catch (error) {
      if (signal.aborted) return null;
      throw error;
    } finally {
      if (rt.progressTimer) clearTimeout(rt.progressTimer);
      rt.progressTimer = null;
      rt.statusDetail = undefined;
    }
  }

  /** Stop everything and drop the record and its directory (tab close, project delete). */
  async close(id: string): Promise<void> {
    const rt = this.mustGet(id);
    giveUpInstall(rt);
    await this.enqueue(rt, async () => {
      if (!this.isCurrent(rt)) return;
      await this.teardown(rt);
      await this.voxl.detach(id);
      this.desktops.delete(id);
      void this.store.persist();
      await this.automation.forget(id);
      this.emit("closed", { id });
    });
  }

  /** Close every desktop of `path` or of any project under it (project, workspace and fs deletes). */
  async closeForProject(path: string): Promise<void> {
    const prefix = path.endsWith(sep) ? path : `${path}${sep}`;
    const doomed = [...this.desktops.values()].filter((rt) =>
      [realProjectPath(rt.record), rt.record.projectPath].some((p) => p === path || p.startsWith(prefix))
    );
    for (const rt of doomed) {
      await this.close(rt.record.id).catch((error) =>
        this.logger.error(`Failed to close desktop ${rt.record.id}`, error)
      );
    }
  }

  // ---------------------------------------------------------------------------
  // Apps and windows
  // ---------------------------------------------------------------------------

  /** Launch an app into a running desktop; it is `starting` until app-run.sh records its pgid. */
  async launchApp(id: string, input: LaunchAppInput): Promise<DesktopAppSummary> {
    const rt = this.mustGet(id);
    return this.enqueue(rt, async () => {
      if (!this.isCurrent(rt) || rt.status !== "running" || rt.record.display === null) {
        throw new DesktopError(409, "DESKTOP_NOT_RUNNING", "The desktop is not running.");
      }
      const machine = this.reachable(rt);
      this.requireWritable();
      const layout = this.layout(rt.record);
      const app: DesktopAppRecord = {
        id: this.newAppId(rt),
        desktopId: id,
        command: input.command,
        cwd: input.cwd,
        env: { ...input.env },
        status: "starting",
        exitCode: null,
        pgid: null,
        startedAt: this.now().toISOString(),
        exitedAt: null
      };
      // The machine's base env, the desktop wiring and the GL rules, the user's
      // variables last (and, on this machine, the plugins' NODE_OPTIONS preload).
      const env = await machine.appEnv({
        layout,
        display: rt.record.display,
        renderThreads: rt.record.renderThreads,
        user: input.env
      });
      const { app: appScript } = await machine.scripts();
      const envFile = appFile(layout, app.id, "env");
      await machine.writeFile(envFile, appEnvFileContent(env, input.cwd, input.command), 0o600);
      rt.record.apps.push(app);
      this.pruneApps(rt);
      this.rememberLaunch(realProjectPath(rt.record), input);
      void this.store.persist();
      this.emitUpdated(rt);
      try {
        await machine.tmux.newServiceWindow({
          session: desktopSessionName(id),
          name: appWindowName(app.id),
          cwd: layout.dir,
          env: {},
          bin: "/bin/sh",
          args: [appScript, layout.dir, app.id]
        });
      } catch (error) {
        await machine.rm(envFile).catch(() => {});
        app.status = "exited";
        app.exitedAt = this.now().toISOString();
        void this.store.persist();
        this.emitUpdated(rt);
        throw new DesktopError(500, "DESKTOP_LAUNCH_FAILED", `Could not launch the app: ${errorText(error)}`);
      }
      // The pgid file may already be there (the watcher then saw it before the app was recorded as ours).
      this.syncApps(rt);
      return appSummary(app);
    });
  }

  /** SIGTERM the app's process group (SIGKILL with `force`, or 5 s later if it is still alive). */
  stopApp(id: string, appId: string, force = false): void {
    const rt = this.mustGet(id);
    const app = rt.record.apps.find((candidate) => candidate.id === appId);
    if (!app) throw new DesktopError(404, "DESKTOP_APP_NOT_FOUND", "No such app in this desktop.");
    if (app.status === "exited") return;
    this.reachable(rt);
    if (app.pgid === null) {
      // Not started yet: applied the moment its pgid appears.
      rt.pendingStops.set(appId, force || (rt.pendingStops.get(appId) ?? false));
      return;
    }
    this.signalApp(rt, app, force);
  }

  async windowAction(id: string, windowId: string, action: DesktopWindowAction): Promise<void> {
    const rt = this.mustGet(id);
    if (rt.status !== "running" || !rt.tracker) {
      throw new DesktopError(409, "DESKTOP_NOT_RUNNING", "The desktop is not running.");
    }
    try {
      await rt.tracker.action(windowId, action);
    } catch (error) {
      if (error instanceof DesktopWindowNotFoundError) {
        throw new DesktopError(404, "DESKTOP_WINDOW_NOT_FOUND", "No such window in this desktop.");
      }
      throw error;
    }
  }

  // ---------------------------------------------------------------------------
  // Automation, control and the action log (automation-service.ts)
  // ---------------------------------------------------------------------------

  /**
   * Run one automation action (`request`: a DesktopActionRequest, validated here) on a running
   * desktop. 409 DESKTOP_CONTROLLED_BY_USER for input while the user controls it, DESKTOP_RESIZED,
   * DESKTOP_NOT_RUNNING; 400 INVALID_ARGUMENT; 404 for an unknown desktop or screenshot.
   */
  runAction(id: string, request: unknown, signal?: AbortSignal): Promise<DesktopActionResponse> {
    this.mustGet(id);
    return this.automation.run(id, request, signal);
  }

  /** `user` takes over, `agent` gives back (to the last agent; none: clears), `null` clears; the summary. */
  setControl(id: string, controller: DesktopController | null): DesktopSummary {
    const rt = this.mustGet(id);
    this.automation.setControl(id, controller);
    return this.summary(rt);
  }

  /** The last automation actions, oldest first. */
  actionLog(id: string): DesktopActionLogResponse {
    this.mustGet(id);
    return { entries: this.automation.entries(id) };
  }

  /** A kept automation screenshot's bytes (404 when there is no such desktop or screenshot). */
  screenshot(id: string, screenshotId: string): Promise<{ mimeType: "image/png" | "image/jpeg"; data: Buffer }> {
    this.mustGet(id);
    return this.automation.screenshot(id, screenshotId);
  }

  /**
   * How the automation engine reaches a running desktop's display, as the window tracker does:
   * this machine's X socket and authority file, or a VM's through its box link.
   */
  private automationTarget(rt: Runtime): DesktopAutomationTarget {
    const display = rt.record.display;
    if (rt.status !== "running" || display === null || rt.linkDown) {
      throw new DesktopError(409, DESKTOP_NOT_RUNNING_CODE, "The desktop is not running.");
    }
    const machine = this.reachable(rt);
    const xauthorityPath = this.layout(rt.record).xauthority;
    const remote = machine.trackerOptions({ display, xauthorityPath, appForPgid: () => null }).remote;
    if (remote) return { display, connect: () => remote.connect(), readAuthority: () => remote.readAuthority() };
    return { display, connect: async () => createConnection(x11SocketPath(display)), readAuthority: () => readFile(xauthorityPath) };
  }

  // ---------------------------------------------------------------------------
  // Boot and shutdown
  // ---------------------------------------------------------------------------

  /**
   * Boot reconciliation: a desktop whose session is live with `ready`
   * and without `host.exit` is running again (watchers and window tracker
   * reconnected); every other one is stopped. A live `orqsvc-desktop-*`
   * session no record claims is killed — but only when the index loaded
   * cleanly, never on an unreadable one.
   *
   * boxes: this machine's desktops are reconciled here; a VM desktop against
   * its VM once that is connected (now, or when it connects).
   */
  async reattach(): Promise<void> {
    await this.reconcileOn(
      this.local,
      [...this.desktops.values()].filter((rt) => rt.record.box === null).map(reconcileTarget)
    );
    const boxIds = new Set([...this.desktops.values()].flatMap((rt) => (rt.record.box ? [rt.record.box.id] : [])));
    for (const boxId of boxIds) this.boxChanged(boxId);
  }

  /**
   * Reconcile `targets` against their machine's tmux and files, and
   * reap that machine's unclaimed desktop sessions. On this machine (boot) the
   * outcome is applied at once. In a box (when it connects) a read that fails —
   * the link dropped again — changes nothing (the next connect retries), and
   * each desktop's outcome is applied in its queue. The desktops an operation (a
   * start, a stop) ran on meanwhile are left as they are and returned: they
   * have to be read again.
   */
  private async reconcileOn(machine: DesktopHost, targets: ReconcileTarget[]): Promise<ReconcileTarget[]> {
    const inBox = machine.boxId !== null;
    const runtimes = targets.map((target) => target.rt);
    const overtaken: ReconcileTarget[] = [];
    let liveSessions: string[];
    const windowsBySession = new Map<string, string[]>();
    try {
      liveSessions = await machine.tmux.listServiceSessions(DESKTOP_SESSION_PREFIX);
      for (const session of liveSessions) {
        windowsBySession.set(
          session,
          (await machine.tmux.listServiceWindows(session)).map((window) => window.name)
        );
      }
    } catch (error) {
      if (inBox) {
        this.logger.warn(`Desktops in box ${machine.boxId}: reattach deferred, its tmux could not be listed`, error);
        return overtaken;
      }
      // tmux could not be read: reconciling now would stop live desktops and kill
      // their apps. Leave every process alone; the desktops show as unknown-stopped.
      this.logger.error("Desktop reattach skipped: tmux could not be listed", error);
      for (const rt of runtimes) {
        rt.status = "error";
        rt.error = "Could not reach tmux at startup; restart the daemon to reattach this desktop.";
        this.emitUpdated(rt);
      }
      return overtaken;
    }
    const readyFiles = new Map<string, number>();
    const hostExitFiles = new Set<string>();
    const appExitFiles = new Map<string, Map<string, number | null>>();
    try {
      for (const rt of runtimes) {
        const layout = this.layout(rt.record);
        // In a box a failed read must not read as "no file": it would stop a live desktop.
        const display = inBox ? parseIntText(await machine.readText(layout.ready)) : await readInt(machine, layout.ready);
        if (display !== null) readyFiles.set(rt.record.id, display);
        if (await machine.exists(layout.hostExit)) hostExitFiles.add(rt.record.id);
        appExitFiles.set(rt.record.id, await readExitFiles(machine, layout, inBox));
      }
    } catch (error) {
      // Only a box's reads throw.
      this.logger.warn(`Desktops in box ${machine.boxId}: reattach deferred, the VM could not be read`, error);
      return overtaken;
    }
    const result = reconcile({
      records: runtimes.map((rt) => rt.record),
      liveSessions,
      windowsBySession,
      readyFiles,
      hostExitFiles,
      appExitFiles,
      indexLoaded: this.store.loaded,
      // Every desktop of this daemon claims its session name, wherever it runs.
      claimedIds: [...this.store.rejectedIds(), ...this.desktops.keys()]
    });

    for (const session of result.reap) {
      this.logger.warn(`Reaping desktop session ${session}${inBox ? ` in box ${machine.boxId}` : ""}: no desktop record claims it.`);
      if (inBox) await this.reapInBox(machine, session);
      else await machine.tmux.killServiceSession(session);
    }
    const now = this.now().toISOString();
    for (const reconciled of result.desktops) {
      const target = targets.find((candidate) => candidate.rt.record.id === reconciled.id);
      if (!target || !this.isCurrent(target.rt)) continue;
      const { rt, generation, knownApps } = target;
      if (!inBox) {
        await this.applyReconciled(machine, rt, reconciled, now);
        continue;
      }
      await this.enqueue(rt, async () => {
        if (this.stopped || !this.isCurrent(rt) || !machine.connected) return;
        if (rt.generation !== generation) {
          // (Taken here, in the desktop's queue: no launch is halfway.)
          overtaken.push(reconcileTarget(rt));
          return;
        }
        const outcome = { ...reconciled, apps: reconciled.apps.filter((app) => knownApps.has(app.id)) };
        if (rt.awaitingBox) await this.applyReconciled(machine, rt, outcome, now);
        else await this.applyReconnected(machine, rt, outcome, now);
        rt.awaitingBox = false;
        rt.reconcilePending = false;
        rt.linkDown = false;
        rt.statusDetail = undefined;
        void this.store.persist();
        this.emitUpdated(rt);
      }).catch((error) => this.logger.warn(`Desktop ${rt.record.id}: reattach in its VM failed`, error));
    }
    if (inBox) return overtaken;
    void this.store.persist();
    for (const rt of runtimes) this.emitUpdated(rt);
    return overtaken;
  }

  /**
   * boxes: a VM desktop's reconciled state after its VM was out of sight (the
   * link dropped, a kill could not reach it). A running one that still runs
   * there carries on (watched and tracked again); one whose processes are gone
   * (the VM restarted, they were killed) ends stopped, saying so. A stopped or
   * failed one with leftovers there (a host that came up after its start timed
   * out, a stop that lost the link) has them killed, and stays as it is.
   */
  private async applyReconnected(machine: DesktopHost, rt: Runtime, reconciled: ReconciledDesktop, now: string): Promise<void> {
    // Starting (its VM installing): the create that is installing it decides what comes next.
    if (rt.status === "starting") return;
    if (rt.status === "stopped" || rt.status === "error") {
      if (reconciled.status !== "running" && !reconciled.killSession) return;
      const layout = this.layout(rt.record);
      for (const outcome of reconciled.apps) {
        if (outcome.status !== "running") continue;
        const app = rt.record.apps.find((candidate) => candidate.id === outcome.id);
        const pgid = app?.pgid ?? (await readInt(machine, appFile(layout, outcome.id, "pgid")));
        if (pgid !== null) await machine.signalGroup(pgid, "SIGKILL", appOwner(layout));
      }
      await this.killHost(rt);
      return;
    }
    await this.applyReconciled(machine, rt, reconciled, now);
    // Running here: still running there, or its processes are gone.
    if (reconciled.status === "running") return;
    this.letGo(rt);
    void this.voxl.detach(rt.record.id);
    this.options.audio?.stopDesktop(rt.record.id);
    rt.error = "The desktop's processes in the VM ended while the VM was out of reach (did it restart?).";
    rt.windows = [];
    rt.activeWindowId = null;
    this.emit("windows", { desktopId: rt.record.id, windows: [], activeWindowId: null });
  }

  /** One desktop's reconciled state, applied: apps, then running (watched, tracked) or stopped. */
  private async applyReconciled(machine: DesktopHost, rt: Runtime, reconciled: ReconciledDesktop, now: string): Promise<void> {
    const layout = this.layout(rt.record);
    for (const outcome of reconciled.apps) {
      const app = rt.record.apps.find((candidate) => candidate.id === outcome.id);
      if (!app) continue;
      if (outcome.status === "exited") {
        const wasLive = app.status !== "exited";
        if (wasLive && reconciled.status === "stopped" && app.pgid !== null) {
          // The host died while the daemon was away; its apps' groups may outlive it.
          // Kill only a group whose leader still carries this desktop's X authority path.
          if (await machine.leaderBelongsTo(app.pgid, layout.xauthority)) await machine.signalGroup(app.pgid, "SIGKILL", appOwner(layout));
        }
        app.status = "exited";
        app.exitCode = outcome.exitCode;
        app.exitedAt = app.exitedAt ?? now;
      } else {
        app.pgid = app.pgid ?? (await readInt(machine, appFile(layout, app.id, "pgid")));
        app.status = app.pgid === null ? "starting" : "running";
      }
    }
    if (reconciled.status === "running") {
      rt.generation += 1;
      rt.status = "running";
      rt.record.display = reconciled.display;
      this.watch(rt);
      await this.startTracker(rt);
      this.syncApps(rt);
      this.attachVoxl(rt, { adopt: true });
    } else {
      rt.status = "stopped";
      rt.record.display = null;
      if (reconciled.killSession) await this.killHost(rt);
    }
  }

  /**
   * boxes: take down a desktop session in a box that no record claims (a tab
   * closed while its VM was unreachable): the app groups still carrying its
   * authority path (out of the session's reach), the session and its host's
   * group, then its directories.
   */
  private async reapInBox(machine: DesktopHost, session: string): Promise<void> {
    const id = session.slice(DESKTOP_SESSION_PREFIX.length);
    const dir = machine.desktopDir(id);
    const socketDir = await machine.socketFallback(dir, id);
    const layout = desktopLayout(dir, socketDir);
    try {
      for (const name of await machine.readdir(layout.appsDir)) {
        if (!name.endsWith(".pgid")) continue;
        const pgid = await readInt(machine, appFile(layout, name.slice(0, -".pgid".length), "pgid"));
        if (pgid !== null) await machine.signalGroup(pgid, "SIGKILL", appOwner(layout));
      }
      const windows = await machine.tmux.listServiceWindows(session).catch(() => []);
      const hostWindow = windows.find((window) => window.name === DESKTOP_HOST_WINDOW);
      await machine.tmux.killServiceSession(session);
      if (hostWindow) {
        await waitFor(machine, layout.dir, () => machine.exists(layout.hostExit), this.stopGraceMs);
        await machine.signalGroup(hostWindow.panePid, "SIGKILL", hostOwner(layout));
      }
      await machine.rm(layout.dir, { recursive: true });
      if (layout.socketDir !== layout.dir) await machine.rm(layout.socketDir, { recursive: true });
    } catch (error) {
      this.logger.warn(`Reaping desktop session ${session} in box ${machine.boxId} failed`, error);
    }
  }

  /**
   * Daemon shutdown: close watchers, trackers and timers only. The desktops
   * keep running in tmux; the next boot reattaches them.
   */
  async shutdown(): Promise<void> {
    this.stopped = true;
    this.unsubscribeBoxes();
    // Held buttons released and borrowed keycodes restored before the daemon exits (bounded).
    await this.automation.shutdown();
    this.voxl.shutdown();
    for (const rt of this.desktops.values()) {
      this.unwatch(rt);
      this.stopTracker(rt);
      for (const timer of rt.killTimers.values()) clearTimeout(timer);
      rt.killTimers.clear();
      if (rt.progressTimer) clearTimeout(rt.progressTimer);
      rt.progressTimer = null;
    }
    await this.store.flush();
  }

  /** Resolves once every queued index write has run (tests, shutdown). */
  flush(): Promise<void> {
    return this.store.flush();
  }

  // ---------------------------------------------------------------------------
  // Host
  // ---------------------------------------------------------------------------

  /** Prepare the dir, open the service session, wait for `ready`. Never throws. */
  private async startHost(rt: Runtime): Promise<void> {
    rt.generation += 1;
    const generation = rt.generation;
    const layout = this.layout(rt.record);
    const session = desktopSessionName(rt.record.id);
    const machine = this.hostOf(rt);
    try {
      if (!machine?.connected) throw new Error(machine ? "the VM is not connected" : "its VM is gone");
      const scripts = await machine.scripts();
      // The socket fallback lives in the shared tmp dir under a recorded name: refuse
      // one someone else created (or a symlink) rather than put our sockets in it.
      await machine.prepareDirs([...new Set([layout.dir, layout.socketDir, layout.pulseDir, layout.runDir, layout.appsDir])]);
      await machine.rm(layout.ready);
      await machine.rm(layout.hostExit);
      // A fresh authority file: removed first, so the new one is created 0600.
      await machine.rm(layout.xauthority);
      await machine.writeFile(layout.xauthority, newXauthority(), 0o600);
      await machine.writeFile(layout.defaultPa, defaultPaContent(layout), 0o600);
      await machine.writeFile(layout.clientConf, CLIENT_CONF_CONTENT, 0o600);
      // A session left over from an earlier host (a failed start) must not collide.
      await machine.tmux.killServiceSession(session);
      await machine.tmux.newServiceSession({
        name: session,
        windowName: DESKTOP_HOST_WINDOW,
        cwd: layout.dir,
        env: {},
        bin: "/bin/sh",
        args: hostScriptArgs(layout, rt.record.size, rt.record.audio === true, scripts.host)
      });
    } catch (error) {
      await this.failStart(rt, `Could not start the desktop host: ${errorText(error)}`);
      return;
    }

    const settled = await waitFor(
      machine,
      layout.dir,
      async () => (await exists(machine, layout.ready)) || (await exists(machine, layout.hostExit)),
      this.readyTimeoutMs
    );
    if (generation !== rt.generation || !this.isCurrent(rt)) return;
    const display = settled && !(await exists(machine, layout.hostExit)) ? await readInt(machine, layout.ready) : null;
    if (display === null) {
      const reason = (await exists(machine, layout.hostExit))
        ? "The desktop host exited while starting."
        : `The desktop did not start within ${Math.round(this.readyTimeoutMs / 1000)} s.`;
      await this.killHost(rt);
      await this.failStart(rt, reason);
      return;
    }
    // What a reconcile read before the host was up says nothing about it.
    rt.generation += 1;
    rt.record.display = display;
    rt.status = "running";
    this.watch(rt);
    await this.startTracker(rt);
    // The host script writes `ready` just before it starts Openbox, and a window opened while
    // Openbox starts may never be managed (no title bar, not in the list): the desktop runs, and
    // its first app starts (this step holds the desktop's queue), once the window manager answers.
    if (rt.tracker) await windowManagerUp(rt.tracker);
    void this.store.persist();
    this.emitUpdated(rt);
    this.attachVoxl(rt);
  }

  /** A running `voxl` desktop's stream: its machine's voxl is looked for (it starts with the first viewer). */
  private attachVoxl(rt: Runtime, options: { adopt?: boolean } = {}): void {
    const machine = this.hostOf(rt);
    const display = rt.record.display;
    if (desktopRecordVideo(rt.record) !== "voxl" || rt.status !== "running" || display === null || !machine || this.stopped) return;
    void this.voxl.attach(
      { id: rt.record.id, machine, layout: this.layout(rt.record), display, session: desktopSessionName(rt.record.id) },
      options
    );
  }

  private async failStart(rt: Runtime, reason: string): Promise<void> {
    const tail = (await tailOf(this.hostOf(rt), this.layout(rt.record).hostLog, HOST_LOG_ERROR_TAIL_BYTES)).trim();
    rt.status = "error";
    rt.error = tail ? `${reason}\n${tail}` : reason;
    rt.record.display = null;
    void this.store.persist();
    this.emitUpdated(rt);
  }

  /**
   * Kill the service session and wait (bounded) for the host's trap to record
   * `host.exit` — by then it has TERMed and reaped its children — then SIGKILL
   * whatever is left of its process group (the pane pid leads it). A VM that
   * cannot be reached (now, or any more by the end) is marked for the next
   * connect, which kills what is left there.
   */
  private async killHost(rt: Runtime): Promise<void> {
    const machine = this.hostOf(rt);
    if (machine && !machine.connected) rt.reconcilePending = true;
    if (!machine?.connected) return;
    const session = desktopSessionName(rt.record.id);
    const layout = this.layout(rt.record);
    const windows = await machine.tmux.listServiceWindows(session).catch(() => []);
    const host = windows.find(
      (window) => window.name === DESKTOP_HOST_WINDOW
    );
    await machine.tmux.killServiceSession(session);
    if (host) {
      await waitFor(machine, layout.dir, () => exists(machine, layout.hostExit), this.stopGraceMs);
      await machine.signalGroup(host.panePid, "SIGKILL", hostOwner(layout));
    }
    // voxl (its own window's group) had the session's hangup; whatever ignored it goes now.
    for (const window of windows) {
      if (window.name === VOXL_WINDOW) await machine.signalGroup(window.panePid, "SIGKILL", hostOwner(layout));
    }
    if (!machine.connected) rt.reconcilePending = true;
  }

  /**
   * Take a desktop down: watchers and tracker off, every
   * live app's group SIGKILLed and its exit awaited (app-run.sh records it once
   * it has reaped the app), then the host, the audio encoder and the directory.
   * Apps end `exited`. A VM desktop whose VM cannot be reached (or is gone)
   * only has its state taken down here; the next connect reaps what is left.
   * A directory that cannot be removed is logged: nothing runs in it any more.
   */
  private async teardown(rt: Runtime): Promise<void> {
    this.letGo(rt);
    // The session's end takes voxl down with it.
    await this.voxl.detach(rt.record.id);
    const layout = this.layout(rt.record);
    const candidate = this.hostOf(rt);
    const machine = candidate?.connected ? candidate : null;
    const live = rt.record.apps.filter((app) => app.status !== "exited");
    if (machine) {
      for (const app of live) {
        app.pgid = app.pgid ?? (await readInt(machine, appFile(layout, app.id, "pgid")));
        if (app.pgid !== null) await machine.signalGroup(app.pgid, "SIGKILL", appOwner(layout));
      }
      const signalled = live.filter((app) => app.pgid !== null);
      if (signalled.length > 0) {
        await waitFor(
          machine,
          layout.appsDir,
          async () => {
            for (const app of signalled) if (!(await exists(machine, appFile(layout, app.id, "exit")))) return false;
            return true;
          },
          this.stopGraceMs
        );
      }
    }
    const exitedAt = this.now().toISOString();
    for (const app of live) {
      // Read first, as `syncApps` does: never `exited` without its code.
      const exitCode = machine ? await readInt(machine, appFile(layout, app.id, "exit")) : null;
      app.status = "exited";
      app.exitCode = exitCode;
      app.exitedAt = exitedAt;
    }
    await this.killHost(rt);
    this.options.audio?.stopDesktop(rt.record.id);
    rt.record.display = null;
    rt.windows = [];
    rt.activeWindowId = null;
    rt.linkDown = false;
    rt.awaitingBox = false;
    rt.statusDetail = undefined;
    this.emit("windows", { desktopId: rt.record.id, windows: [], activeWindowId: null });
    if (!machine) return;
    try {
      await machine.rm(layout.dir, { recursive: true });
      if (layout.socketDir !== layout.dir) await machine.rm(layout.socketDir, { recursive: true });
    } catch (error) {
      this.logger.warn(`Desktop ${rt.record.id}: its directory${machine.boxId === null ? "" : " in the VM"} could not be removed`, error);
    }
  }

  /** Release what the daemon holds of a desktop's host (voxl aside): watches, tracker, stop timers, pending stops. */
  private letGo(rt: Runtime): void {
    rt.generation += 1;
    this.unwatch(rt);
    this.stopTracker(rt);
    for (const timer of rt.killTimers.values()) clearTimeout(timer);
    rt.killTimers.clear();
    rt.pendingStops.clear();
  }

  /**
   * The host exited on its own (Xvnc crash, host killed): "Host exit".
   * boxes: not while the VM's reconnect reconcile is due — a box watch checks
   * again as soon as the link is back, and a `host.exit` its trap wrote while
   * the VM shut down is that reconcile's to report (the VM restarted). One that
   * could not read the VM is still due, so it runs again.
   */
  private async onHostExit(rt: Runtime, generation: number): Promise<void> {
    await this.enqueue(rt, async () => {
      if (generation !== rt.generation || !this.isCurrent(rt) || rt.status !== "running") return;
      if (rt.reconcilePending) {
        if (rt.record.box && this.hostOf(rt)?.connected) this.boxChanged(rt.record.box.id);
        return;
      }
      rt.generation += 1;
      this.unwatch(rt);
      this.stopTracker(rt);
      await this.voxl.detach(rt.record.id);
      const layout = this.layout(rt.record);
      const machine = this.hostOf(rt);
      const exitedAt = this.now().toISOString();
      for (const app of rt.record.apps) {
        if (app.status === "exited") continue;
        // Apps run in their own groups, out of the host trap's reach. A pgid
        // written but not yet synced is read from its file, as teardown does.
        app.pgid = app.pgid ?? (machine ? await readInt(machine, appFile(layout, app.id, "pgid")) : null);
        if (app.pgid !== null) await machine?.signalGroup(app.pgid, "SIGKILL", appOwner(layout));
        app.status = "exited";
        app.exitCode = null;
        app.exitedAt = exitedAt;
        const timer = rt.killTimers.get(app.id);
        if (timer) clearTimeout(timer);
        rt.killTimers.delete(app.id);
      }
      rt.pendingStops.clear();
      await machine?.tmux.killServiceSession(desktopSessionName(rt.record.id));
      this.options.audio?.stopDesktop(rt.record.id);
      const code = machine ? await readInt(machine, layout.hostExit) : null;
      const tail = (await tailOf(machine, layout.hostLog, HOST_LOG_ERROR_TAIL_BYTES)).trim();
      rt.status = "stopped";
      rt.error = `The desktop host exited${code === null ? "" : ` (${code})`}.${tail ? `\n${tail}` : ""}`;
      rt.record.display = null;
      rt.windows = [];
      rt.activeWindowId = null;
      this.emit("windows", { desktopId: rt.record.id, windows: [], activeWindowId: null });
      void this.store.persist();
      this.emitUpdated(rt);
    }).catch((error) => this.logger.error(`Desktop ${rt.record.id}: host exit handling failed`, error));
  }

  // ---------------------------------------------------------------------------
  // Watchers and the window tracker
  // ---------------------------------------------------------------------------

  private watch(rt: Runtime): void {
    this.unwatch(rt);
    const machine = this.hostOf(rt);
    // (After shutdown nothing is watched: a late reconcile must not leave a watch open.)
    if (!machine || this.stopped) return;
    const layout = this.layout(rt.record);
    const generation = rt.generation;
    const checkHost = () => {
      if (this.stopped) return;
      void exists(machine, layout.hostExit).then((exited) => {
        if (exited && !this.stopped) void this.onHostExit(rt, generation);
      });
    };
    try {
      // (A box's watch reports `null` once it is in place, again after each reconnect.)
      rt.dirWatcher = machine.watch(
        layout.dir,
        (name) => {
          if (name === null || name === "host.exit") checkHost();
        },
        (error) => this.logger.warn(`Desktop ${rt.record.id}: dir watch failed`, error)
      );
      // App logs are appended to constantly; only the status files matter.
      rt.appsWatcher = machine.watch(
        layout.appsDir,
        (name) => {
          if (name === null || name.endsWith(".pgid") || name.endsWith(".exit")) this.syncApps(rt);
        },
        (error) => this.logger.warn(`Desktop ${rt.record.id}: apps watch failed`, error)
      );
    } catch (error) {
      this.logger.warn(`Desktop ${rt.record.id}: could not watch its directory`, error);
    }
    // Anything that landed before the watch existed.
    checkHost();
  }

  private unwatch(rt: Runtime): void {
    rt.dirWatcher?.close();
    rt.appsWatcher?.close();
    rt.dirWatcher = null;
    rt.appsWatcher = null;
  }

  /**
   * Apply what app-run.sh reported: `.pgid` → running, `.exit` → exited with its
   * status; and signal the apps a stop is owed to. Coalesced: one pass at a time.
   */
  private syncApps(rt: Runtime): void {
    if (rt.syncing) {
      rt.syncAgain = true;
      return;
    }
    rt.syncing = true;
    const generation = rt.generation;
    void (async () => {
      try {
        do {
          rt.syncAgain = false;
          if (generation !== rt.generation || rt.status !== "running" || !this.isCurrent(rt)) return;
          const machine = this.hostOf(rt);
          if (!machine) return;
          const layout = this.layout(rt.record);
          let changed = false;
          for (const app of rt.record.apps) {
            if (app.status === "exited") continue;
            if (app.pgid === null) {
              const pgid = await readInt(machine, appFile(layout, app.id, "pgid"));
              if (pgid !== null) {
                app.pgid = pgid;
                app.status = "running";
                changed = true;
              }
            }
            const force = rt.pendingStops.get(app.id);
            if (force !== undefined && app.pgid !== null && machine.connected) {
              rt.pendingStops.delete(app.id);
              this.signalApp(rt, app, force);
            }
            const exitPath = appFile(layout, app.id, "exit");
            if (await exists(machine, exitPath)) {
              // Read before the app turns `exited`: a summary taken during
              // the read (`get()`, another update) would show it exited with
              // no code.
              const exitCode = await readInt(machine, exitPath);
              app.status = "exited";
              app.exitCode = exitCode;
              app.exitedAt = this.now().toISOString();
              const timer = rt.killTimers.get(app.id);
              if (timer) clearTimeout(timer);
              rt.killTimers.delete(app.id);
              rt.pendingStops.delete(app.id);
              changed = true;
            }
          }
          if (changed && generation === rt.generation) {
            this.pruneApps(rt);
            rt.tracker?.refreshApps();
            void this.store.persist();
            this.emitUpdated(rt);
          }
        } while (rt.syncAgain);
      } catch (error) {
        this.logger.warn(`Desktop ${rt.record.id}: app state sync failed`, error);
      } finally {
        rt.syncing = false;
      }
    })();
  }

  private async startTracker(rt: Runtime): Promise<void> {
    this.stopTracker(rt);
    const machine = this.hostOf(rt);
    if (rt.record.display === null || !machine?.connected || this.stopped) return;
    const options: DesktopWindowTrackerOptions = machine.trackerOptions({
      display: rt.record.display,
      xauthorityPath: this.layout(rt.record).xauthority,
      appForPgid: (pgid) => rt.record.apps.find((app) => app.pgid === pgid)?.id ?? null
    });
    const tracker = this.options.createTracker?.(options) ?? new DesktopWindowTracker(options);
    rt.tracker = tracker;
    tracker.on("change", (snapshot) => {
      if (rt.tracker !== tracker) return;
      rt.windows = snapshot.windows;
      rt.activeWindowId = snapshot.activeWindowId;
      this.emit("windows", {
        desktopId: rt.record.id,
        windows: snapshot.windows,
        activeWindowId: snapshot.activeWindowId
      });
    });
    tracker.on("resize", (size) => {
      if (rt.tracker !== tracker) return;
      if (size.width === rt.record.size.width && size.height === rt.record.size.height) return;
      rt.record.size = { width: size.width, height: size.height };
      void this.store.persist();
      this.emitUpdated(rt);
    });
    tracker.on("error", (error) => this.logger.warn(`Desktop ${rt.record.id}: window tracker failed`, error));
    try {
      await tracker.start();
      if (rt.tracker !== tracker) return;
      const snapshot = tracker.snapshot();
      rt.windows = snapshot.windows;
      rt.activeWindowId = snapshot.activeWindowId;
    } catch (error) {
      this.logger.warn(`Desktop ${rt.record.id}: window tracker could not connect`, error);
      if (rt.tracker === tracker) {
        tracker.stop();
        rt.tracker = null;
      }
    }
  }

  private stopTracker(rt: Runtime): void {
    rt.tracker?.stop();
    rt.tracker = null;
    // Its display went with the tracker's (stopped, host gone, link down): so does the automation's connection.
    this.automation.release(rt.record.id);
  }

  // ---------------------------------------------------------------------------
  // Helpers
  // ---------------------------------------------------------------------------

  private signalApp(rt: Runtime, app: DesktopAppRecord, force: boolean): void {
    const machine = this.hostOf(rt);
    const owner = appOwner(this.layout(rt.record));
    const { pgid } = app;
    if (pgid === null || !machine) return;
    // A SIGKILL sent into a link that is down, or drops under it, stays owed to the app.
    const oweIfAway = (): void => {
      if (!machine.connected && app.status !== "exited") rt.pendingStops.set(app.id, true);
    };
    const kill = async (): Promise<void> => {
      oweIfAway();
      await machine.signalGroup(pgid, "SIGKILL", owner);
      oweIfAway();
    };
    if (force) {
      void kill();
      return;
    }
    void machine.signalGroup(pgid, "SIGTERM", owner);
    if (rt.killTimers.has(app.id)) return;
    const timer = setTimeout(() => {
      rt.killTimers.delete(app.id);
      if (app.status !== "exited") void kill();
    }, this.stopGraceMs);
    timer.unref?.();
    rt.killTimers.set(app.id, timer);
  }

  /** Keep the newest DESKTOP_MAX_EXITED_APPS exited apps; the older ones' files go too. */
  private pruneApps(rt: Runtime): void {
    const exited = rt.record.apps
      .filter((app) => app.status === "exited")
      .sort((a, b) => (b.exitedAt ?? b.startedAt).localeCompare(a.exitedAt ?? a.startedAt));
    const doomed = new Set(exited.slice(DESKTOP_MAX_EXITED_APPS).map((app) => app.id));
    if (doomed.size === 0) return;
    rt.record.apps = rt.record.apps.filter((app) => !doomed.has(app.id));
    const layout = this.layout(rt.record);
    const machine = this.hostOf(rt);
    for (const appId of doomed) {
      for (const ext of ["log", "exit", "pgid"] as const) {
        void machine?.rm(appFile(layout, appId, ext)).catch(() => {});
      }
    }
  }

  /** Newest first, one entry per command + cwd, capped per project. */
  private rememberLaunch(projectPath: string, input: LaunchAppInput): void {
    const launches = (this.recent[projectPath] ?? []).filter(
      (launch) => !(launch.command === input.command && launch.cwd === input.cwd)
    );
    launches.unshift({
      command: input.command,
      cwd: input.cwd,
      env: { ...input.env },
      lastUsedAt: this.now().toISOString()
    });
    this.recent = { ...this.recent, [projectPath]: launches.slice(0, DESKTOP_MAX_RECENT_LAUNCHES) };
  }

  private layout(record: DesktopRecord): DesktopLayout {
    return desktopLayout(record.box?.dir ?? desktopRuntimeDir(this.options.baseDir, record.id), record.socketDir);
  }

  /** The machine a desktop runs on: this one, or its box's host (null once the box is gone, or without box support). */
  private hostOf(rt: Runtime): DesktopHost | null {
    if (rt.record.box === null) return this.local;
    return this.options.boxes?.host(rt.record.box.id) ?? null;
  }

  /** The desktop's machine, which must be reachable now (always, for this machine's desktops). */
  private reachable(rt: Runtime): DesktopHost {
    const machine = this.hostOf(rt);
    if (machine === null) throw new DesktopError(409, "DESKTOP_BOX_GONE", "The VM this desktop ran in is gone.");
    if (!machine.connected) throw new DesktopError(409, "DESKTOP_BOX_UNREACHABLE", BOX_UNREACHABLE);
    return machine;
  }

  /** boxes: a box's host for a new desktop, reachable now. */
  private boxHost(boxId: string): DesktopHost {
    const machine = this.options.boxes?.host(boxId) ?? null;
    if (machine === null) throw new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, "This project's VM cannot run desktops.");
    if (!machine.connected) throw new DesktopError(409, "DESKTOP_BOX_UNREACHABLE", BOX_UNREACHABLE);
    return machine;
  }

  // ---------------------------------------------------------------------------
  // boxes: VM links
  // ---------------------------------------------------------------------------

  /** A box connected, dropped its link or changed state: bring its desktops in line, one pass at a time per box. */
  private boxChanged(boxId: string): void {
    if (this.stopped) return;
    // A drop is taken in now: the link may be back before the pass below runs, and what
    // ran there meanwhile must still be checked again.
    const machine = this.options.boxes?.host(boxId) ?? null;
    if (machine && !machine.connected) {
      this.boxesDropped.add(boxId);
      for (const rt of this.desktops.values()) if (rt.record.box?.id === boxId) this.linkLost(rt);
    }
    void this.boxPasses
      .run(boxId, () => this.syncBox(boxId))
      .catch((error) => this.logger.error(`Desktops in box ${boxId}: could not follow its link`, error));
  }

  /**
   * Act on a change of the box's link: gone → its desktops stop for good;
   * down → they show the outage; up → desktops not reconciled yet (since boot)
   * are, unclaimed sessions there are reaped, and the others get their window
   * tracker back (their watches come back on their own).
   */
  private async syncBox(boxId: string): Promise<void> {
    if (this.stopped) return;
    const runtimes = [...this.desktops.values()].filter((rt) => rt.record.box?.id === boxId);
    const machine = this.options.boxes?.host(boxId) ?? null;
    const state: BoxLinkState = machine === null ? "gone" : machine.connected ? "connected" : "disconnected";
    const previous = this.boxStates.get(boxId);
    this.boxStates.set(boxId, state);
    if (machine === null) {
      if (state === previous) return;
      const reason = this.options.boxes
        ? "The VM this desktop ran in is gone."
        : "This desktop runs in a VM, and VMs are not available on this daemon.";
      for (const rt of runtimes) {
        await this.enqueue(rt, () => this.boxGone(rt, reason)).catch((error) =>
          this.logger.warn(`Desktop ${rt.record.id}: could not stop after its VM went away`, error)
        );
      }
      return;
    }
    if (state === "disconnected") {
      for (const rt of runtimes) this.linkLost(rt);
      return;
    }
    // Everything that ran there while it was out of sight is checked again (the VM may have
    // restarted), and its unclaimed sessions reaped: after every drop, however short.
    const dropped = this.boxesDropped.delete(boxId);
    let unsure = runtimes.filter((rt) => rt.awaitingBox || rt.reconcilePending).map(reconcileTarget);
    if (state === previous && !dropped && unsure.length === 0) return;
    do unsure = await this.reconcileOn(machine, unsure);
    while (unsure.length > 0);
    for (const rt of runtimes) {
      // (One the reconcile left alone: the VM could not be read.)
      if (!rt.awaitingBox && rt.linkDown) {
        await this.enqueue(rt, () => this.linkBack(rt)).catch((error) =>
          this.logger.warn(`Desktop ${rt.record.id}: could not resume after its VM reconnected`, error)
        );
      }
    }
  }

  /**
   * The VM's link dropped: the desktop keeps running there; its view and window
   * list wait for the link, and the next connect reconciles it.
   */
  private linkLost(rt: Runtime): void {
    if (rt.awaitingBox) return;
    rt.reconcilePending = true;
    if (rt.linkDown) return;
    rt.linkDown = true;
    // Its X connection went with the link; a fresh tracker comes back with it.
    this.stopTracker(rt);
    this.options.audio?.stopDesktop(rt.record.id);
    this.emitUpdated(rt);
  }

  /** The VM's link is back: the window tracker reconnects; app and host state catch up through the watches. */
  private async linkBack(rt: Runtime): Promise<void> {
    if (!this.isCurrent(rt) || !rt.linkDown) return;
    rt.linkDown = false;
    if (rt.status === "running") {
      await this.startTracker(rt);
      this.syncApps(rt);
    }
    this.emitUpdated(rt);
  }

  /** The desktop's VM is gone (destroyed, deleted with its project): it ends stopped, nothing left to reach. */
  private async boxGone(rt: Runtime, reason: string): Promise<void> {
    if (!this.isCurrent(rt)) return;
    this.letGo(rt);
    await this.voxl.detach(rt.record.id);
    const exitedAt = this.now().toISOString();
    for (const app of rt.record.apps) {
      if (app.status === "exited") continue;
      app.status = "exited";
      app.exitCode = null;
      app.exitedAt = exitedAt;
    }
    this.options.audio?.stopDesktop(rt.record.id);
    rt.status = "stopped";
    rt.error = reason;
    rt.statusDetail = undefined;
    rt.awaitingBox = false;
    rt.linkDown = false;
    rt.record.display = null;
    rt.windows = [];
    rt.activeWindowId = null;
    this.emit("windows", { desktopId: rt.record.id, windows: [], activeWindowId: null });
    void this.store.persist();
    this.emitUpdated(rt);
  }

  private summary(rt: Runtime): DesktopSummary {
    const { record } = rt;
    return {
      id: record.id,
      projectPath: record.projectPath,
      title: record.title,
      order: record.order,
      createdAt: record.createdAt,
      display: record.display,
      size: { width: record.size.width, height: record.size.height },
      renderThreads: record.renderThreads,
      status: rt.status,
      ...(rt.error ? { error: rt.error } : {}),
      ...(rt.statusDetail && rt.status === "starting" ? { statusDetail: rt.statusDetail } : {}),
      ...(record.box ? { box: { id: record.box.id, connected: this.hostOf(rt)?.connected ?? false } } : {}),
      audio: record.audio === true ? "available" : "unavailable",
      apps: record.apps.map(appSummary),
      windows: rt.windows,
      activeWindowId: rt.activeWindowId,
      control: this.automation.control(record.id),
      video: desktopRecordVideo(record),
      ...(desktopRecordVideo(record) === "voxl" ? { voxl: this.voxlSummary(rt) } : {})
    };
  }

  /** A `voxl` desktop's stream: the streams' state while it runs; `starting` with it; else unavailable. */
  private voxlSummary(rt: Runtime): DesktopVoxlStream {
    if (rt.status === "starting") return { state: "starting" };
    if (rt.status !== "running") return { state: "unavailable", reason: "The desktop is not running." };
    return this.voxl.state(rt.record.id) ?? { state: "starting" };
  }

  private emitUpdated(rt: Runtime): void {
    if (this.isCurrent(rt)) this.emit("updated", this.summary(rt));
  }

  private isCurrent(rt: Runtime): boolean {
    return this.desktops.get(rt.record.id) === rt;
  }

  private mustGet(id: string): Runtime {
    const rt = this.desktops.get(id);
    if (!rt) throw new DesktopError(404, "DESKTOP_NOT_FOUND", "No such desktop.");
    return rt;
  }

  private requireWritable(): void {
    if (this.store.readOnlyReason !== null) {
      throw new DesktopError(503, "DESKTOPS_UNAVAILABLE", `${this.store.readOnlyReason}; restart the daemon after fixing it.`);
    }
  }

  /** Run `fn` after every earlier lifecycle operation of this desktop. */
  private enqueue<T>(rt: Runtime, fn: () => Promise<T>): Promise<T> {
    const run = rt.queue.then(fn, fn);
    rt.queue = run.catch(() => undefined);
    return run;
  }

  private newId(): string {
    for (;;) {
      const id = randomBytes(6).toString("hex");
      if (!this.desktops.has(id)) return id;
    }
  }

  private newAppId(rt: Runtime): string {
    for (;;) {
      const id = randomBytes(4).toString("hex");
      if (!rt.record.apps.some((app) => app.id === id)) return id;
    }
  }
}

function newRuntime(record: DesktopRecord): Runtime {
  return {
    record,
    status: "stopped",
    tracker: null,
    windows: [],
    activeWindowId: null,
    dirWatcher: null,
    appsWatcher: null,
    killTimers: new Map(),
    pendingStops: new Map(),
    queue: Promise.resolve(),
    generation: 0,
    syncing: false,
    syncAgain: false,
    awaitingBox: false,
    linkDown: false,
    reconcilePending: false,
    progressTimer: null,
    install: new AbortController()
  };
}

function giveUpInstall(rt: Runtime): void {
  rt.install.abort();
  rt.install = new AbortController();
}

function reconcileTarget(rt: Runtime): ReconcileTarget {
  return { rt, generation: rt.generation, knownApps: new Set(rt.record.apps.map((app) => app.id)) };
}

/** Resolves once the display's window manager answers, or it takes too long, or the tracker's connection ends. */
async function windowManagerUp(tracker: DesktopWindowTracker): Promise<void> {
  const ended = new AbortController();
  let timer: NodeJS.Timeout | undefined;
  const bound = new Promise<void>((resolve) => {
    timer = setTimeout(resolve, WINDOW_MANAGER_TIMEOUT_MS);
  });
  try {
    await Promise.race([tracker.windowManager(ended.signal), bound]);
  } catch {
    // The connection ended or refused the question: the desktop runs all the same.
  } finally {
    clearTimeout(timer);
    ended.abort();
  }
}

function appSummary(app: DesktopAppRecord): DesktopAppSummary {
  return {
    id: app.id,
    desktopId: app.desktopId,
    command: app.command,
    cwd: app.cwd,
    env: { ...app.env },
    status: app.status,
    exitCode: app.exitCode,
    startedAt: app.startedAt,
    exitedAt: app.exitedAt
  };
}

function unavailable(host: DesktopHostStatus, where = "on the server"): DesktopError {
  const missing = host.tools.filter((tool) => tool.required && tool.path === null).map((tool) => tool.name);
  const message =
    missing.length > 0
      ? `Desktops need ${missing.join(", ")} ${where}.`
      : `Desktops need tmux 3.2 or newer ${where}.`;
  return new DesktopError(409, DESKTOP_UNAVAILABLE_CODE, message, host.installHint);
}

/**
 * boxes: the VM's stack lacks something its installer would see to — a required
 * tool, or an optional one (sound, the compositor, a terminal, fonts: a hint is
 * then given). The installer runs once per VM; what it cannot add stays optional.
 */
function needsInstall(host: DesktopHostStatus): boolean {
  return !host.available || host.installHint !== null;
}

function clampThreads(threads: number, parallelism: number): number {
  return Math.min(Math.max(1, Math.round(threads)), Math.max(1, parallelism));
}

/** An app group's leader carries the desktop's X authority path (app-run.sh exports the app's env file). */
function appOwner(layout: DesktopLayout): DesktopGroupOwner {
  return { environ: `XAUTHORITY=${layout.xauthority}` };
}

/** The host group's leader is desktop-host.sh, run with the desktop dir as an argument. */
function hostOwner(layout: DesktopLayout): DesktopGroupOwner {
  return { argument: layout.dir };
}

/** The integer in a small status file, or null (also when it cannot be read: a box link that dropped). */
async function readInt(machine: DesktopHost, path: string): Promise<number | null> {
  return parseIntText(await machine.readText(path).catch(() => null));
}

/** Whether a file exists; false when it cannot be told (a box link that dropped). */
function exists(machine: DesktopHost, path: string): Promise<boolean> {
  return machine.exists(path).catch(() => false);
}

/** A file's tail ("" when it cannot be read, or without a machine). */
async function tailOf(machine: DesktopHost | null, path: string, bytes: number): Promise<string> {
  return machine ? machine.readTail(path, bytes).catch(() => "") : "";
}

/** Each app's exit status found in the apps dir. `strict`: a read that fails throws instead of reading as absent. */
async function readExitFiles(machine: DesktopHost, layout: DesktopLayout, strict = false): Promise<Map<string, number | null>> {
  const exits = new Map<string, number | null>();
  for (const name of await machine.readdir(layout.appsDir)) {
    if (!name.endsWith(".exit")) continue;
    const appId = name.slice(0, -".exit".length);
    const path = appFile(layout, appId, "exit");
    exits.set(appId, strict ? parseIntText(await machine.readText(path)) : await readInt(machine, path));
  }
  return exits;
}

/** The record's project realpath (records from before `projectRealPath` stored the realpath as `projectPath`). */
function realProjectPath(record: DesktopRecord): string {
  return record.projectRealPath ?? record.projectPath;
}
