// An owner's machine paired with the daemon: what `orq-agent` does on it, for one box, by hand. It dials
// the daemon's own port over loopback, and its commands run in this side's world with a home of their own.
import { execFile, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, createWriteStream, lstatSync, mkdirSync, readdirSync, renameSync, rmSync, statSync } from "node:fs";
import { connect as dial, createServer } from "node:net";
import { dirname, join } from "node:path";
import { daemonRequire } from "./paths.mjs";

const kindOf = (info) => (info.isSymbolicLink() ? "symlink" : info.isDirectory() ? "dir" : info.isFile() ? "file" : "other");
const CAPABILITIES = ["ssh-server", "wake-sender"];
const SSH_HOST_KEY = `ssh-ed25519 ${Buffer.concat([Buffer.from([0, 0, 0, 11]), Buffer.from("ssh-ed25519"), Buffer.from([0, 0, 0, 32]), Buffer.alloc(32, 7)]).toString("base64")}`;
const NICS = [{ name: "eth0", mac: "02:00:00:00:00:01", ipv4: "192.0.2.10", prefixLength: 24, broadcast: "192.0.2.255", wired: true, wolEnabled: true }];

export class Machine {
  constructor(d, name = "machine") {
    Object.assign(this, { d, home: join(d.root, name), asked: [], jobs: new Map(), forwards: new Map(), channels: new Map() });
    mkdirSync(join(this.home, "agent"), { recursive: true });
    this.sys = {
      os: "linux", arch: "x64", libc: "glibc", hostname: name, osRelease: "Ubuntu 24.04.1 LTS", user: "owner", isRoot: false, canElevate: false, home: this.home, shell: "/bin/bash", tmux: false, docker: false,
      cpus: 4, memBytes: 8 * 1024 ** 3, gpus: [], agentPath: join(this.home, "agent", "orq-agent"), dataDir: join(this.home, "agent"), container: false, kvm: false
    };
  }

  /** Says hello with `auth`; resolves with the daemon's `welcome` or `reject`. */
  async connect(auth, hello = {}) {
    const WebSocket = daemonRequire("ws");
    const ws = new WebSocket(`ws://127.0.0.1:${this.d.port}/api/boxes/connect`);
    this.ws = ws;
    this.d.streams.push({ stop: () => ws.close() });
    this.gone = new Promise((done) => ws.on("close", (code, reason) => { for (const channel of this.channels.values()) channel.end?.(); this.channels.clear(); done({ code, reason: reason.toString() }); }));
    const answer = new Promise((done) => { this.first = done; });
    ws.on("message", (data, binary) => (binary ? this.bytes(data) : this.control(JSON.parse(data.toString("utf8")))));
    await new Promise((open, fail) => { ws.once("open", open); ws.once("error", fail); });
    this.send({ t: "hello", protocol: 1, agentVersion: this.version ?? "diff", auth, sys: this.sys, procs: this.procs(), capabilities: CAPABILITIES, sshHostKey: SSH_HOST_KEY, nics: NICS, ...hello });
    return Promise.race([answer, this.gone.then((end) => ({ t: "closed", ...end }))]);
  }

  /** A request of the machine's own to the daemon, and its answer. */
  answerTo(method, params) {
    const id = (this.requests = (this.requests ?? 0) + 1);
    const answer = new Promise((done) => { (this.waiting ??= new Map()).set(id, done); });
    this.send({ t: "req", id, method, params });
    return answer;
  }

  disconnect() { this.ws.close(); return this.gone; }
  send(message) { if (this.ws.readyState === 1) { this.d.uses.add(`ws /api/boxes/connect > ${message.t}`); this.ws.send(JSON.stringify(message)); } }
  data(ch, stream, payload) {
    for (let at = 0; at < payload.length; at += 200_000) {
      const part = payload.subarray(at, at + 200_000);
      const head = Buffer.alloc(5);
      head.writeUInt32BE(ch, 0);
      head.writeUInt8(stream, 4);
      if (this.ws.readyState === 1) this.ws.send(Buffer.concat([head, part]));
    }
  }

  bytes(frame) {
    const ch = frame.readUInt32BE(0);
    const payload = frame.subarray(5);
    this.send({ t: "credit", ch, bytes: payload.length });
    this.channels.get(ch)?.data(payload, frame.readUInt8(4));
  }

