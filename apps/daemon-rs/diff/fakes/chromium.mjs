// A fake Chromium: the DevTools protocol a headless one speaks on its debugging port, as far as the
// daemon's browser tabs need it. It loads nothing: a page is its address, a title made of it, and one
// picture. What a person does in a page has these effects: a press while the picker is armed picks an
// element, the key Tab puts the focus into a text field and Escape takes it out.
// With --remote-debugging-pipe it is the browser of the HTML previews: it asks the daemon for the
// page it is sent to, "draws" it as high as its text is long, and says what its console.log calls say.
import { createServer } from "node:http";
import { createReadStream, createWriteStream } from "node:fs";
import { EventEmitter } from "node:events";
import { randomUUID } from "node:crypto";
import { daemonRequire } from "../lib/paths.mjs";
import { recorder } from "./lib.mjs";

const VERSION = "140.0.7339.16";
if (process.argv.includes("--version")) { console.log(`Chromium ${VERSION}`); process.exit(0); }
const record = recorder("chromium");
const PICTURE = Buffer.from("ffd8ffe000104a46494600010100000100010000ffd9", "hex").toString("base64");
const { WebSocketServer } = daemonRequire("ws");
const hex = () => randomUUID().replaceAll("-", "").toUpperCase();
const PICK = {
  page: { url: "", title: "Page", viewport: { width: 1280, height: 800 } },
  target: { tagName: "BUTTON", selector: "#go", elementPath: "html > body > button#go", cssClasses: ["primary"], attributes: { ID: "go", onclick: "x()", "aria-label": "Go" }, computedStyles: { color: "rgb(0, 0, 0)", display: "block", "not-a-style": "x" }, rectViewport: { x: 10, y: 20, width: 100, height: 30 }, accessibility: { role: "button", name: "Go" }, textSnippet: "Go", htmlSnippet: "<button id=\"go\">Go</button>" }
};

const pages = new Map(); // by target id
const browserId = randomUUID();
let contextIds = 0;
let arms = 0;

class Page {
  constructor(url) {
    Object.assign(this, { id: hex(), url, sessions: new Set(), history: [{ id: 1, url }], at: 0, armed: false, scripts: 0, loader: hex() });
    pages.set(this.id, this);
  }
  get title() { return this.url === "about:blank" ? "" : `Title of ${this.url}`; }
  get info() { return { targetId: this.id, type: "page", title: this.title, url: this.url, attached: this.sessions.size > 0, canAccessOpener: false, browserContextId: "default" }; }
  get frame() { return { id: this.id, loaderId: this.loader, url: this.url, domainAndRegistry: "", securityOrigin: this.url === "about:blank" ? "://" : new URL(this.url).origin, mimeType: "text/html", adFrameStatus: { adFrameType: "none" }, secureContextType: "InsecureScheme", crossOriginIsolatedContextType: "NotIsolated", gatedAPIFeatures: [] }; }
  emit(method, params, wants) { for (const session of this.sessions) if (!wants || session.has(wants)) session.event(method, params); }

  /** The page goes to `url`: the events of a load, in Chromium's order. */
  load(url, loader = hex()) {
    Object.assign(this, { url, loader, armed: this.scripts > 0 });
    const now = () => ({ timestamp: Date.now() / 1000 });
    const cycle = (name) => { for (const session of this.sessions) if (session.lifecycle) session.event("Page.lifecycleEvent", { frameId: this.id, loaderId: this.loader, name, ...now() }); };
    this.emit("Page.frameStartedLoading", { frameId: this.id }, "Page");
    cycle("init");
    for (const session of this.sessions) session.contexts(true);
    this.emit("Page.frameNavigated", { frame: this.frame, type: "Navigation" }, "Page");
    changed(this);
    this.emit("Page.domContentEventFired", now(), "Page");
    cycle("DOMContentLoaded");
    this.emit("Page.loadEventFired", now(), "Page");
    cycle("load");
    this.emit("Page.frameStoppedLoading", { frameId: this.id }, "Page");
  }

  visit(url) {
    this.history = [...this.history.slice(0, this.at + 1), { id: this.history.length + 1, url }];
    this.at = this.history.length - 1;
    this.load(url);
  }

  bound(name, payload) { for (const session of this.sessions) if (session.bindings.has(name)) session.event("Runtime.bindingCalled", { name, payload, executionContextId: session.main }); }

