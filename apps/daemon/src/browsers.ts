import { EventEmitter } from "node:events";
import { mkdir, readFile, rename, writeFile } from "node:fs/promises";
import { createHash, randomUUID } from "node:crypto";
import { join, dirname, sep } from "node:path";
import puppeteer, { type Browser, type CDPSession, type Page } from "puppeteer-core";
import {
  type BrowserPickPayload,
  type BrowserStateMessage,
  type BrowserStatus,
  type BrowserSummary,
  type BrowserViewportMode,
  headChars
} from "@orquester/api";
import { type BrowserRecord, type BrowsersFile, parseBrowsersFile } from "@orquester/config";
import {
  FOCUS_WATCH_SCRIPT,
  PICKER_SCRIPT,
  SCREENSHOT_MAX_BYTES,
  armPickerExpression,
  clampBrowserPickPayload
} from "./browser-pick.js";
import { parseDebugPort } from "./devtools.js";

export class BrowserError extends Error {
  constructor(message: string, public statusCode = 400) {
    super(message);
  }
}

// A Chromium launch failure that a `--no-sandbox` retry can plausibly recover:
// either an explicit sandbox error, or an immediate post-connect crash (the
// setuid sandbox aborting the zygote surfaces as "Target closed" / "Protocol
// error" / "Connection closed"). The retry is bounded (one attempt) and flags
// the browser as unsandboxed, so a false match at worst costs one extra launch.
export function isRetryableSandboxFailure(error: unknown): boolean {
  const msg = error instanceof Error ? error.message : String(error);
  return /sandbox|target closed|protocol error|connection closed/i.test(msg);
}

interface BrowserSink {
  onFrame(jpeg: Buffer): void;
  onState(state: BrowserStateMessage): void;
  onPicked(payload: BrowserPickPayload): void;
  /** Remote focus moved onto/off a text-editable element (mobile keyboard hint). */
  onFocus?(editable: boolean): void;
  onEnd(): void;
}

// deviceScaleFactor 2 on BOTH modes: clients are overwhelmingly HiDPI, and a
// dsf-1 1280px frame stretched over a retina canvas reads as blurry. Frames
// are streamed at CSS×dsf (see startScreencast) — input coordinates stay in
// CSS pixels throughout, so dsf never touches the pointer math.
const VIEWPORTS: Record<BrowserViewportMode, { width: number; height: number; deviceScaleFactor: number; mobile: boolean }> = {
  desktop: { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false },
  mobile: { width: 390, height: 844, deviceScaleFactor: 2, mobile: true }
};

const MOBILE_UA =
  "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";

interface Tab {
  record: BrowserRecord;
  status: BrowserStatus;
  sandboxed: boolean;
  errorMessage?: string;
  page: Page | null;
  cdp: CDPSession | null;
  ensuring?: Promise<void>;
  sinks: Set<BrowserSink>;
  streaming: boolean;
  picking: boolean;
  /** Identifier of the armed picker's new-document script (survives in-page
   *  navigation); present only while picking, removed on disarm/pick. */
  pickScriptId?: string;
  loading: boolean;
  /** `record.url` was not loaded because it cannot be reached; `errorMessage` says why. */
  refused: boolean;
  /** While starting: the launch's latest step (a VM installing Chromium). */
  progress?: string;
}

/**
 * A project's running Chromium: launched on the host here, or in the
 * project's box by a {@link RemoteChromeLauncher} (`boxes/remote/browser`).
 */
export interface BrowserChrome {
  browser: Browser;
  sandboxed: boolean;
  /** HOST loopback remote-debugging port (DevTools frontend + CDP WS proxy);
   *  for a box Chromium, the port of the forward to it. */
  debugPort: number;
  /**
   * Whether the DevTools frontend files and CDP socket on `debugPort` may be
   * proxied onto the daemon's origin. Only a host Chromium's: the frontend runs
   * same-origin with the app (and its credential), so it must never come from
   * a box, which controls what its Chromium serves.
   */
  trustedDevtools: boolean;
  /** End the Chromium and everything that reaches it. Idempotent; never rejects. */
  close(): Promise<void>;
  /** Why the browser disconnected when that was not a crash (a dropped VM
   *  link), shown on its tabs; null when it reads as a crash. */
  lostReason?(): string | null;
}

/** Why a VM tab has no DevTools (`BrowserChrome.trustedDevtools`). */
export const VM_DEVTOOLS_REFUSED =
  "DevTools is not available for a browser that runs in the VM: its frontend would come from the VM.";

/** Starts a project's Chromium somewhere other than the host (its box). */
export interface RemoteChromeLauncher {
  /** `signal` aborts when the project's last tab closes mid-launch: reject promptly, leave nothing running. */
  launch(options: { onProgress(line: string): void; signal: AbortSignal }): Promise<BrowserChrome>;
}

/** The launcher of a project whose Chromium does not run on the host; null = host. */
export type RemoteChromeResolver = (projectPath: string) => RemoteChromeLauncher | null;

/**
 * Told a project and the URL one of its tabs is about to load: resolves to the address to load for
 * it (mostly the same) once that can be reached. A rejection is shown on the tab, which loads nothing.
 */
