// Writes tests/golden/<name>.json: what puppeteer-core said to a real Chromium, what that answered, and what came of it.
// tests/replay.rs plays the same steps against the recorded Chromium.
//   node tests/oracle/sessions.mjs [chromium] [name…]
// The browser is headless, over a temporary profile, with a proxy nobody listens on: it never reaches a network.
import { spawn } from "node:child_process";
import http from "node:http";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createRequire } from "node:module";

const daemon = createRequire(path.resolve(import.meta.dirname, "../../../../../daemon/package.json"));
const puppeteer = daemon("puppeteer-core");
const [chromium = "/usr/bin/google-chrome", ...only] = process.argv.slice(2);

// --- What travels, in order: `o` for a command, `i` for what Chromium says, `c` when it hangs up ------------------
// puppeteer names what it evaluates after the caller's file: ours is nobody's business.
const tidy = (message) =>
  message.replaceAll(/sourceURL=pptr:(?!internal)[^\\"]*/g, "sourceURL=pptr:evaluate;").replaceAll(/pptr:evaluate;[^\\"\s:)…]*/g, "pptr:evaluate;").replaceAll(/…[^\\"\s]*?mjs%3A\d+%3A\d+/g, "…");
class Recorder {
  constructor(write, onData, transcript) {
    this.write = write;
    this.transcript = transcript;
    let pending = Buffer.alloc(0);
    onData((chunk) => {
      pending = Buffer.concat([pending, chunk]);
      for (let end = pending.indexOf(0); end !== -1; end = pending.indexOf(0)) {
        const message = pending.toString("utf8", 0, end);
        pending = pending.subarray(end + 1);
        setImmediate(() => {
          if (!this.onmessage) return;
          transcript.push({ i: JSON.parse(message) });
          this.onmessage(message);
        });
      }
    }, () => setImmediate(() => { transcript.push({ c: true }); this.onclose?.(); }));
  }
  send(message) {
    this.transcript.push({ o: JSON.parse(message) });
    this.write(`${message}\0`);
  }
  close() {}
}

const shown = (error) => {
  if (!(error instanceof Error)) return { thrown: show(error) };
  return { error: `${error.name}: ${error.message}`, class: error.constructor.name };
};
const show = (value) => {
  if (value === undefined) return "undefined";
  if (typeof value === "bigint") return `${value}n`;
  if (typeof value === "number" && (Object.is(value, -0) || !Number.isFinite(value))) return Object.is(value, -0) ? "-0" : String(value);
  return value;
};
const answer = (response) => response === null ? null : { url: response.url(), status: response.status(), text: response.statusText(), ok: response.ok(), type: response.headers()["content-type"] ?? null };

/** Of a PNG, in base64. */
const size = (data) => {
  const bytes = Buffer.from(data, "base64");
  return `${bytes.readUInt32BE(16)}x${bytes.readUInt32BE(20)}`;
};

async function record(name, program) {
  if (only.length > 0 && !only.includes(name)) return;
  const profile = mkdtempSync(path.join(tmpdir(), "cdp-oracle-"));
  const args = puppeteer.defaultArgs({ headless: true, userDataDir: profile, args: ["--no-default-browser-check", "--disable-gpu", "--proxy-server=127.0.0.1:9", "--remote-debugging-pipe", ...(process.getuid() === 0 ? ["--no-sandbox"] : [])] });
  const child = spawn(chromium, args, { stdio: ["ignore", "ignore", "ignore", "pipe", "pipe"], detached: true });
  const exited = new Promise((resolve) => child.once("exit", resolve));
  for (const pipe of child.stdio) pipe?.on("error", () => undefined);
  const transcript = [];
  const log = {};
  const transport = new Recorder((m) => child.stdio[3].write(m), (data, close) => child.stdio[4].on("data", data).on("close", close), transcript);
  const note = (kind, value) => (log[kind] ??= []).push(value);
  const attempt = async (what, promise) => {
    try { note("steps", { [what]: show(await promise) }); } catch (error) { note("steps", { [what]: shown(error) }); }
  };
  const stuck = setTimeout(() => { console.error(name, "is stuck", log); process.kill(-child.pid, "SIGKILL"); process.exit(1); }, 60_000);
  try {
    await program({ transport, note, attempt, child });
  } finally {
    clearTimeout(stuck);
    try { process.kill(-child.pid, "SIGKILL"); } catch {}
    await exited;
    rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  }
  const file = path.resolve(import.meta.dirname, "../golden", `${name}.json`);
  const list = (values) => values.map((value) => JSON.stringify(value)).join(",\n");
  const logs = Object.entries(log).map(([kind, values]) => `${JSON.stringify(kind)}:[\n${list(values)}\n]`).join(",\n");
  writeFileSync(file, `{"log":{${tidy(logs)}},\n"transcript":[\n${tidy(list(transcript))}\n]}\n`);
  console.log(name, transcript.length, "messages");
}

/** Notes what a page tells. */
const listen = (page, note) => {
  page.on("framenavigated", (frame) => note("pages", ["framenavigated", frame.url(), frame === page.mainFrame()]));
  page.on("frameattached", (frame) => note("pages", ["frameattached", frame.parentFrame() === page.mainFrame()]));
  page.on("framedetached", (frame) => note("pages", ["framedetached", frame.url(), frame.detached]));
  page.on("domcontentloaded", () => note("pages", ["domcontentloaded"]));
  page.on("load", () => note("pages", ["load"]));
  page.on("close", () => note("pages", ["close", page.isClosed()]));
};
const HOME = "http://page.test/";
const html = (body, title = "t") => `<!doctype html><title>${title}</title><body>${body}</body>`;

// --- What the daemon's browser tabs do (src/browsers.ts) ----------------------------------------------------------
await record("tabs", async ({ transport, note, attempt }) => {
  const browser = await puppeteer.connect({ transport, defaultViewport: null, protocolTimeout: 60_000 });
  browser.once("disconnected", () => note("browser", ["disconnected", browser.connected]));
  for (const event of ["targetcreated", "targetchanged", "targetdestroyed"]) {
    browser.on(event, (target) => note("browser", [event, target.type(), target.url()]));
  }
  note("steps", { endpoint: browser.wsEndpoint(), connected: browser.connected });
  const probe = await browser.newPage();
  await probe.close();
  note("steps", { probe: probe.isClosed() });

  const page = await browser.newPage();
  listen(page, note);
  note("steps", { same: page.browser() === browser, url: page.url(), closed: page.isClosed(), frame: page.mainFrame().url() });
  const cdp = await page.createCDPSession();
  cdp.on("Runtime.bindingCalled", (event) => note("bindings", [event.name, event.payload]));
  await cdp.send("Runtime.enable");
  await cdp.send("Runtime.addBinding", { name: "told" });
  const script = await page.evaluateOnNewDocument("window.early = 7; told(`at ${location.href.slice(0, 20)}`)");
  note("steps", { script });
  const one = `data:text/html;charset=utf-8,${encodeURIComponent(html("one<a id=x>x</a>", "Uno ñ 😀"))}`;
  const two = `data:text/html;charset=utf-8,${encodeURIComponent(html("two", "Dos"))}`;
  await attempt("goto", page.goto(one, { waitUntil: "domcontentloaded", timeout: 30_000 }).then(answer));
  await attempt("title", page.title());
  await attempt("url", Promise.resolve(page.url()));
  await attempt("early", page.evaluate("window.early"));
  await attempt("back too far", page.goBack().then(() => page.goBack()).then(() => page.goBack()));
  await attempt("goto again", page.goto(one, { waitUntil: ["load", "domcontentloaded"] }).then(answer));
  await attempt("goto two", page.goto(two).then(answer));
  await attempt("back", page.goBack({ waitUntil: "domcontentloaded", timeout: 30_000 }).then(answer));
  await attempt("title back", page.title());
  await attempt("forward", page.goForward({ waitUntil: "domcontentloaded" }).then(answer));
  await attempt("forward too far", page.goForward());
  await page.removeScriptToEvaluateOnNewDocument(script.identifier);
  await attempt("remove twice", page.removeScriptToEvaluateOnNewDocument(script.identifier));
  await attempt("reload", page.reload({ waitUntil: "domcontentloaded", timeout: 30_000 }).then(answer));
  await attempt("late", page.evaluate("window.early"));
  await attempt("fragment", page.goto(`${two}#there`).then(answer));
  await attempt("url with fragment", Promise.resolve(page.url()));
  await attempt("invalid", page.goto("nothing at all"));
  await attempt("empty", page.goto(""));
  await attempt("proxy", page.goto("http://nowhere.test/", { timeout: 30_000 }));
  await attempt("file", page.goto("file:///no/such/file"));
  await attempt("blank", page.goto("about:blank").then(answer));
  await attempt("set content", page.setContent(html("<p>set</p>", "Set")));
  await attempt("content", page.content());
  await attempt("raw error", cdp.send("Page.navigate", {}));
  await attempt("raw unknown", cdp.send("No.such"));
  await attempt("raw", cdp.send("Runtime.evaluate", { expression: "1+1" }));
  await cdp.detach();
  await attempt("detached", cdp.send("Runtime.enable"));
  await attempt("detach twice", cdp.detach());
  note("steps", { detached: cdp.detached });
  await page.bringToFront();
  await page.close();
  await attempt("closed goto", page.goto("about:blank"));
  await attempt("closed evaluate", page.evaluate("1"));
  await attempt("closed session", page.createCDPSession());
  await attempt("closed close", page.close());
  await browser.disconnect();
  note("steps", { connected: browser.connected });
  await attempt("disconnected", browser.newPage());
});

// --- What html_preview does (src/html-preview/browser.ts), and what a page can do to it ----------------------------
const PAGES = {
  "http://page.test/": { status: 200, contentType: "text/html; charset=utf-8", body: html(`<h1>Ñandú</h1><img src="/a.png"><iframe src="/frame" name="inner"></iframe><iframe src="http://other.test/far"></iframe><script src="/s.js"></script>`, "Página") },
  "http://page.test/frame": { status: 200, contentType: "text/html", body: "<p>frame</p><script>console.log('from the frame', location.href)</script>" },
  "http://other.test/far": { status: 200, contentType: "text/html", body: "<p>far</p><script>console.log('from afar', location.href)</script>" },
  "http://page.test/s.js": { status: 200, contentType: "text/javascript", headers: { "X-Some": ["a", "b"], "Access-Control-Allow-Origin": "*" }, body: "window.script = 1" },
  "http://page.test/json": { status: 418, contentType: "application/json", body: Buffer.from(`{"é":1}`) },
  "http://page.test/empty": { status: 204 },
  "http://page.test/missing": { status: 404, contentType: "text/html", body: "<p>no</p>" }
};
const told = (request) => [request.method(), request.url(), request.resourceType(), request.isNavigationRequest(), request.frame()?.url() ?? null];
await record("preview", async ({ transport, note, attempt }) => {
  const browser = await puppeteer.connect({ transport, defaultViewport: null, downloadBehavior: { policy: "deny" } });
  const page = await browser.newPage();
  listen(page, note);
  await page.evaluateOnNewDocument("delete window.RTCPeerConnection;");
  await page.setViewport({ width: 320, height: 200 });
  note("steps", { viewport: page.viewport() });
  await page.setRequestInterception(true);
  page.on("request", (request) => {
    note("requests", told(request));
    const known = PAGES[request.url().split("#")[0]];
    const url = request.url();
    const handled = known ? request.respond(known) : url.endsWith("/refused") ? request.abort("accessdenied") : url.endsWith(".png") ? request.abort("aborted") : request.continue();
    handled.catch((error) => note("unhandled", shown(error)));
  });
  page.on("response", (response) => note("responses", [response.url(), response.status(), response.statusText(), response.headers(), response.fromCache(), response.frame()?.url() ?? null]));
  page.on("requestfinished", (request) => note("finished", request.url()));
  page.on("requestfailed", (request) => note("failed", [request.url(), request.failure()?.errorText]));
  page.on("console", (message) => note("console", [message.type(), message.text(), message.args().length, message.location(), message.stackTrace().length]));
  page.on("pageerror", (error) => note("pageerrors", error instanceof Error ? [error.name, error.message, String(error), error.stack] : ["thrown", show(error), String(error)]));
  await attempt("goto", page.goto(`${HOME}#frag=1`, { timeout: 0 }).then(answer));
  note("steps", { url: page.url(), frames: page.frames().map((f) => [f.url(), f.name(), f.parentFrame() !== null]) });
  await attempt("body", page.goto(`${HOME}json`).then(async (r) => [r.status(), r.statusText(), await r.text(), (await r.buffer()).length, r.request().redirectChain().length, r.request().response() === r]));
  await attempt("no content", page.goto(`${HOME}empty`));
  await attempt("missing", page.goto(`${HOME}missing`).then(answer));
  await attempt("refused", page.goto(`${HOME}refused`));
  await attempt("goto home", page.goto(HOME).then(answer));
  const values = ["1", "1.5", "-0", "NaN", "Infinity", "-Infinity", "10n ** 20n", "undefined", "null", "'ñ😀'", "'\\ud83d'", "true", "({ a: [1, { b: null }], c: undefined })", "[]", "new Date(0)", "/x/g",
    "Promise.resolve(5)", "new Promise((r) => setTimeout(() => r('late'), 5))", "document", "window.script", "(() => 3)()", "() => 3", "Symbol('s')", "2 ** 60", "1e21", "document.title", "new Map([[1, 2]])",
    "(() => { const o = {}; o.o = o; return o; })()", "document.body.getBoundingClientRect().width"];
  for (const value of values) await attempt(`value ${value}`, page.evaluate(value));
  const errors = ["throw new TypeError('no ñ')", "throw 'text'", "throw null", "throw undefined", "throw 5", "throw { a: 1 }", "nothing.here", "syntax error", "Promise.reject(new RangeError('later'))", "Promise.reject('plain')",
    "(() => { class Mine extends Error { name = 'Mine' }; throw new Mine('own'); })()", "(() => { const e = new Error('multi\\nline'); throw e; })()", "throw new Error('')", "(() => { const e = new Error('x'); e.name = ''; throw e; })()", ""];
  for (const error of errors) await attempt(`error ${error}`, page.evaluate(error));
  const logs = ["console.log('checked', 3, null, undefined, true, 1.5, -0, 10n)", "console.info('info')", "console.warn('careful')", "console.error('bad', { a: 1 }, [1, 2])", "console.debug('d')", "console.dir({ a: 1 })",
    "console.table([1])", "console.trace('t')", "console.assert(false, 'as')", "console.log()", "console.log(document.body, window, () => 1, Symbol('q'), new Error('in log'))", "console.count()", "console.group('g')", "console.log('%s and %d', 'a', 4)", "console.log('x'.repeat(20))", "console.clear()", "console.timeEnd('none')"];
  for (const log of logs) await attempt(`log ${log}`, page.evaluate(`${log}; 0`));
  const throwing = ["function explode() { throw new Error('boom'); } explode()", "throw 'only text'", "throw null", "throw 7", "throw { own: 1 }", "Promise.reject(new TypeError('unhandled'))", "null.x", "class E extends Error { constructor(m) { super(m); this.name = 'Named'; } } throw new E('mine')",
    "const e = new Error('no stack'); e.stack = undefined; throw e", "throw new Error('two\\nlines')"];
  for (const source of throwing) {
    const thrown = new Promise((resolve) => page.once("pageerror", resolve));
    await page.evaluate(`setTimeout(() => { ${source} }); 0`);
    await thrown;
  }
  await attempt("screenshot", page.screenshot({ encoding: "base64" }).then(size));
  await attempt("clip", page.screenshot({ type: "png", clip: { x: 0, y: 0, width: 50, height: 700 }, captureBeyondViewport: true, encoding: "base64" }).then(size));
  await attempt("clip fractions", page.screenshot({ clip: { x: 0.4, y: 1.6, width: 10.5, height: 20.2, scale: 0.5 }, encoding: "base64" }).then(size));
  await attempt("clip in viewport", page.screenshot({ clip: { x: 300, y: 0, width: 50, height: 700 }, captureBeyondViewport: false, encoding: "base64" }).then(size));
  await attempt("jpeg", page.screenshot({ type: "jpeg", quality: 40, clip: { x: 0, y: 0, width: 20, height: 20 }, captureBeyondViewport: true, encoding: "base64" }).then((d) => d.slice(0, 4)));
  await attempt("full page", page.screenshot({ fullPage: true, encoding: "base64" }).then(size));
  await attempt("full page in viewport", page.screenshot({ fullPage: true, captureBeyondViewport: false, omitBackground: true, encoding: "base64" }).then(size));
  await attempt("quality too high", page.screenshot({ type: "jpeg", quality: 101 }));
  await attempt("quality of png", page.screenshot({ quality: 10 }));
  await attempt("quality of png named", page.screenshot({ type: "png", quality: 0 }));
  await attempt("no width", page.screenshot({ clip: { x: 0, y: 0, width: 0, height: 1 } }));
  await attempt("no height", page.screenshot({ clip: { x: 0, y: 0, width: 1, height: -1 } }));
  await attempt("clip and full page", page.screenshot({ fullPage: true, clip: { x: 0, y: 0, width: 1, height: 1 } }));
  await attempt("mobile", page.setViewport({ width: 200, height: 300, deviceScaleFactor: 2, isMobile: true, hasTouch: true, isLandscape: true }));
  await attempt("ratio", page.evaluate("devicePixelRatio + ' ' + innerHeight"));
  await attempt("no viewport", page.setViewport(null));
  let itself = page.waitForNavigation({ waitUntil: "load" });
  await page.evaluate("location.href = '/json'; 0");
  await attempt("navigated itself", itself.then(answer));
  itself = page.waitForNavigation();
  await page.evaluate("location.href = '#there'; 0");
  await attempt("moved itself", itself.then(answer));
  await attempt("interception off", page.setRequestInterception(false));
  await attempt("not intercepted", page.goto(`${HOME}missing`));
  await browser.close();
  note("steps", { connected: browser.connected });
});

// --- Workers, dialogs, popups, frames that go away, and a page that crashes ----------------------------------------
await record("extras", async ({ transport, note, attempt }) => {
  const browser = await puppeteer.connect({ transport });
  const page = await browser.newPage();
  note("steps", { viewport: page.viewport() });
  listen(page, note);
  page.on("console", (message) => note("console", [message.type(), message.text(), message.args().length]));
  page.on("pageerror", (error) => note("pageerrors", [error.name, error.message]));
  page.on("workercreated", (worker) => note("workers", ["created", worker.url().split(":")[0]]));
  page.on("workerdestroyed", (worker) => note("workers", ["destroyed", worker.url().split(":")[0]]));
  await page.goto("about:blank");
  const said = (text) => new Promise((resolve) => page.on("console", function f(m) { if (m.text() === text) { page.off("console", f); resolve(); } }));
  let heard = said("worker 1");
  await page.evaluate(`window.w = new Worker(URL.createObjectURL(new Blob(["console.log('worker', 1); setTimeout(() => { throw new Error('in worker') })"]))); 0`);
  await heard;
  await new Promise((resolve) => (note("steps", { workers: page.workers().length }), page.once("pageerror", resolve)));
  const gone = new Promise((resolve) => page.once("workerdestroyed", resolve));
  await page.evaluate("w.terminate()");
  await gone;
  note("steps", { workers: page.workers().length });

  const handle = async (dialog) => {
    note("dialogs", [dialog.type(), dialog.message(), dialog.defaultValue()]);
    if (dialog.type() === "prompt") await dialog.accept("typed");
    else if (dialog.message() === "no") await dialog.dismiss();
    else await dialog.accept();
    await attempt("dialog again", dialog.accept());
    await attempt("dialog dismissed again", dialog.dismiss());
  };
  page.on("dialog", handle);
  await attempt("alert", page.evaluate("alert('hey')"));
  await attempt("confirm", page.evaluate("confirm('yes')"));
  await attempt("confirm no", page.evaluate("confirm('no')"));
  await attempt("prompt", page.evaluate("prompt('name?', 'x')"));

  const popup = new Promise((resolve) => page.once("popup", resolve));
  await page.evaluate("window.open('about:blank#popup'); 0");
  const opened = await popup;
  note("steps", { popup: opened.url(), pages: (await browser.pages()).length, targets: browser.targets().map((t) => t.type()), opener: opened.target().opener() === page.target() });
  await opened.close();

  const attached = new Promise((resolve) => page.once("frameattached", resolve));
  await page.evaluate("document.body.innerHTML = '<iframe srcdoc=\"<p>in</p>\"></iframe>'; 0");
  const frame = await attached;
  const detached = new Promise((resolve) => page.once("framedetached", resolve));
  await page.evaluate("document.querySelector('iframe').remove(); 0");
  await detached;
  await attempt("detached frame", (async () => frame.evaluate("1"))().catch((e) => { throw new Error(e.message.replace(/'[^']*'/, "'…'")); }));

  const crashed = new Promise((resolve) => page.once("error", resolve));
  const pending = page.evaluate("new Promise(() => {})");
  pending.catch(() => undefined);
  await attempt("crash", page.goto("chrome://crash", { timeout: 30_000 }));
  note("steps", { crashed: shown(await crashed) });
  const cutOff = attempt("cut off", pending);
  await browser.close();
  await cutOff;
  note("steps", { connected: browser.connected });
});

// --- What takes too long, or is asked wrongly ----------------------------------------------------------------------
await record("waits", async ({ transport, note, attempt }) => {
  const browser = await puppeteer.connect({ transport, defaultViewport: null, protocolTimeout: 1500, slowMo: 1, targetFilter: (target) => target.type() !== "other" });
  const page = await browser.newPage();
  await page.setRequestInterception(true);
  const heard = {};
  page.on("request", async (request) => {
    const name = new URL(request.url()).pathname.slice(1);
    if (name === "never") return;
    note("requests", [...told(request), request.postData() ?? null, request.hasPostData(), request.redirectChain().map((r) => r.url())]);
    const tries = async (what, promise) => note("handled", { [`${name} ${what}`]: await promise.then(show, shown) });
    if (name === "twice") {
      await tries("bad code", request.abort("no such code"));
      await tries("first", request.respond({ body: "<p>twice</p>", contentType: "text/html" }));
      await tries("second", request.abort());
      await tries("third", request.continue());
      note("handled", { is: request.isInterceptResolutionHandled() });
    } else if (name === "header") {
      await tries("header", request.respond({ status: 200, headers: { "a b": "c" }, body: "x" }));
      await tries("again", request.respond({ status: 200, body: "fine", contentType: "text/html" }));
    } else if (name === "changed") {
      await tries("changed", request.continue({ url: "http://page.test/elsewhere", method: "POST", postData: "ñ=1", headers: { "X-A": "b" } }));
    } else if (name === "redirected") {
      await tries("redirected", request.respond({ status: 302, headers: { Location: "/twice" } }));
    } else await tries("other", request.respond({ status: 200, contentType: "text/html", body: "<p>other</p>" }));
  });
  page.on("requestfailed", (request) => note("failed", [request.url(), request.failure().errorText]));
  await attempt("timeout", page.goto(`${HOME}never`, { timeout: 200 }));
  page.setDefaultTimeout(180);
  await attempt("default timeout", page.goto(`${HOME}never`));
  page.setDefaultNavigationTimeout(150);
  await attempt("default navigation timeout", page.goto(`${HOME}never`));
  await attempt("reload timeout", page.reload({ timeout: 120 }));
  await attempt("wait timeout", page.waitForNavigation());
  const abort = new AbortController();
  const waited = page.waitForNavigation({ signal: abort.signal, timeout: 0 });
  abort.abort(new Error("enough"));
  await attempt("aborted", waited);
  await attempt("wait for no target", browser.waitForTarget((t) => t.url() === "no", { timeout: 100 }));
  await attempt("wait for target", browser.waitForTarget((t) => t.type() === "page").then((t) => t.type()));
  const cdp = await page.createCDPSession();
  await attempt("command timeout", cdp.send("Runtime.evaluate", { expression: "new Promise(() => {})", awaitPromise: true }, { timeout: 100 }));
  await attempt("twice", page.goto(`${HOME}twice`).then(answer));
  page.setDefaultNavigationTimeout(30_000);
  await attempt("header", page.goto(`${HOME}header`).then(answer));
  await attempt("changed", page.goto(`${HOME}changed`));
  await attempt("redirected", page.goto(`${HOME}redirected`).then((r) => [r.url(), r.status(), r.request().redirectChain().map((x) => [x.url(), x.response().status(), x.response().headers().location])]));
  await attempt("post", page.evaluate("fetch('/posted', { method: 'POST', body: 'ñ 1' }).then((r) => r.text())"));
  await attempt("post bytes", page.evaluate("fetch('/bytes', { method: 'POST', body: new Uint8Array([255, 0, 65]) }).then((r) => r.text())"));
  await attempt("protocol timeout", page.evaluate("new Promise(() => {})"));
  const first = attempt("interrupted", page.goto(`${HOME}never`, { timeout: 5000 }));
  await attempt("interrupting", page.goto(`${HOME}twice`).then(answer));
  await first;
  const cut = page.goto(`${HOME}never`, { timeout: 5000 });
  const cutOff = attempt("closed under it", cut);
  await page.close();
  await cutOff;
  await browser.disconnect();
});

// --- A real server: redirects, caches, compression, an error page -------------------------------------------------
await record("server", async ({ transport, note, attempt }) => {
  const server = http.createServer((request, response) => {
    const send = (status, headers, body) => { response.writeHead(status, { Date: "Fri, 01 Jan 2027 00:00:00 GMT", ...headers }); response.end(body); };
    if (request.url === "/") return send(200, { "Content-Type": "text/html", "Set-Cookie": ["a=1", "b=2"] }, html(`<img src="/i.svg"><img src="/i.svg#again"><link rel="stylesheet" href="/s.css">`, "Home"));
    if (request.url === "/from") return send(301, { Location: "/via" });
    if (request.url === "/via") return send(302, { Location: "/" });
    if (request.url === "/i.svg") return send(200, { "Content-Type": "image/svg+xml", "Cache-Control": "max-age=1000" }, `<svg xmlns="http://www.w3.org/2000/svg" width="1" height="1"/>`);
    if (request.url === "/s.css") return send(200, { "Content-Type": "text/css", "Cache-Control": "max-age=1000" }, "p{color:red}");
    if (request.url === "/slow") { response.writeHead(200, { "Content-Type": "text/html" }); response.write("<p>slow"); return void setTimeout(() => response.end("ly</p>"), 100); }
    if (request.url === "/cut") { response.writeHead(200, { "Content-Type": "text/html", "Content-Length": "100" }); response.write("<p>cut"); return void setTimeout(() => response.destroy(), 20); }
    return send(404, { "Content-Type": "text/plain" }, "nothing");
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  note("given", base);
  const browser = await puppeteer.connect({ transport, defaultViewport: null });
  const page = await browser.newPage();
  // They come in the order the network has them.
  const seen = (kind, value) => note(kind, value);
  page.on("request", (request) => seen(`request ${request.url()}`, told(request).concat(request.redirectChain().length)));
  page.on("response", (response) => seen(`response ${response.url()}`, [response.status(), response.statusText(), response.fromCache(), response.fromServiceWorker(), response.headers()["location"] ?? null, response.headers()["set-cookie"] ?? null]));
  page.on("requestservedfromcache", (request) => seen("from cache", request.url()));
  page.on("requestfinished", (request) => seen(`finished ${request.url()}`, request.response()?.status() ?? null));
  page.on("requestfailed", (request) => seen(`failed ${request.url()}`, request.failure().errorText));
  await attempt("home", page.goto(`${base}/`).then(answer));
  await attempt("redirected", page.goto(`${base}/from`).then(async (r) => [r.url(), r.request().redirectChain().map((x) => [x.url(), x.response().status()]), (await r.text()).length]));
  await attempt("redirect body", page.goto(`${base}/from`).then((r) => r.request().redirectChain()[0].response().buffer()));
  await attempt("reload", page.reload({ waitUntil: ["load", "networkidle2"] }).then(answer));
  await attempt("slow", page.goto(`${base}/slow`, { waitUntil: "networkidle0" }).then(async (r) => r.text()));
  await attempt("cut", page.goto(`${base}/cut`).then(answer));
  await attempt("missing", page.goto(`${base}/missing`).then(async (r) => [r.status(), r.ok(), await r.text()]));
  await page.close();
  await browser.disconnect();
  server.closeAllConnections();
  server.close();
});

// --- Pages that were rendered ahead, and pages that were kept -----------------------------------------------------
await record("ahead", async ({ transport, note, attempt }) => {
  const rules = `<script type="speculationrules">{"prerender":[{"source":"list","urls":["/next"],"eagerness":"immediate"}]}</script>`;
  const server = http.createServer((request, response) => {
    response.writeHead(200, { "Content-Type": "text/html", Date: "Fri, 01 Jan 2027 00:00:00 GMT" });
    response.end(request.url === "/" ? html(rules, "first") : html(`<p>${request.url}</p><script>console.log("at", location.pathname, document.prerendering)</script>`, request.url.slice(1)));
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const base = `http://127.0.0.1:${server.address().port}`;
  note("given", base);
  const browser = await puppeteer.connect({ transport, defaultViewport: { width: 300, height: 200 } });
  const page = await browser.newPage();
  listen(page, note);
  page.on("console", (message) => note("console", message.text()));
  const ahead = new Promise((resolve) => page.on("requestfinished", (request) => request.url().endsWith("/next") && resolve()));
  await attempt("first", page.goto(`${base}/`).then(answer));
  await ahead;
  await new Promise((resolve) => setTimeout(resolve, 300));
  await attempt("still", page.evaluate("document.title"));
  const target = page.target();
  const navigated = page.waitForNavigation();
  await page.evaluate("location.href = '/next'; 0").catch(() => undefined);
  await attempt("navigated", navigated.then(() => undefined));
  await attempt("title", page.title());
  await attempt("ahead", page.evaluate("[location.pathname, performance.getEntriesByType('navigation')[0].activationStart > 0, innerWidth]"));
  note("steps", { url: page.url(), another: page.target() !== target, frames: page.frames().length, workers: page.workers().length });
  await attempt("on", page.goto(`${base}/a`).then(answer));
  await attempt("and on", page.goto(`${base}/b`).then(answer));
  await page.evaluate("window.kept = 1; 0");
  await attempt("back", page.goBack().then(() => undefined));
  await attempt("title back", page.title());
  await attempt("forward", page.goForward().then(() => undefined));
  await attempt("kept", page.evaluate("[document.title, window.kept]"));
  await attempt("screenshot", page.screenshot({ encoding: "base64" }).then(size));
  const cdp = await page.createCDPSession();
  await attempt("session", cdp.send("Runtime.evaluate", { expression: "document.title" }).then((r) => r.result.value));
  await page.close();
  note("steps", { closed: page.isClosed() });
  await browser.disconnect();
  server.closeAllConnections();
  server.close();
});

const { STATUS_TEXTS } = createRequire(daemon.resolve("puppeteer-core"))("./api/HTTPRequest.js");
writeFileSync(path.resolve(import.meta.dirname, "../golden/statuses.json"), `${JSON.stringify(STATUS_TEXTS, null, 1)}\n`);
process.exit(0);