  close() {
    pages.delete(this.id);
    for (const session of [...this.sessions]) session.detach();
    for (const link of links) if (link.discovers) link.send({ method: "Target.targetDestroyed", params: { targetId: this.id } });
  }
}

const changed = (page) => { for (const link of links) if (link.discovers) link.send({ method: "Target.targetInfoChanged", params: { targetInfo: page.info } }); };

/** One attachment to a page: the domains it switched on, its worlds. */
class Session extends Set {
  constructor(link, page, id) {
    super();
    Object.assign(this, { link, page, id, lifecycle: false, bindings: new Set(), worlds: [], main: 0 });
    page.sessions.add(this);
  }
  event(method, params) { this.link.send({ method, params, ...(this.id ? { sessionId: this.id } : {}) }); }
  detach() {
    this.page.sessions.delete(this);
    this.link.sessions.delete(this.id);
    if (this.id) this.link.send({ method: "Target.detachedFromTarget", params: { sessionId: this.id, targetId: this.page.id } });
  }
  context(name, isDefault) {
    const id = ++contextIds;
    if (isDefault) this.main = id;
    this.event("Runtime.executionContextCreated", { context: { id, origin: "://", name, uniqueId: `${id}.1`, auxData: { isDefault, type: isDefault ? "default" : "isolated", frameId: this.page.id } } });
    return id;
  }
  contexts(again) {
    if (!this.has("Runtime")) return;
    if (again) this.event("Runtime.executionContextsCleared", {});
    this.context("", true);
    for (const name of this.worlds) this.context(name, false);
  }

