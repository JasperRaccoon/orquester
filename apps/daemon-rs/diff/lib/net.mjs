// HTTP, NDJSON streams and WebSockets to a daemon under test, over TCP or its unix socket.
import { request } from "node:http";
import { createServer, connect } from "node:net";
import { daemonRequire } from "./paths.mjs";

export function freePort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

/** One exchange, body read to its end. `target` is `{ port }` or `{ socketPath }`. */
export function exchange(target, { method = "GET", path, headers = {}, body, timeoutMs = 30_000 }) {
  return new Promise((resolve, reject) => {
    const req = request({ host: "127.0.0.1", ...target, method, path, headers, agent: false, insecureHTTPParser: true }, (res) => {
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      const finish = (aborted) => {
        clearTimeout(timer);
        resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks), ...(aborted ? { aborted: true } : {}) });
      };
      res.once("end", () => finish(false));
      res.once("error", () => finish(true));
    });
    const timer = setTimeout(() => req.destroy(new Error(`${method} ${path}: no answer in ${timeoutMs} ms`)), timeoutMs);
    req.once("error", (error) => { clearTimeout(timer); reject(error); });
    if (body === undefined || Buffer.byteLength(body) < 200_000) { req.end(body); return; }
    // A server may refuse a large body from its headers alone and hang up: give it the time to say so.
    let sent = false;
    const send = () => { if (!sent) { sent = true; clearTimeout(pause); req.end(body); } };
    const pause = setTimeout(send, 1_500);
    req.once("response", () => { if (!sent) { sent = true; clearTimeout(pause); req.on("error", () => undefined); req.destroy === undefined || setTimeout(() => req.destroy(), 200); } });
    req.flushHeaders();
  });
}

/** Bytes as given on a TCP connection, for requests no HTTP client would send. */
export function rawExchange(target, bytes, { timeoutMs = 10_000 } = {}) {
  return new Promise((resolve, reject) => {
    const socket = target.socketPath ? connect(target.socketPath) : connect(target.port, "127.0.0.1");
    const chunks = [];
    const timer = setTimeout(() => socket.destroy(), timeoutMs);
    socket.on("data", (chunk) => chunks.push(chunk));
    socket.once("error", reject);
    socket.once("close", () => { clearTimeout(timer); resolve(Buffer.concat(chunks)); });
    socket.write(bytes);
  });
}

/** A collector of messages with waits on them. */
export class Inbox {
  constructor() { this.items = []; this.waiters = new Set(); this.closed = null; this.ended = new Promise((resolve) => { this.end = resolve; }); }
  /** Calls `see` with every item, those already here too. */
  each(see) { this.items.forEach(see); this.see = see; }
  push(item) { this.items.push(item); this.see?.(item); for (const check of [...this.waiters]) check(); }
  close(reason) { this.closed ??= reason; this.end(this.closed); for (const check of [...this.waiters]) check(); }
  /** The first item (from `from` on) `match` accepts. */
  wait(match, { timeoutMs = 30_000, from = 0, what = "a message" } = {}) {
    const found = new Promise((resolve, reject) => {
      const end = (finish, value) => { clearTimeout(timer); this.waiters.delete(check); finish(value); };
      const check = () => {
        const found = this.items.slice(from).find(match);
        if (found !== undefined) end(resolve, found);
        else if (this.closed) end(reject, new Error(`the stream closed (${JSON.stringify(this.closed)}) before ${what}; last: ${JSON.stringify(this.items.slice(-3)).slice(-1500)}`));
      };
      const timer = setTimeout(() => end(reject, new Error(`no ${what} in ${timeoutMs} ms; last: ${JSON.stringify(this.items.slice(-3)).slice(-1500)}`)), timeoutMs);
      this.waiters.add(check);
      check();
    });
    found.catch(() => undefined); // A wait may be started before the step that makes it end.
    return found;
  }
}

/** An NDJSON response as an Inbox; `inbox.response` has its status and headers. */
export function openStream(target, { method = "GET", path, headers = {}, body }) {
  return new Promise((resolve, reject) => {
    const inbox = new Inbox();
    const req = request({ host: "127.0.0.1", ...target, method, path, headers, agent: false }, (res) => {
      inbox.response = { status: res.statusCode, headers: res.headers };
      let rest = "";
      res.setEncoding("utf8");
      res.on("data", (text) => {
        const lines = (rest + text).split("\n");
        rest = lines.pop();
        for (const line of lines) {
          if (line === "") continue; // a keep-alive
          let value;
          try { value = JSON.parse(line); } catch { value = line; }
          inbox.push(value);
        }
      });
      res.once("close", () => { if (rest) inbox.push(rest); inbox.close("end"); });
      res.on("error", () => undefined);
      resolve(inbox);
    });
    inbox.stop = () => req.destroy();
    req.once("error", (error) => { inbox.close(error.code ?? error.message); reject(error); });
    if (body !== undefined) req.write(body);
    req.end();
  });
}

/** A WebSocket as an Inbox of `{ text }` / `{ binary }`; a refused upgrade resolves with `inbox.refused`. */
export function openSocket(target, path, headers = {}, protocols = []) {
  const WebSocket = daemonRequire("ws");
  return new Promise((resolve, reject) => {
    const inbox = new Inbox();
    const url = target.socketPath ? `ws+unix://${target.socketPath}:${path}` : `ws://127.0.0.1:${target.port}${path}`;
    const ws = new WebSocket(url, protocols, { headers });
    inbox.ws = ws;
    ws.on("message", (data, binary) => inbox.push(binary ? { binary: Buffer.from(data) } : { text: data.toString("utf8") }));
    ws.once("open", () => resolve(inbox));
    ws.on("close", (code, reason) => inbox.close({ code, reason: reason.toString() }));
    ws.on("unexpected-response", (_req, res) => {
      const chunks = [];
      res.on("data", (chunk) => chunks.push(chunk));
      res.on("end", () => {
        inbox.refused = { status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks) };
        inbox.close("refused");
        resolve(inbox);
      });
    });
    ws.once("error", (error) => { if (!inbox.refused && ws.readyState !== WebSocket.OPEN) reject(error); });
    inbox.stop = () => ws.close();
  });
}