export type BrowserBeforeLoad = (projectPath: string, url: string) => Promise<string>;

export class BrowserManager {
  readonly lifecycle = new EventEmitter();
  private readonly tabs = new Map<string, Tab>();
  private readonly chromes = new Map<string, Promise<BrowserChrome>>();
  /** In-flight per-project Chromium teardowns; launch() waits on these so a
   *  relaunch can't race the dying process for the profile dir. */
  private readonly closingChromes = new Map<string, Promise<void>>();
  /** Per-project abort of an in-flight launch (honoured by remote launchers). */
  private readonly launchAborts = new Map<string, AbortController>();
  // Serialize on-disk writes: concurrent persist() calls (framenavigated + load
  // fire close together) would otherwise race the same tmp file and corrupt it.
  private persistChain: Promise<void> = Promise.resolve();
  /** What of the index this build cannot use (records, top-level keys), written back verbatim. */
  private kept: Pick<BrowsersFile, "rejected" | "extra"> = { rejected: [], extra: {} };
  /** False when the index may hold tabs and could not be read or moved aside: this run's tabs are not saved over it. */
  private indexWritable = true;
  private remoteChrome: RemoteChromeResolver | null;
  private beforeLoad: BrowserBeforeLoad | null = null;

  constructor(
    private readonly opts: {
      indexFile: string;
      profilesDir: string;
      resolveChromium: () => string | undefined;
      /** boxes: projects whose Chromium runs in their box (else the host's). */
      remoteChrome?: RemoteChromeResolver;
    }
  ) {
    this.remoteChrome = opts.remoteChrome ?? null;
  }

  /** boxes: set by the box wiring, which is built after the manager. */
  setRemoteChrome(resolver: RemoteChromeResolver | null): void {
    this.remoteChrome = resolver;
  }

  /** boxes: set by the box wiring; what a page needs to be reachable (a dev server's forward) before it loads. */
  setBeforeLoad(beforeLoad: BrowserBeforeLoad | null): void {
    this.beforeLoad = beforeLoad;
  }

  /**
   * Read the tab index. Never throws: a missing file is the first run, a record this build cannot
   * read stays in the file, a file that does not parse is moved aside, and one that cannot be read
   * or moved is left alone (this run's tabs are then not saved).
   */
  async load(): Promise<void> {
    let text: string;
    try {
      text = await readFile(this.opts.indexFile, "utf8");
    } catch (error) {
      const code = (error as NodeJS.ErrnoException)?.code;
      if (code === "ENOENT") return;
      this.indexWritable = false;
      console.warn(`browsers.json could not be read (${code}); browser tabs are not saved until the next start.`);
      return;
    }
    let file: BrowsersFile;
    try {
      file = parseBrowsersFile(JSON.parse(text));
    } catch {
      await this.quarantine();
      return;
    }
    this.kept = { rejected: file.rejected, extra: file.extra };
    if (file.rejected.length > 0) {
      console.warn(`browsers.json: ${file.rejected.length} tab(s) this build cannot read are not listed; they stay in the file untouched.`);
    }
    for (const record of file.browsers) {
      this.tabs.set(record.id, {
        record, status: "stopped", sandboxed: true, page: null, cdp: null,
        sinks: new Set(), streaming: false, picking: false, loading: false, refused: false
      });
    }
  }

  private async quarantine(): Promise<void> {
    const aside = `${this.opts.indexFile}.corrupt-${new Date().toISOString().replace(/[:.]/g, "-")}`;
    try {
      await rename(this.opts.indexFile, aside);
      console.warn(`browsers.json did not parse; it was moved to ${aside}, and the browser tabs start empty.`);
    } catch {
      this.indexWritable = false;
      console.warn("browsers.json did not parse and could not be moved aside; browser tabs are not saved until the next start.");
    }
  }

  list(projectPath?: string): BrowserSummary[] {
    return [...this.tabs.values()]
      .filter((t) => !projectPath || t.record.projectPath === projectPath)
      .sort((a, b) => a.record.order - b.record.order || a.record.createdAt.localeCompare(b.record.createdAt))
      .map((t) => this.summary(t));
  }

  get(id: string): BrowserSummary | undefined {
    const tab = this.tabs.get(id);
    return tab ? this.summary(tab) : undefined;
  }

  async create(projectPath: string, url = "about:blank"): Promise<BrowserSummary> {
    // A project whose Chromium runs in its box needs none on the host.
    if (!this.remoteChrome?.(projectPath) && !this.opts.resolveChromium()) {
      throw new BrowserError("No chromium/chrome binary found on the daemon host", 409);
    }
    const orders = this.list(projectPath).map((b) => b.order);
    const record: BrowserRecord = {
      id: randomUUID(), projectPath, url, title: "",
      viewportMode: "desktop", order: (orders.length ? Math.max(...orders) : 0) + 1,
      createdAt: new Date().toISOString()
    };
    const tab: Tab = {
      record, status: "stopped", sandboxed: true, page: null, cdp: null,
      sinks: new Set(), streaming: false, picking: false, loading: false, refused: false
    };
    this.tabs.set(record.id, tab);
    await this.persist();
    this.lifecycle.emit("created", this.summary(tab));
    return this.summary(tab);
  }