  /** A navigation whose document the client itself answers. */
  async fetched(url) {
    const { page } = this;
    page.loader = hex();
    const request = { url: url.split("#")[0], urlFragment: url.includes("#") ? url.slice(url.indexOf("#")) : undefined, method: "GET", headers: {}, mixedContentType: "none", initialPriority: "VeryHigh", referrerPolicy: "strict-origin-when-cross-origin" };
    this.event("Network.requestWillBeSent", { requestId: page.loader, loaderId: page.loader, documentURL: request.url, request, timestamp: 1, wallTime: 1, initiator: { type: "other" }, redirectHasExtraInfo: false, type: "Document", frameId: page.id, hasUserGesture: false });
    const answer = await new Promise((done) => {
      this.asked = done;
      this.event("Fetch.requestPaused", { requestId: "interception-job-1.0", request, frameId: page.id, resourceType: "Document", networkId: page.loader });
    });
    if (answer.errorReason) return { frameId: page.id, loaderId: page.loader, errorText: `net::ERR_${answer.errorReason.toUpperCase()}` };
    page.html = Buffer.from(answer.body ?? "", "base64").toString("utf8");
    record({ page: page.html });
    const loader = page.loader;
    this.event("Network.responseReceived", { requestId: loader, loaderId: loader, timestamp: 1, type: "Document", hasExtraInfo: false, frameId: page.id, response: { url: request.url, status: answer.responseCode, statusText: "OK", headers: {}, mimeType: "text/html", charset: "utf-8", connectionReused: false, connectionId: 0, encodedDataLength: 0, securityState: "secure" } });
    this.event("Network.loadingFinished", { requestId: loader, timestamp: 1, encodedDataLength: 0 });
    setImmediate(() => {
      page.load(url, loader);
      for (const [, text] of page.html.matchAll(/console\.log\("([^"]*)"\)/g)) this.event("Runtime.consoleAPICalled", { type: "log", args: [{ type: "string", value: text }], executionContextId: this.main, timestamp: 1, stackTrace: { callFrames: [{ functionName: "", scriptId: "1", url, lineNumber: 1, columnNumber: 1 }] } });
    });
    return { frameId: page.id, loaderId: loader };
  }

  /** What the page side answers; `undefined` is an empty answer. */
  call(method, params) {
    const { page } = this;
    if (/^Input\.|^Emulation\.(setDevice|setTouch|setUserAgent)|^Page\.(startScreencast|stopScreencast|captureScreenshot)/.test(method)) record({ call: method, params });
    switch (method) {
      case "Runtime.enable": if (!this.has("Runtime")) { this.add("Runtime"); this.contexts(false); } return;
      case "Runtime.addBinding": this.bindings.add(params.name); return;
      case "Runtime.evaluate":
        if (/__orqPicker\.arm\(\)/.test(params.expression) && params.expression.length < 200) { page.armed = true; record({ armed: ++arms }); }
        if (/__orqPicker\.disarm\(\)/.test(params.expression)) page.armed = false;
        if (/scrollHeight/.test(params.expression)) return { result: { type: "number", value: 40.5 + (page.html ?? "").length, description: "" } };
        return { result: /^document\.title$/.test(params.expression.trim()) ? { type: "string", value: page.title } : { type: "undefined" } };
      case "Runtime.callFunctionOn": return { result: /document\.title/.test(params.functionDeclaration) ? { type: "string", value: page.title } : { type: "undefined" } };
      case "Page.enable": this.add("Page"); return;
      case "Page.setLifecycleEventsEnabled": this.lifecycle = params.enabled; if (params.enabled) for (const name of ["init", "DOMContentLoaded", "load"]) this.event("Page.lifecycleEvent", { frameId: page.id, loaderId: page.loader, name, timestamp: 1 }); return;
      case "Page.getFrameTree": return { frameTree: { frame: page.frame } };
      case "Page.createIsolatedWorld": this.worlds.push(params.worldName); return { executionContextId: this.context(params.worldName, false) };
      case "Page.addScriptToEvaluateOnNewDocument": if (/__orqPicker/.test(params.source)) page.scripts += 1; return { identifier: /__orqPicker/.test(params.source) ? "picker" : String(++contextIds) };
      case "Page.removeScriptToEvaluateOnNewDocument": if (params.identifier === "picker") page.scripts = 0; return;
      case "Fetch.enable": this.add("Fetch"); return;
      case "Fetch.fulfillRequest": case "Fetch.failRequest": this.asked?.(params); this.asked = undefined; return;
      case "Page.navigate": if (this.has("Fetch")) return this.fetched(params.url); setImmediate(() => page.visit(params.url)); return { frameId: page.id, loaderId: "" };
      case "Page.reload": setImmediate(() => page.load(page.url)); return;
      case "Page.getNavigationHistory": return { currentIndex: page.at, entries: page.history.map((entry) => ({ ...entry, userTypedURL: entry.url, title: "", transitionType: "typed" })) };
      case "Page.navigateToHistoryEntry": page.at = page.history.findIndex((entry) => entry.id === params.entryId); setImmediate(() => page.load(page.history[page.at].url)); return;
      case "Page.startScreencast": setImmediate(() => this.event("Page.screencastFrame", { data: PICTURE, metadata: { offsetTop: 0, pageScaleFactor: 1, deviceWidth: params.maxWidth, deviceHeight: params.maxHeight, scrollOffsetX: 0, scrollOffsetY: 0, timestamp: 1 }, sessionId: 1 })); return;
      case "Page.captureScreenshot": return { data: PICTURE };
      case "Page.close": setImmediate(() => page.close()); return;
      case "Target.getTargetInfo": return { targetInfo: page.info };
      case "Input.dispatchMouseEvent":
        if (params.type === "mousePressed" && page.armed) { page.armed = false; setImmediate(() => page.bound("__orquesterPick", JSON.stringify({ ...PICK, page: { ...PICK.page, url: page.url } }))); }
        return;
      case "Input.dispatchKeyEvent": if (params.type === "keyDown" && /^(Tab|Escape)$/.test(params.key)) setImmediate(() => page.bound("__orquesterFocus", params.key === "Tab" ? "1" : "0")); return;
      default: return;
    }
  }
}

const links = new Set();
function serve(socket, page) {
  const link = { sessions: new Map(), discovers: false, auto: false, send: (frame) => { if (socket.readyState === 1) socket.send(JSON.stringify(frame)); } };
  links.add(link);
  const own = page && new Session(link, page, undefined);
  const attach = (target) => {
    const id = hex();
    link.send({ method: "Target.attachedToTarget", params: { sessionId: id, targetInfo: { ...target.info, attached: true }, waitingForDebugger: false } });
    link.sessions.set(id, new Session(link, target, id));
    return id;
  };
  const browser = {
    "Browser.getVersion": () => ({ protocolVersion: "1.3", product: `HeadlessChrome/${VERSION}`, revision: "@fake", userAgent: `Mozilla/5.0 (X11; Linux x64) HeadlessChrome/${VERSION}`, jsVersion: "14.0" }),
    "Browser.close": () => { setImmediate(() => process.exit(0)); },
    "Target.getBrowserContexts": () => ({ browserContextIds: [] }),
    "Target.setDiscoverTargets": ({ discover }) => { link.discovers = discover; if (discover) for (const target of pages.values()) link.send({ method: "Target.targetCreated", params: { targetInfo: target.info } }); },
    "Target.setAutoAttach": ({ autoAttach }) => { link.auto = autoAttach; if (autoAttach) for (const target of pages.values()) attach(target); },
    "Target.getTargets": () => ({ targetInfos: [...pages.values()].map((target) => target.info) }),
    "Target.createTarget": ({ url }) => {
      const target = new Page(url);
      for (const other of links) if (other.discovers) other.send({ method: "Target.targetCreated", params: { targetInfo: target.info } });
      if (link.auto) attach(target);
      return { targetId: target.id };
    },
    "Target.attachToTarget": ({ targetId }) => ({ sessionId: attach(pages.get(targetId)) }),
    "Target.detachFromTarget": ({ sessionId }) => { link.sessions.get(sessionId)?.detach(); },
    "Target.closeTarget": ({ targetId }) => { setImmediate(() => pages.get(targetId)?.close()); return { success: true }; },
    "Target.activateTarget": () => undefined
  };
  socket.on("message", (data) => {
    const { id, method, params = {}, sessionId } = JSON.parse(data.toString());
    const session = sessionId ? link.sessions.get(sessionId) : own;
    const back = sessionId ? { id, sessionId } : { id };
    if (sessionId && !session) return link.send({ id, error: { code: -32001, message: "Session with given id not found." } });
    // A page's session may ask for its own targets to be attached: it has none.
    const run = session ? (/^Target\.(attachToTarget|closeTarget|detachFromTarget|createTarget|activateTarget)$/.test(method) ? browser[method] : (given) => session.call(method, given)) : browser[method];
    const answer = (result) => link.send({ ...back, result: result ?? {} });
    try { const result = run?.(params); if (result instanceof Promise) void result.then(answer); else answer(result); } catch (error) { link.send({ ...back, error: { code: -32000, message: String(error.message) } }); }
  });
  socket.on("close", () => { links.delete(link); own?.page.sessions.delete(own); for (const session of link.sessions.values()) session.page.sessions.delete(session); });
}

/** Messages ended by a zero byte on fd 3 and 4, as a socket. */
function pipe() {
  const socket = Object.assign(new EventEmitter(), { readyState: 1 });
  const out = createWriteStream(null, { fd: 4 });
  socket.send = (text) => out.write(`${text}\0`);
  let rest = "";
  createReadStream(null, { fd: 3, encoding: "utf8" }).on("data", (chunk) => { const lines = (rest + chunk).split("\0"); rest = lines.pop(); for (const line of lines) socket.emit("message", line); }).on("close", () => process.exit(0)).on("error", () => process.exit(0));
  return socket;
}

new Page("about:blank");
if (process.argv.includes("--remote-debugging-pipe")) serve(pipe()); else listen();
function listen() {
  const server = createServer((req, res) => {
    if (req.url === "/json/version") return res.writeHead(200, { "content-type": "application/json" }).end(JSON.stringify({ Browser: `HeadlessChrome/${VERSION}`, webSocketDebuggerUrl: `ws://${req.headers.host}/devtools/browser/${browserId}` }));
    if (req.url.startsWith("/devtools/inspector.html")) return res.writeHead(200, { "content-type": "text/html; charset=utf-8", "x-frame-options": "DENY" }).end("<!doctype html><title>DevTools</title>");
    if (req.url.startsWith("/devtools/panel.js")) return res.writeHead(200, { "content-type": "application/javascript" }).end("export {};\n");
    res.writeHead(404, { "content-type": "text/plain" }).end("Not found");
  });
  const sockets = new WebSocketServer({ noServer: true });
  server.on("upgrade", (req, socket, head) => {
    const page = pages.get(/^\/devtools\/page\/(\w+)/.exec(req.url)?.[1]);
    if (!page && !req.url.startsWith("/devtools/browser/")) return socket.end("HTTP/1.1 404 Not Found\r\n\r\n");
    sockets.handleUpgrade(req, socket, head, (opened) => serve(opened, page));
  });
  server.listen(0, "127.0.0.1", () => process.stderr.write(`\nDevTools listening on ws://127.0.0.1:${server.address().port}/devtools/browser/${browserId}\n\n`));
}
process.on("SIGTERM", () => process.exit(0));
