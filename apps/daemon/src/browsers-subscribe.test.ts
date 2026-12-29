import { test } from "node:test";
import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type { Browser } from "puppeteer-core";
import type { BrowserStateMessage } from "@orquester/api";
import { BrowserManager, type BrowserChrome } from "./browsers.ts";

// subscribe() primes the canvas with one screenshot. A page still committing
// its first navigation (a VM link makes that window long) refuses it with
// "Not attached to an active page"; the tab is running and its screencast
// frames follow, so that must not put the tab in error.

/**
 * A Chromium whose pages answer every CDP call but `Page.captureScreenshot`, which `screenshot` decides;
 * `answers` decides others. `session` gets their CDP events, `visited` the URLs they go to, `at` says where they are.
 */
function fakeChrome(
  screenshot: () => Promise<{ data: string }>,
  answers: Record<string, (params?: unknown) => Promise<unknown>> = {}
): BrowserChrome & { session: EventEmitter; visited: string[]; at: { url: string }; openPages: Set<unknown> } {
  const session = new EventEmitter();
  const visited: string[] = [];
  const at = { url: "about:blank" };
  const openPages = new Set<unknown>();
  const browserEvents = new EventEmitter();
  const browser = {
    once: (event: string, listener: () => void) => browserEvents.once(event, listener),
    newPage: async () => {
      const cdp = Object.assign(session, {
        send: (method: string, params?: unknown) =>
          method === "Page.captureScreenshot" ? screenshot() : (answers[method]?.(params) ?? Promise.resolve({ currentIndex: 0, entries: [{}] }))
      });
      const page = Object.assign(new EventEmitter(), {
        browser: () => browser,
        createCDPSession: async () => cdp,
        evaluateOnNewDocument: async () => undefined,
        goto: async (url: string) => {
          visited.push(url);
          return null;
        },
        isClosed: () => false,
        mainFrame: () => null,
        title: async () => "",
        url: () => at.url,
        close: async () => void openPages.delete(page)
      });
      openPages.add(page);
      return page;
    },
    close: async () => undefined
  };
  return {
    browser: browser as unknown as Browser,
    sandboxed: true,
    debugPort: 1,
    trustedDevtools: false,
    close: async () => undefined,
    session,
    visited,
    at,
    openPages
  };
}

async function managerWith(t: test.TestContext, launch: () => Promise<BrowserChrome>): Promise<BrowserManager> {
  const dir = await mkdtemp(join(tmpdir(), "orq-browsers-sub-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  return new BrowserManager({
    indexFile: join(dir, "browsers.json"),
    profilesDir: join(dir, "profiles"),
    resolveChromium: () => undefined,
    remoteChrome: () => ({ launch })
  });
}

function recordingSink() {
  const states: BrowserStateMessage[] = [];
  const frames: string[] = [];
  return {
    states,
    frames,
    onFrame: (jpeg: Buffer) => void frames.push(jpeg.toString()),
    onState: (state: BrowserStateMessage) => void states.push(state),
    onPicked: () => undefined,
    onEnd: () => undefined
  };
}

const base64 = (text: string): string => Buffer.from(text).toString("base64");
const jpegShot = async () => ({ data: base64("jpeg") });

async function subscribeOnce(t: test.TestContext, screenshot: () => Promise<{ data: string }>) {
  const manager = await managerWith(t, async () => fakeChrome(screenshot));
  const tab = await manager.create("/ws/acme/app");
  const sink = recordingSink();
  (await manager.subscribe(tab.id, sink))();
  return { tab: manager.get(tab.id)!, states: sink.states, frames: sink.frames };
}

test("a priming screenshot refused mid-navigation leaves the tab running, with no error", async (t) => {
  const { tab, states, frames } = await subscribeOnce(t, () => Promise.reject(new Error("Protocol error (Page.captureScreenshot): Not attached to an active page")));
  assert.equal(tab.status, "running");
  assert.equal(tab.errorMessage, undefined);
  assert.deepEqual(states.map((state) => state.status), ["running"]);
  assert.equal(frames.length, 0);
});

test("a priming screenshot that works is the first frame", async (t) => {
  const { tab, frames } = await subscribeOnce(t, jpegShot);
  assert.equal(tab.status, "running");
  assert.deepEqual(frames, ["jpeg"]);
});

test("a viewer that comes back while the screencast is stopping gets its frames", async (t) => {
  let stopped = (): void => undefined;
  const chrome = fakeChrome(jpegShot, { "Page.stopScreencast": () => new Promise<void>((resolve) => (stopped = resolve)) });
  const manager = await managerWith(t, async () => chrome);
  const tab = await manager.create("/ws/acme/app");
  (await manager.subscribe(tab.id, recordingSink()))();
  const back = recordingSink();
  await manager.subscribe(tab.id, back);
  stopped();
  await new Promise((resolve) => setImmediate(resolve));
  chrome.session.emit("Page.screencastFrame", { sessionId: 1, data: base64("frame") });
  assert.deepEqual(back.frames, ["jpeg", "frame"]);
});