  async close(id: string): Promise<void> {
    const tab = this.tabs.get(id);
    if (!tab) return;
    this.tabs.delete(id);
    for (const sink of tab.sinks) sink.onEnd();
    tab.sinks.clear();
    await tab.page?.close().catch(() => undefined);
    // Last tab of the project → kill its Chromium (the "no open browser tab →
    // no Chromium running" rule).
    const project = tab.record.projectPath;
    if (![...this.tabs.values()].some((t) => t.record.projectPath === project)) {
      const pending = this.chromes.get(project);
      this.chromes.delete(project);
      // A launch still under way (a VM installing Chromium) is cancelled rather
      // than waited out; it tears down whatever it started before it rejects.
      this.launchAborts.get(project)?.abort();
      if (pending) {
        // Await the process exit (browser.close() resolves on exit) so the
        // profile's SingletonLock is released, and publish the teardown so a
        // same-project relaunch queues behind it instead of racing the dying
        // Chromium for the deterministic userDataDir.
        const closing = pending
          .catch(() => null)
          .then((chrome) => chrome?.close())
          .then(() => undefined);
        this.closingChromes.set(project, closing);
        try {
          await closing;
        } finally {
          if (this.closingChromes.get(project) === closing) this.closingChromes.delete(project);
        }
      }
    }
    await this.persist();
    this.lifecycle.emit("closed", { id });
  }

  /**
   * Close every tab of a deleted tree: a project at one of `paths`, or any
   * project below one. Pass every spelling the caller has (the raw join the
   * client sent and the realpath) — tabs store the client's spelling.
   */
  async closeForProject(...paths: string[]): Promise<void> {
    const inside = (projectPath: string): boolean =>
      paths.some((path) => projectPath === path || projectPath.startsWith(path.endsWith(sep) ? path : `${path}${sep}`));
    for (const tab of [...this.tabs.values()]) {
      if (inside(tab.record.projectPath)) await this.close(tab.record.id);
    }
  }

  async subscribe(id: string, sink: BrowserSink): Promise<() => void> {
    const tab = this.mustGet(id);
    tab.sinks.add(sink);
    try {
      await this.ensurePage(tab);
      await this.startScreencast(tab);
      sink.onState(this.state(tab));
      // Prime the canvas immediately — screencast only emits on change. Best
      // effort: a page still committing its first navigation (fired, not
      // awaited, by createPage; long enough to hit over a VM link) answers
      // "Not attached to an active page", and the screencast frames follow.
      const shot = await tab.cdp!.send("Page.captureScreenshot", { format: "jpeg", quality: 60 }).catch(() => null);
      if (shot) sink.onFrame(Buffer.from(shot.data, "base64"));
    } catch (error) {
      // A tab closed meanwhile has told its sinks the end.
      if (this.has(tab)) {
        tab.status = "error";
        tab.progress = undefined;
        tab.errorMessage = error instanceof Error ? headChars(error.message, 500) : String(error);
        this.emitUpdated(tab);
        sink.onState(this.state(tab));
      }
    }
    return () => {
      tab.sinks.delete(sink);
      if (tab.sinks.size === 0) void this.stopScreencast(tab);
    };
  }