  control(message) {
    this.d.uses.add(`ws /api/boxes/connect < ${message.t}`);
    // Kept at once: what the daemon asks next, an update, may come in the same read.
    if (message.credential) this.auth = { kind: "credential", boxId: message.boxId, credential: message.credential };
    if (message.t === "welcome" || message.t === "reject") { this.first(message); return; }
    if (message.t === "ping") { this.send({ t: "pong", id: message.id }); return; }
    if (message.t === "res") { this.waiting.get(message.id)?.(message); return; }
    if (message.t === "req") {
      this.asked.push({ request: message.method, params: message.params });
      const answer = this.methods[message.method];
      Promise.resolve().then(() => { if (!answer) throw Object.assign(new Error(`no method ${message.method}`), { code: "UNKNOWN_METHOD" }); return answer(message.params); })
        .then((result) => this.send({ t: "res", id: message.id, ok: true, result: result ?? null }), (error) => this.send({ t: "res", id: message.id, ok: false, error: { code: error.code ?? "FAILED", message: error.message } }));
      return;
    }
    if (message.t === "open") {
      this.asked.push({ open: message.spec });
      const { ch } = message;
      try { this.open(ch, message.spec); } catch (error) { this.send({ t: "open-failed", ch, error: { code: error.code ?? "FAILED", message: error.message } }); }
      return;
    }
    const channel = this.channels.get(message.ch);
    if (message.t === "eof") channel?.eof?.();
    if (message.t === "signal") channel?.signal?.(message.signal);
    if (message.t === "close") { this.channels.delete(message.ch); channel?.end?.(); }
  }

  /** Requests the daemon makes of a machine. */
  methods = {
    "fs.stat": ({ path, followSymlinks }) => {
      try { const info = followSymlinks === false ? lstatSync(this.own(path)) : statSync(this.own(path)); return { path, kind: kindOf(info), size: info.size, mtimeMs: info.mtimeMs, mode: info.mode, identity: `${info.dev}:${info.ino}` }; } catch (error) { if (error.code === "ENOENT") return null; throw error; }
    },
    "fs.readdir": ({ path }) => readdirSync(this.own(path)).sort().map((name) => { const info = lstatSync(join(this.own(path), name)); return { name, kind: kindOf(info), size: info.size, mtimeMs: info.mtimeMs }; }),
    "fs.realpath": ({ path }) => path,
    "fs.mkdir": ({ path, recursive, mode }) => { mkdirSync(this.mine(path), { recursive, mode }); },
    "fs.rename": ({ from, to }) => renameSync(this.mine(from), this.mine(to)),
    "fs.rm": ({ path, recursive, force }) => rmSync(this.mine(path), { recursive, force }),
    "fs.chmod": ({ path, mode }) => new Promise((done) => execFile("/bin/chmod", [mode.toString(8), this.mine(path)], () => done())),
    "fs.watch": () => undefined, "fs.unwatch": () => undefined,
    "sys.info": () => this.sys,
    "sys.ports": () => [...this.forwards.keys()].map((port) => ({ port, address: "127.0.0.1", pid: null, command: null })),
    "sys.stats": () => ({ cpuPercent: 12.5, memUsedBytes: 1024 ** 3, memTotalBytes: 8 * 1024 ** 3, diskUsedBytes: 5 * 1024 ** 3, diskTotalBytes: 50 * 1024 ** 3, uptimeSeconds: 3600 }),
    "proc.list": () => this.procs(),
    "proc.signal": ({ procId, signal }) => { this.jobs.get(procId)?.child.kill(signal); },
    "proc.release": ({ procId }) => { this.jobs.delete(procId); },
    "forward.listen": ({ boxPort }) => { this.forwards.set(boxPort, true); }, "forward.unlisten": ({ boxPort }) => { this.forwards.delete(boxPort); },
    "agent.ensurePaths": ({ paths }) => { for (const path of paths) mkdirSync(this.mine(path), { recursive: true }); },
    "agent.shutdown": () => { setTimeout(() => this.ws.close(), 20); },
    // Fetches the daemon's build of the agent, as its credential allows, and comes back as that version.
    "agent.update": async ({ url, sha256 }) => {
      if (this.noUpdate) throw Object.assign(new Error("not now"), { code: this.noUpdate });
      const answer = await fetch(new URL(url, `http://127.0.0.1:${this.d.port}`), { headers: { authorization: `Bearer ${this.auth.credential}` } });
      if (createHash("sha256").update(Buffer.from(await answer.arrayBuffer())).digest("hex") !== sha256) throw new Error("another file than promised");
      this.version = answer.headers.get("x-orq-agent-version");
      setTimeout(() => this.ws.close(), 20);
    },
    "ssh.keys": () => undefined,
    "net.wake": () => undefined
  };