test("a tab closed while its Chromium starts leaves no page and is not updated again", async (t) => {
  const chrome = fakeChrome(jpegShot);
  let launched = (_chrome: BrowserChrome): void => undefined;
  const manager = await managerWith(t, () => new Promise((resolve) => (launched = resolve)));
  const closing = await manager.create("/ws/acme/app");
  await manager.create("/ws/acme/app");
  const sink = recordingSink();
  const subscribed = manager.subscribe(closing.id, sink);
  await manager.close(closing.id);
  const updates: string[] = [];
  manager.lifecycle.on("updated", (tab: { id: string }) => updates.push(tab.id));
  launched(chrome);
  await subscribed;
  assert.deepEqual(updates, []);
  assert.equal(chrome.openPages.size, 0);
  assert.deepEqual(sink.states, []);
});

test("goto takes a typed host:port for an address, not a URL scheme", async (t) => {
  const chrome = fakeChrome(jpegShot);
  const manager = await managerWith(t, async () => chrome);
  const tab = await manager.create("/ws/acme/app");
  const typed = ["localhost:5173", "myhost:8080/path", "example.com", "https://example.com:8443/", "data:text/html,hi"];
  for (const url of typed) await manager.navigate(tab.id, "goto", url);
  assert.deepEqual(chrome.visited, ["http://localhost:5173", "http://myhost:8080/path", "http://example.com", "https://example.com:8443/", "data:text/html,hi"]);
});

test("a page loads once what it needs to be reachable is ready, a typed address and a kept one", async (t) => {
  const chrome = fakeChrome(jpegShot);
  const manager = await managerWith(t, async () => chrome);
  manager.setBeforeLoad(async (projectPath, url) => {
    await new Promise((resolve) => setImmediate(resolve));
    chrome.visited.push(`ready ${projectPath} ${url}`);
    return url;
  });
  const tab = await manager.create("/ws/acme/app", "http://localhost:3000/");
  await manager.navigate(tab.id, "goto", "localhost:5173");
  assert.deepEqual(chrome.visited, [
    "ready /ws/acme/app http://localhost:3000/",
    "http://localhost:3000/",
    "ready /ws/acme/app http://localhost:5173",
    "http://localhost:5173"
  ]);
});

test("a tab whose page could not load keeps the address asked for", async (t) => {
  let history = (): Promise<unknown> => Promise.reject(new Error("Protocol error (Page.getNavigationHistory): Not attached to an active page"));
  const chrome = fakeChrome(jpegShot, { "Page.getNavigationHistory": () => history() });
  const manager = await managerWith(t, async () => chrome);
  const tab = await manager.create("/ws/acme/app", "http://localhost:3000/");
  await manager.navigate(tab.id, "goto", "localhost:5173");
  assert.equal(manager.get(tab.id)!.url, "http://localhost:3000/", "between documents");
  chrome.at.url = "chrome-error://chromewebdata/";
  history = async () => ({ currentIndex: 1, entries: [{ url: "http://localhost:3000/" }, { url: "http://localhost:5173/" }] });
  await manager.navigate(tab.id, "goto", "localhost:5173");
  assert.equal(manager.get(tab.id)!.url, "http://localhost:5173/");
});

test("a tab whose address cannot be reached loads nothing and says why, until it can be", async (t) => {
  const chrome = fakeChrome(jpegShot);
  const manager = await managerWith(t, async () => chrome);
  let away = true;
  manager.setBeforeLoad(async (_projectPath, url) => {
    if (away && url.startsWith("http://localhost")) throw new Error("The project's box is not connected.");
    return url.replace("localhost:3000", "localhost:50000");
  });
  const tab = await manager.create("/ws/acme/app", "http://localhost:3000/");
  const sink = recordingSink();
  await manager.subscribe(tab.id, sink);
  const refused = manager.get(tab.id)!;
  assert.deepEqual([refused.status, refused.url, refused.errorMessage], ["error", "http://localhost:3000/", "The project's box is not connected."]);
  assert.equal(sink.states.at(-1)!.status, "error");
  // Another address still opens, and one refused then keeps what was asked for.
  await manager.navigate(tab.id, "goto", "https://example.com/");
  assert.equal(manager.get(tab.id)!.status, "running");
  await manager.navigate(tab.id, "goto", "localhost:3000");
  assert.deepEqual([manager.get(tab.id)!.status, manager.get(tab.id)!.url], ["error", "http://localhost:3000"]);
  assert.deepEqual(chrome.visited, ["https://example.com/"]);
  // Back is the page behind it.
  chrome.at.url = "https://example.com/";
  await manager.navigate(tab.id, "goto", "localhost:3000");
  assert.equal(sink.states.at(-1)!.canGoBack, true);
  await manager.navigate(tab.id, "back");
  assert.deepEqual([manager.get(tab.id)!.status, manager.get(tab.id)!.url], ["running", "https://example.com/"]);
  await manager.navigate(tab.id, "goto", "localhost:3000");

  away = false;
  await manager.retryFailedLoad(tab.id, "http://localhost:3000");
  assert.equal(manager.get(tab.id)!.status, "running");
  assert.equal(manager.get(tab.id)!.errorMessage, undefined);
  assert.deepEqual(chrome.visited, ["https://example.com/", "http://localhost:50000"]);
});