  async navigate(id: string, action: "goto" | "back" | "forward" | "reload", url?: string): Promise<void> {
    const tab = this.mustGet(id);
    const opened = !tab.page || tab.page.isClosed();
    await this.ensurePage(tab);
    // A page made here has none yet, though the tab can have viewers (a Relaunch).
    if (tab.sinks.size > 0) await this.startScreencast(tab);
    const page = tab.page!;
    try {
      if (action === "goto" && url) {
        // "localhost:5173" is a host and a port, not a scheme.
        const target = /^[a-z][a-z0-9+.-]*:(?!\d{1,5}(?:[/?#]|$))/i.test(url) ? url : `http://${url}`;
        const address = await this.reach(tab, target);
        if (address !== null) await page.goto(address, { waitUntil: "domcontentloaded", timeout: 30_000 });
      } else if (action === "back" && tab.refused) {
        this.recover(tab); // the page behind the refused address
      } else if (action === "back" || action === "forward") {
        this.recover(tab);
        if (action === "back") await page.goBack({ waitUntil: "domcontentloaded", timeout: 30_000 });
        else await page.goForward({ waitUntil: "domcontentloaded", timeout: 30_000 });
      } else if (action === "reload" && !opened) {
        // (A page made just now is already loading the tab's address.)
        const { refused, record: { url: shown } } = tab;
        const address = await this.reach(tab, shown);
        if (address !== null && (refused || address !== shown)) await page.goto(address, { waitUntil: "domcontentloaded", timeout: 30_000 });
        else if (address !== null) await page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 });
      }
    } catch {
      /* navigation errors render Chromium's own error page — streamed like anything */
    }
    await this.syncRecord(tab);
  }

  /**
   * Load `url` again in the tab that still has it as its address and could not load it; anything
   * else is left alone. For an address that can be reached only since then.
   */
  async retryFailedLoad(id: string, url: string): Promise<void> {
    const tab = await this.tabAt(id, url);
    if (tab && (tab.refused || tab.page!.url().startsWith("chrome-error:"))) await this.navigate(id, "goto", url);
  }

  /**
   * Load what {@link beforeLoad} finds for `url` in the tab that shows, or failed to load, what
   * answered at `url` itself (a link loads its address as it is). A tab refused that address stays so.
   */
  async replaceLoad(id: string, url: string): Promise<void> {
    const tab = await this.tabAt(id, url);
    const shown = tab?.page?.url();
    if (tab && !tab.refused && (shown === url || shown?.startsWith("chrome-error:"))) await this.navigate(id, "goto", url);
  }

  /** The tab with a page whose address is `url`. */
  private async tabAt(id: string, url: string): Promise<Tab | null> {
    // A page being made may have asked for the address before it could be reached.
    await this.tabs.get(id)?.ensuring?.catch(() => undefined);
    const tab = this.tabs.get(id);
    return tab?.page && tab.record.url === url ? tab : null;
  }

  async setViewport(id: string, mode: BrowserViewportMode): Promise<void> {
    const tab = this.mustGet(id);
    tab.record.viewportMode = mode;
    if (tab.cdp) {
      await this.applyViewport(tab);
      // Restart the screencast so maxWidth/maxHeight track the new viewport;
      // otherwise a mobile→desktop toggle keeps the 390px cap and Chromium
      // downscales the 1280-wide render into a blurry frame.
      if (tab.streaming) {
        await this.stopScreencast(tab);
        await this.startScreencast(tab);
      }
    }
    await this.persist();
    this.emitUpdated(tab);
    this.pushState(tab);
  }

  async setPick(id: string, on: boolean): Promise<void> {
    const tab = this.mustGet(id);
    await this.ensurePage(tab);
    tab.picking = on;
    if (on) {
      // Keep the picker armed across in-page navigations: install it as a
      // new-document script too (removed again on disarm or after a pick).
      if (!tab.pickScriptId) {
        const installed = await tab.page!.evaluateOnNewDocument(
          `${PICKER_SCRIPT}\n;${armPickerExpression(true)};`
        );
        tab.pickScriptId = installed.identifier;
      }
      await tab.cdp!.send("Runtime.evaluate", { expression: PICKER_SCRIPT });
      await tab.cdp!.send("Runtime.evaluate", { expression: armPickerExpression(true) });
    } else {
      await this.removePickScript(tab);
      await tab.cdp!.send("Runtime.evaluate", { expression: armPickerExpression(false) });
    }
  }

  /** Best-effort removal of the armed picker's new-document script. */
  private async removePickScript(tab: Tab): Promise<void> {
    const identifier = tab.pickScriptId;
    if (!identifier) return;
    tab.pickScriptId = undefined;
    await tab.page?.removeScriptToEvaluateOnNewDocument(identifier).catch(() => undefined);
  }

  dispatchPointer(id: string, kind: "move" | "down" | "up", x: number, y: number,
    button: "none" | "left" | "middle" | "right", modifiers: number, clickCount: number): void {
    const cdp = this.tabs.get(id)?.cdp;
    if (!cdp) return;
    const type = kind === "move" ? "mouseMoved" : kind === "down" ? "mousePressed" : "mouseReleased";
    void cdp.send("Input.dispatchMouseEvent", { type, x, y, button, modifiers, clickCount }).catch(() => undefined);
  }

  dispatchWheel(id: string, x: number, y: number, dx: number, dy: number): void {
    const cdp = this.tabs.get(id)?.cdp;
    if (!cdp) return;
    void cdp.send("Input.dispatchMouseEvent", {
      type: "mouseWheel", x, y, button: "none", deltaX: dx, deltaY: dy
    }).catch(() => undefined);
  }

  dispatchKey(id: string, kind: "down" | "up" | "char", key: string, code: string,
    text: string | undefined, modifiers: number, keyCode?: number): void {
    const cdp = this.tabs.get(id)?.cdp;
    if (!cdp) return;
    const type = kind === "down" ? "keyDown" : kind === "up" ? "keyUp" : "char";
    // windowsVirtualKeyCode is what makes Chromium act on non-printable keys
    // (Backspace/Delete/arrows/Tab/Enter). Without it, keyDown of an editing
    // key is silently inert inside inputs — the classic CDP keyboard gotcha.
    void cdp.send("Input.dispatchKeyEvent", {
      type, key, code, text, modifiers,
      ...(keyCode ? { windowsVirtualKeyCode: keyCode, nativeVirtualKeyCode: keyCode } : {})
    }).catch(() => undefined);
  }

  insertText(id: string, text: string): void {
    const cdp = this.tabs.get(id)?.cdp;
    if (!cdp || typeof text !== "string" || text.length === 0) return;
    // Viewer-clipboard paste. Cap defensively — Input.insertText is synchronous
    // in the renderer and a multi-MB paste would stall it.
    void cdp.send("Input.insertText", { text: headChars(text, 262_144) }).catch(() => undefined);
  }

  dispatchTouch(id: string, kind: "start" | "move" | "end" | "cancel", points: Array<{ x: number; y: number }>): void {
    const cdp = this.tabs.get(id)?.cdp;
    if (!cdp) return;
    const type = kind === "start" ? "touchStart" : kind === "move" ? "touchMove" : kind === "cancel" ? "touchCancel" : "touchEnd";
    void cdp.send("Input.dispatchTouchEvent", {
      type, touchPoints: kind === "end" || kind === "cancel" ? [] : points.map((p) => ({ x: p.x, y: p.y }))
    }).catch(() => undefined);
  }

  /** Loopback debug port of the tab's (already running) Chromium — for the
   *  DevTools asset proxy. Deliberately does NOT launch anything: assets are
   *  only fetched once the iframe renders (after the tab is up), and the asset
   *  route is unauthenticated — a request without credentials must never be
   *  able to start a Chromium process. */
  async devtoolsPort(id: string): Promise<number> {
    const tab = this.mustGet(id);
    this.refuseUntrustedDevtools(tab);
    const pending = this.chromes.get(tab.record.projectPath);
    if (!pending) throw new BrowserError("Browser tab is not running", 409);
    const chrome = await pending;
    if (!chrome.trustedDevtools) throw new BrowserError(VM_DEVTOOLS_REFUSED, 409);
    return chrome.debugPort;
  }

  /** boxes: a tab whose Chromium runs in a VM gets no DevTools on the daemon's origin. */
  private refuseUntrustedDevtools(tab: Tab): void {
    if (this.remoteChrome?.(tab.record.projectPath)) throw new BrowserError(VM_DEVTOOLS_REFUSED, 409);
  }

  /** Resolve the CDP endpoint the DevTools frontend attaches to. Routed by our
   *  stable tab id and resolved at WS-upgrade time so the iframe URL survives
   *  tab relaunches (Chrome's target id changes; ours doesn't). Rejects unless
   *  the tab is already running — an authenticated WS must not spawn Chromium
   *  (matches devtoolsPort; the DevTools toggle is only offered on a
   *  running tab, and the asset route would 409 first regardless). */
  async devtoolsEndpoint(id: string): Promise<{ port: number; targetId: string }> {
    const tab = this.mustGet(id);
    this.refuseUntrustedDevtools(tab);
    const cdp = tab.cdp;
    if (!cdp || tab.status !== "running") throw new BrowserError("Browser tab is not running", 409);
    // Target.getTargetInfo with no targetId returns the session's own target.
    const info = await cdp.send("Target.getTargetInfo");
    const chrome = await this.chromeFor(tab.record.projectPath);
    if (!chrome.trustedDevtools) throw new BrowserError(VM_DEVTOOLS_REFUSED, 409);
    return { port: chrome.debugPort, targetId: info.targetInfo.targetId };
  }

  async shutdown(): Promise<void> {
    for (const tab of this.tabs.values()) {
      for (const sink of tab.sinks) sink.onEnd();
      tab.sinks.clear();
    }
    for (const controller of this.launchAborts.values()) controller.abort();
    for (const pending of this.chromes.values()) {
      void (await pending.catch(() => null))?.close();
    }
    this.chromes.clear();
  }

  // ── internals ──────────────────────────────────────────────────────────────

  /**
   * The address a running tab loads for `url` once {@link beforeLoad} says it can be reached; null
   * when it cannot: the tab then keeps `url`, in error, with its page behind it.
   */
  private async reach(tab: Tab, url: string): Promise<string | null> {
    try {
      const address = this.beforeLoad ? await this.beforeLoad(tab.record.projectPath, url) : url;
      this.recover(tab);
      return address;
    } catch (error) {
      if (!tab.page) return null; // crashed meanwhile, and says so
      this.refuse(tab, error);
      tab.record.url = url;
      tab.record.title = "";
      await this.persist();
      this.emitUpdated(tab);
      return null;
    }
  }

  private refuse(tab: Tab, error: unknown): void {
    tab.refused = true;
    tab.status = "error";
    tab.errorMessage = error instanceof Error ? headChars(error.message, 500) : String(error);
  }

  /** A refused tab shows its page again. */
  private recover(tab: Tab): void {
    if (!tab.refused || !tab.page) return;
    tab.refused = false;
    tab.status = "running";
    tab.errorMessage = undefined;
    this.emitUpdated(tab);
  }

  private mustGet(id: string): Tab {
    const tab = this.tabs.get(id);
    if (!tab) throw new BrowserError("Unknown browser tab", 404);
    return tab;
  }

  /** `tab` was not closed. */
  private has(tab: Tab): boolean {
    return this.tabs.get(tab.record.id) === tab;
  }

  private summary(tab: Tab): BrowserSummary {
    return {
      ...tab.record,
      status: tab.status,
      sandboxed: tab.sandboxed,
      ...(tab.errorMessage ? { errorMessage: tab.errorMessage } : {}),
      runsIn: this.remoteChrome?.(tab.record.projectPath) ? "box" : "host",
      ...(tab.status === "starting" && tab.progress ? { progress: tab.progress } : {})
    };
  }

  private state(tab: Tab): BrowserStateMessage {
    return {
      t: "state", id: tab.record.id, url: tab.record.url, title: tab.record.title,
      loading: tab.loading, canGoBack: false, canGoForward: false,
      viewportMode: tab.record.viewportMode, status: tab.status, sandboxed: tab.sandboxed
    };
  }

  private pushState(tab: Tab): void {
    const state = this.state(tab);
    for (const sink of tab.sinks) sink.onState(state);
  }

  /** Not for a closed tab: clients would add it again. */
  private emitUpdated(tab: Tab): void {
    if (!this.has(tab)) return;
    this.lifecycle.emit("updated", this.summary(tab));
  }

  private chromeFor(projectPath: string): Promise<BrowserChrome> {
    let pending = this.chromes.get(projectPath);
    if (!pending) {
      const abort = new AbortController();
      const launched = this.launch(projectPath, abort.signal);
      pending = launched;
      this.chromes.set(projectPath, launched);
      this.launchAborts.set(projectPath, abort);
      const settled = (): void => {
        if (this.launchAborts.get(projectPath) === abort) this.launchAborts.delete(projectPath);
      };
      launched.then(settled, settled);
      // Only this launch's own entry: a relaunch may already have replaced it.
      launched.catch(() => {
        if (this.chromes.get(projectPath) === launched) this.chromes.delete(projectPath);
      });
      // Evict a browser that dies at runtime (renderer OOM taking Chromium down,
      // host kill, etc.) so the next subscribe/navigate relaunches instead of
      // reusing a dead Promise<BrowserChrome> forever. Capture `launched` so a newer
      // entry (from a relaunch) isn't clobbered by a stale disconnect.
      launched.then((chrome) => {
        chrome.browser.once("disconnected", () => {
          if (this.chromes.get(projectPath) === launched) this.chromes.delete(projectPath);
          this.dropPages(projectPath, chrome);
        });
      }).catch(() => undefined);
    }
    return pending;
  }

  /**
   * The tabs whose pages lived in a browser that went away: no page any more,
   * so the next subscribe or Relaunch makes one in a fresh Chromium. A crash
   * reads "crashed"; a lost VM link says so.
   */
  private dropPages(projectPath: string, chrome: BrowserChrome): void {
    const lost = chrome.lostReason?.() ?? null;
    for (const tab of this.tabs.values()) {
      if (tab.record.projectPath !== projectPath || !tab.page || tab.page.browser() !== chrome.browser) continue;
      tab.page = null; tab.cdp = null; tab.streaming = false;
      tab.status = lost ? "error" : "crashed";
      tab.errorMessage = lost ?? undefined;
      this.emitUpdated(tab);
      this.pushState(tab);
    }
  }

  /** A tab's launch failed: say why, and leave no half-made page behind. */
  private failTab(tab: Tab, error: unknown): void {
    const page = tab.page;
    tab.page = null; tab.cdp = null; tab.streaming = false;
    void page?.close().catch(() => undefined);
    tab.status = "error";
    tab.progress = undefined;
    tab.errorMessage = error instanceof Error ? headChars(error.message, 500) : String(error);
    this.emitUpdated(tab);
    this.pushState(tab);
  }

  private async launch(projectPath: string, signal: AbortSignal): Promise<BrowserChrome> {
    await this.closingChromes.get(projectPath);
    const remote = this.remoteChrome?.(projectPath);
    if (remote) {
      return remote.launch({
        signal,
        onProgress: (line) => {
          for (const tab of this.tabs.values()) {
            if (tab.record.projectPath !== projectPath || tab.status !== "starting" || tab.progress === line) continue;
            tab.progress = line;
            this.emitUpdated(tab);
          }
        }
      });
    }
    const executablePath = this.opts.resolveChromium();
    if (!executablePath) throw new BrowserError("No chromium/chrome binary found on the daemon host", 409);
    const hash = createHash("sha256").update(projectPath).digest("hex").slice(0, 16);
    const userDataDir = join(this.opts.profilesDir, hash);
    await mkdir(userDataDir, { recursive: true, mode: 0o700 });
    // No `pipe: true`: puppeteer then launches with --remote-debugging-port=0
    // (kernel-assigned, bound to 127.0.0.1), which the embedded-DevTools proxy
    // needs — CDP over the stdio pipe exposes no endpoint DevTools can attach
    // to. Deliberately NOT passing --remote-allow-origins: the daemon's proxy
    // sends no Origin header (so Chrome's CDP origin check passes without an
    // allowlist); Chrome only checks when an Origin IS present, so a page
    // probing loopback with an Origin stays rejected. Keep the default.
    const base = {
      executablePath, userDataDir, headless: true as const,
      defaultViewport: null,
      args: [
        "--headless=new", "--no-first-run", "--no-default-browser-check",
        "--disable-dev-shm-usage", "--mute-audio"
      ]
    };
    try {
      return await this.launchWith(base, true);
    } catch (error) {
      // An unavailable sandbox (no userns / setuid helper) is the one retryable failure: retry
      // without it and FLAG it, never silently. tryLaunch() makes a late zygote crash throw here too.
      if (!isRetryableSandboxFailure(error)) throw error;
      return await this.launchWith({ ...base, args: [...base.args, "--no-sandbox"] }, false);
    }
  }

  private async launchWith(options: Parameters<typeof puppeteer.launch>[0], sandboxed: boolean): Promise<BrowserChrome> {
    const browser = await this.tryLaunch(options);
    const debugPort = parseDebugPort(browser.wsEndpoint());
    if (debugPort === null) {
      await browser.close().catch(() => undefined);
      throw new BrowserError("Chromium did not expose a debugging endpoint", 500);
    }
    return { browser, sandboxed, debugPort, trustedDevtools: true, close: () => browser.close().catch(() => undefined) };
  }

  // Launch Chromium and force a renderer target to start, so a present-but-broken
  // sandbox (which lets the browser connect, then aborts the zygote) fails
  // here instead of silently later in ensurePage(). On failure the browser is
  // torn down so no orphan process leaks before the caller's retry.
  private async tryLaunch(options: Parameters<typeof puppeteer.launch>[0]): Promise<Browser> {
    const browser = await puppeteer.launch(options);
    try {
      const probe = await browser.newPage();
      await probe.close();
      return browser;
    } catch (error) {
      await browser.close().catch(() => undefined);
      throw error;
    }
  }

  private ensurePage(tab: Tab): Promise<void> {
    if (tab.page && !tab.page.isClosed()) return Promise.resolve();
    // Memoize in-flight creation so two concurrent subscribe/navigate/pick
    // callers can't each pass the null-page guard and create two CDP pages
    // (orphaning one page + doubling every screencast frame).
    if (!tab.ensuring) {
      tab.ensuring = this.createPage(tab)
        .catch((error: unknown) => {
          // Not left "starting": every caller (subscribe, navigate's Relaunch,
          // pick) sees the failure on the tab.
          if (this.has(tab)) this.failTab(tab, error);
          throw error;
        })
        .finally(() => { tab.ensuring = undefined; });
    }
    return tab.ensuring;
  }

  private async createPage(tab: Tab): Promise<void> {
    tab.status = "starting";
    this.emitUpdated(tab);
    const chrome = await this.chromeFor(tab.record.projectPath);
    tab.sandboxed = chrome.sandboxed;
    let address = tab.record.url;
    let unreachable: { error: unknown } | null = null;
    try {
      if (this.beforeLoad) address = await this.beforeLoad(tab.record.projectPath, address);
    } catch (error) {
      unreachable = { error };
    }
    const page = await chrome.browser.newPage();
    if (!this.has(tab)) {
      await page.close().catch(() => undefined);
      throw new BrowserError("Unknown browser tab", 404);
    }
    tab.page = page;
    tab.cdp = await page.createCDPSession();
    tab.streaming = false;
    tab.pickScriptId = undefined; // stale identifier from a previous page, if any
    await this.applyViewport(tab);
    await tab.cdp.send("Runtime.enable");
    await tab.cdp.send("Runtime.addBinding", { name: "__orquesterPick" });
    await tab.cdp.send("Runtime.addBinding", { name: "__orquesterFocus" });
    tab.cdp.on("Runtime.bindingCalled", (event) => {
      if (event.name === "__orquesterPick") void this.onPickReport(tab, event.payload);
      else if (event.name === "__orquesterFocus") {
        const editable = event.payload === "1"; // hostile payload: compared only
        for (const sink of tab.sinks) sink.onFocus?.(editable);
      }
    });
    // Focus watcher lives for the page's whole life (unlike the picker, which
    // installs/removes per arm).
    await page.evaluateOnNewDocument(FOCUS_WATCH_SCRIPT);
    await tab.cdp.send("Runtime.evaluate", { expression: FOCUS_WATCH_SCRIPT }).catch(() => undefined);
    page.on("framenavigated", (frame) => {
      if (frame === page.mainFrame()) void this.syncRecord(tab).catch(() => undefined);
    });
    page.on("load", () => { tab.loading = false; void this.syncRecord(tab).catch(() => undefined); });
    page.on("close", () => {
      if (!this.has(tab)) return; // our own close()
      if (tab.page !== page) return; // already dropped with its browser
      tab.page = null; tab.cdp = null; tab.streaming = false;
      tab.status = "crashed";
      this.emitUpdated(tab);
      this.pushState(tab);
    });
    tab.status = "running";
    tab.errorMessage = undefined;
    tab.progress = undefined;
    tab.refused = false;
    if (unreachable) {
      this.refuse(tab, unreachable.error);
    } else if (address && address !== "about:blank") {
      tab.loading = true;
      void page.goto(address, { waitUntil: "domcontentloaded", timeout: 30_000 })
        .catch(() => undefined)
        .finally(() => { tab.loading = false; void this.syncRecord(tab).catch(() => undefined); });
    }
    this.emitUpdated(tab);
  }

  private async applyViewport(tab: Tab): Promise<void> {
    const vp = VIEWPORTS[tab.record.viewportMode];
    await tab.cdp!.send("Emulation.setDeviceMetricsOverride", vp);
    await tab.cdp!.send("Emulation.setTouchEmulationEnabled", { enabled: vp.mobile });
    await tab.cdp!.send("Emulation.setUserAgentOverride", vp.mobile ? { userAgent: MOBILE_UA } : { userAgent: "" });
  }

  private async startScreencast(tab: Tab): Promise<void> {
    if (tab.streaming || !tab.cdp) return;
    tab.streaming = true;
    const vp = VIEWPORTS[tab.record.viewportMode];
    tab.cdp.on("Page.screencastFrame", (frame) => {
      // ALWAYS ack (CDP stalls otherwise); per-socket send-skips happen in the
      // ws handler via bufferedAmount, not here.
      void tab.cdp?.send("Page.screencastFrameAck", { sessionId: frame.sessionId }).catch(() => undefined);
      const jpeg = Buffer.from(frame.data, "base64");
      for (const sink of tab.sinks) sink.onFrame(jpeg);
    });
    // Cap at CSS×dsf so the full rendered resolution reaches the client (the
    // old CSS-px cap silently downscaled dsf-2 mobile frames to 390px wide).
    await tab.cdp.send("Page.startScreencast", {
      format: "jpeg",
      quality: 70,
      maxWidth: vp.width * vp.deviceScaleFactor,
      maxHeight: vp.height * vp.deviceScaleFactor,
      everyNthFrame: 1
    });
  }

  private async stopScreencast(tab: Tab): Promise<void> {
    const cdp = tab.cdp;
    if (!tab.streaming || !cdp) return;
    tab.streaming = false;
    // Before the wait: a screencast started meanwhile has its own listener.
    cdp.removeAllListeners("Page.screencastFrame");
    await cdp.send("Page.stopScreencast").catch(() => undefined);
  }

  private async onPickReport(tab: Tab, raw: string): Promise<void> {
    // Ignore unsolicited/forged binding calls: a hostile page can invoke
    // window.__orquesterPick(...) at any time, but only an armed pick is real.
    if (!tab.picking) return;
    // A hostile page can call window.__orquesterPick(<huge string>) directly,
    // bypassing the budgeted in-page picker script; reject oversized payloads
    // before buffering/parsing them. A legitimate payload is a few KB.
    if (typeof raw !== "string" || raw.length > 256 * 1024) {
      tab.picking = false;
      void this.removePickScript(tab);
      return;
    }
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw);
    } catch {
      return;
    }
    const payload = clampBrowserPickPayload(parsed);
    if (!payload) return;
    payload.page.viewportMode = tab.record.viewportMode;
    tab.picking = false;
    void this.removePickScript(tab);
    try {
      const r = payload.target.rectViewport;
      if (r.width > 0 && r.height > 0 && tab.cdp) {
        // Clamp the clip to the emulated viewport so a fabricated 1e9-px rect
        // can't drive captureScreenshot into a renderer OOM.
        const vp = VIEWPORTS[tab.record.viewportMode];
        const x = Math.min(Math.max(0, r.x - 8), vp.width);
        const y = Math.min(Math.max(0, r.y - 8), vp.height);
        const width = Math.min(r.width + 16, vp.width - x);
        const height = Math.min(r.height + 16, vp.height - y);
        if (width > 0 && height > 0) {
          const shot = await tab.cdp.send("Page.captureScreenshot", {
            format: "png",
            clip: { x, y, width, height, scale: 1 }
          });
          if (Buffer.byteLength(shot.data, "base64") <= SCREENSHOT_MAX_BYTES) {
            payload.screenshotBase64 = shot.data;
          }
        }
      }
    } catch {
      /* screenshot is best-effort; the payload ships without it */
    }
    for (const sink of tab.sinks) sink.onPicked(payload);
  }

  private async syncRecord(tab: Tab): Promise<void> {
    const page = tab.page;
    if (!page || page.isClosed()) return;
    const shown = await page.title().catch(() => tab.record.title);
    const history = await tab.cdp?.send("Page.getNavigationHistory").catch(() => null);
    // A refused address is not the page's, which is still the one before it.
    const title = tab.refused ? tab.record.title : shown;
    // No history: the page is between documents, and the one that commits is recorded.
    let url = history && !tab.refused ? page.url() : tab.record.url;
    // A page that could not load keeps its address in the history, not in its URL.
    if (url.startsWith("chrome-error:")) url = history?.entries[history.currentIndex]?.url ?? url;
    if (url !== tab.record.url || title !== tab.record.title) {
      tab.record.url = url;
      tab.record.title = title;
      await this.persist();
      this.emitUpdated(tab);
    }
    const state = this.state(tab);
    if (history) {
      state.canGoBack = history.currentIndex > 0 || (tab.refused && page.url() !== "about:blank");
      state.canGoForward = history.currentIndex < history.entries.length - 1;
    }
    for (const sink of tab.sinks) sink.onState(state);
  }

  private persist(): Promise<void> {
    // Chain every write so only one is in flight; a unique tmp name per write
    // means even a bug in the chain can't make two writers share a tmp file.
    const next = this.persistChain.then(() => this.writeIndex());
    this.persistChain = next.catch(() => undefined);
    return next;
  }

  private async writeIndex(): Promise<void> {
    if (!this.indexWritable) return;
    const file = {
      version: 1 as const,
      browsers: [...[...this.tabs.values()].map((t) => t.record), ...this.kept.rejected],
      ...this.kept.extra
    };
    const tmp = `${this.opts.indexFile}.${randomUUID()}.tmp`;
    await mkdir(dirname(this.opts.indexFile), { recursive: true });
    await writeFile(tmp, JSON.stringify(file, null, 2), "utf8");
    await rename(tmp, this.opts.indexFile);
  }
}