  /** The daemon's appdir at the same place of the machine: as the machine is this very host, a folder in its home. */
  own(path) { return path.startsWith(`${this.d.world.appdir}/`) ? join(this.home, "appdir", path.slice(this.d.world.appdir.length)) : path; }

  /** Only below its own home. */
  mine(given) { const path = this.own(given); if (!path.startsWith(`${this.home}/`)) throw Object.assign(new Error(`outside the machine's home: ${path}`), { code: "EACCES" }); return path; }

  procs() { return [...this.jobs].map(([procId, job]) => ({ procId, pid: job.child.pid ?? null, running: job.code === undefined, exitCode: job.code ?? null, signal: job.signal ?? null, outputBytes: job.output.reduce((sum, { payload }) => sum + payload.length, 0), bufferStart: 0 })); }

  run(spec) {
    // The machine is this very host: what would reach its system is noted down and not run.
    if (/\b(sudo|systemctl|shutdown|reboot|halt|poweroff|launchctl|loginctl)\b|\/(etc|dev|usr|var|proc|sys)\//.test([spec.command, ...(spec.args ?? [])].join("\n").replaceAll(this.d.root, ""))) return spawn(join(this.d.world.bin, "true"), [], { cwd: this.home, env: this.d.world.env });
    const { env } = this.d.world;
    const merged = { ...env, HOME: this.home, ...spec.env };
    for (const name of spec.envUnset ?? []) delete merged[name];
    return spec.shell ? spawn("/bin/sh", ["-c", spec.command], { cwd: spec.cwd ?? this.home, env: merged }) : spawn(join(this.d.world.bin, spec.command.split("/").at(-1)), spec.args, { cwd: spec.cwd ?? this.home, env: merged });
  }

  open(ch, spec) {
    const done = (error) => { this.channels.delete(ch); this.send({ t: "close", ch, ...(error ? { error: { code: error.code ?? "FAILED", message: error.message } } : {}) }); };
    /** Sends a stream's bytes, its end, and closes. */
    const pour = (stream) => { stream.on("data", (part) => this.data(ch, 1, part)); stream.once("error", done); stream.once("end", () => { this.send({ t: "eof", ch, stream: 1 }); done(); }); };
    if (spec.kind === "exec") {
      if (spec.pty) throw Object.assign(new Error("no terminals here"), { code: "NO_PTY" });
      const child = this.run(spec);
      child.stdin.on("error", () => undefined); // it ended without reading
      const job = { child, output: [], watchers: new Set() };
      if (spec.detach) this.jobs.set(spec.detach.procId, job);
      child.once("error", (error) => { this.send({ t: "open-failed", ch, error: { code: error.code, message: error.message } }); });
      child.once("spawn", () => {
        this.send({ t: "opened", ch, info: { pid: child.pid } });
        this.follow(ch, job, 0);
        for (const [stream, number] of [[child.stdout, 1], [child.stderr, 2]]) stream.on("data", (payload) => { job.output.push({ stream: number, payload }); for (const see of job.watchers) see(); });
        child.once("close", (code, signal) => { Object.assign(job, { code, signal }); for (const see of job.watchers) see(); });
      });
      return;
    }
    if (spec.kind === "attach") {
      const job = this.jobs.get(spec.procId);
      if (!job) throw Object.assign(new Error("no such process"), { code: "NOT_FOUND" });
      this.send({ t: "opened", ch, info: { pid: job.child.pid, droppedBytes: 0 } });
      this.follow(ch, job, spec.fromOffset);
      return;
    }
    if (spec.kind === "file-read") {
      const path = this.own(spec.path);
      const { size } = statSync(path);
      this.send({ t: "opened", ch, info: { size } });
      this.channels.set(ch, { data: () => undefined });
      pour(createReadStream(path, { start: spec.offset ?? 0, ...(spec.length === undefined ? {} : { end: (spec.offset ?? 0) + spec.length - 1 }) }));
      return;
    }
    if (spec.kind === "tar-read") {
      this.send({ t: "opened", ch });
      this.channels.set(ch, { data: () => undefined });
      pour(spawn("/bin/tar", ["-cf", "-", "--sort=name", "-C", dirname(spec.path), spec.path.split("/").at(-1)], { stdio: ["ignore", "pipe", "ignore"] }).stdout);
      return;
    }
    if (spec.kind === "file-write" || spec.kind === "tar-write") {
      const path = this.mine(spec.path);
      let sink;
      const finish = (error) => { if (!error) this.send({ t: "eof", ch, stream: 1 }); done(error); };
      if (spec.kind === "file-write") {
        if (spec.mkdirs) mkdirSync(dirname(path), { recursive: true });
        const staged = spec.append ? path : `${path}.part`;
        sink = createWriteStream(staged, { mode: spec.mode, flags: spec.append ? "a" : "w" });
        sink.once("finish", () => { if (staged !== path) renameSync(staged, path); finish(); });
      } else {
        mkdirSync(path, { recursive: true });
        const child = spawn("/bin/tar", [spec.compression === "gzip" ? "-xzf" : "-xf", "-", "-C", path], { stdio: ["pipe", "ignore", "ignore"] });
        sink = child.stdin;
        child.once("close", (code) => finish(code === 0 ? undefined : new Error(`tar ended with ${code}`)));
      }
      sink.once("error", finish);
      this.channels.set(ch, { data: (payload) => sink.write(payload), eof: () => sink.end(), end: () => sink.destroy() });
      this.send({ t: "opened", ch });
      return;
    }
    if (spec.kind === "tcp") {
      const socket = dial(spec.port, spec.host ?? "127.0.0.1");
      const early = [];
      this.channels.set(ch, { data: (payload) => (socket.connecting ? early.push(payload) : socket.write(payload)), eof: () => socket.end(), end: () => socket.destroy() });
      socket.once("connect", () => { this.send({ t: "opened", ch }); for (const part of early) socket.write(part); });
      socket.once("error", (error) => { if (socket.bytesRead === 0 && socket.bytesWritten === 0) this.send({ t: "open-failed", ch, error: { code: error.code, message: error.message } }); else done(error); });
      pour(socket);
      return;
    }
    throw Object.assign(new Error(`no channel ${spec.kind}`), { code: "UNKNOWN_CHANNEL" });
  }

  /** Sends a process's output from an offset on, then its exit. */
  follow(ch, job, offset) {
    let sent = 0;
    let skip = offset;
    const see = () => {
      for (; sent < job.output.length; sent++) {
        const { stream, payload } = job.output[sent];
        const part = payload.subarray(Math.min(skip, payload.length));
        skip -= payload.length - part.length;
        if (part.length > 0) this.data(ch, stream, part);
      }
      if (job.code === undefined) return;
      job.watchers.delete(see);
      this.send({ t: "eof", ch, stream: 1 });
      this.send({ t: "eof", ch, stream: 2 });
      this.send({ t: "exit", ch, code: job.code, signal: job.signal });
      this.channels.delete(ch);
      this.send({ t: "close", ch });
    };
    job.watchers.add(see);
    this.channels.set(ch, { data: (payload) => job.child.stdin.write(payload), eof: () => job.child.stdin.end(), signal: (name) => job.child.kill(name), end: () => job.watchers.delete(see) });
    see();
  }

  /** A web page on the machine, for a forwarded port. */
  async serve(text) {
    const server = createServer((socket) => { socket.on("error", () => undefined); socket.once("data", () => socket.end(`HTTP/1.1 200 OK\r\ncontent-type: text/plain\r\ncontent-length: ${Buffer.byteLength(text)}\r\nconnection: close\r\n\r\n${text}`)); });
    await new Promise((done) => server.listen(0, "127.0.0.1", done));
    this.d.streams.push({ stop: () => server.close() });
    const { port } = server.address();
    this.d.pairs.push([`${port}`, "<PAGE PORT>"]);
    return port;
  }
}