test("a failed load is retried only while the tab still shows it", async (t) => {
  const chrome = fakeChrome(jpegShot, { "Page.getNavigationHistory": async () => ({ currentIndex: 0, entries: [{ url: "http://localhost:4000/" }] }) });
  const manager = await managerWith(t, async () => chrome);
  const tab = await manager.create("/ws/acme/app");
  chrome.at.url = "chrome-error://chromewebdata/";
  await manager.navigate(tab.id, "goto", "http://localhost:4000/");
  await manager.retryFailedLoad(tab.id, "http://localhost:4000/");
  assert.equal(chrome.visited.length, 2);
  await manager.retryFailedLoad(tab.id, "http://localhost:4001/");
  chrome.at.url = "http://localhost:4000/";
  await manager.retryFailedLoad(tab.id, "http://localhost:4000/");
  assert.equal(chrome.visited.length, 2, "another address, or a page that loaded");
});

test("a tab a link took to an address as it is loads what is found for it, unless it was refused", async (t) => {
  const history = [{ url: "http://localhost:3000/" }];
  const chrome = fakeChrome(jpegShot, { "Page.getNavigationHistory": async () => ({ currentIndex: 0, entries: history }) });
  const manager = await managerWith(t, async () => chrome);
  let away = false;
  manager.setBeforeLoad(async (_projectPath, url) => {
    if (away) throw new Error("The project's box is not connected.");
    return url.replace("localhost:3000", "localhost:50000");
  });
  const tab = await manager.create("/ws/acme/app");
  const linked = "http://localhost:3000/";
  // The page went there by itself: the record follows it.
  chrome.at.url = linked;
  await manager.navigate(tab.id, "forward");
  assert.equal(manager.get(tab.id)!.url, linked);
  await manager.replaceLoad(tab.id, "http://localhost:4000/");
  assert.deepEqual(chrome.visited, []);
  await manager.replaceLoad(tab.id, linked);
  assert.deepEqual(chrome.visited, ["http://localhost:50000/"]);
  // What answered there is not a page the browser can show.
  chrome.at.url = "chrome-error://chromewebdata/";
  await manager.replaceLoad(tab.id, linked);
  assert.equal(chrome.visited.length, 2);
  chrome.at.url = linked;
  away = true;
  await manager.replaceLoad(tab.id, linked);
  assert.equal(manager.get(tab.id)!.status, "error");
  away = false;
  await manager.replaceLoad(tab.id, linked);
  assert.equal(chrome.visited.length, 2, "a refused address waits for retryFailedLoad");
});

test("an address that can be reached while its page is still being made is loaded", async (t) => {
  const chrome = fakeChrome(jpegShot);
  const manager = await managerWith(t, async () => chrome);
  let retried: Promise<void> | null = null;
  manager.setBeforeLoad(async (_projectPath, url) => {
    if (retried) return url;
    retried = manager.retryFailedLoad(tab.id, url);
    throw new Error("The project's box is not connected.");
  });
  const tab = await manager.create("/ws/acme/app", "http://localhost:3000/");
  await manager.subscribe(tab.id, recordingSink());
  await retried;
  assert.equal(manager.get(tab.id)!.status, "running");
  assert.deepEqual(chrome.visited, ["http://localhost:3000/"]);
});

test("a viewer sees the page a Relaunch makes", async (t) => {
  const casts: string[] = [];
  let launches = 0;
  const manager = await managerWith(t, async () => {
    launches += 1;
    if (launches === 1) throw new Error("no memory");
    return fakeChrome(jpegShot, { "Page.startScreencast": async () => void casts.push("started") });
  });
  const tab = await manager.create("/ws/acme/app");
  await manager.subscribe(tab.id, recordingSink());
  await manager.navigate(tab.id, "reload");
  assert.deepEqual(casts, ["started"]);
});

test("a cancelled touch reaches the page as a cancel, not as a tap", async (t) => {
  const touches: unknown[] = [];
  const chrome = fakeChrome(jpegShot, { "Input.dispatchTouchEvent": async (params) => void touches.push(params) });
  const manager = await managerWith(t, async () => chrome);
  const tab = await manager.create("/ws/acme/app");
  await manager.subscribe(tab.id, recordingSink());
  manager.dispatchTouch(tab.id, "start", [{ x: 3, y: 4 }]);
  manager.dispatchTouch(tab.id, "cancel", []);
  assert.deepEqual(touches, [
    { type: "touchStart", touchPoints: [{ x: 3, y: 4 }] },
    { type: "touchCancel", touchPoints: [] }
  ]);
});
