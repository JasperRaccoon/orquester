// A Bitbucket Server on loopback: the one git provider whose address an account carries, so accounts,
// repositories, clones, pushes and git triggers can be driven without the network. TLS with a
// certificate of its own (the account carries it), REST from memory, git through `git http-backend`.
import { createServer } from "node:https";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync } from "node:fs";
import { join } from "node:path";
import { git } from "./seed.mjs";
import { BASE } from "./paths.mjs";

const TOKENS = { "alice-token": "alice", "alice-second-token": "alice", "bob-token": "bob", "carol-token": "carol" };
const USERS = { alice: "Alice Example", bob: "Bob Example", carol: "Carol Example" };

/** One certificate for every run and both sides. */
function certificate() {
  const dir = join(BASE, "tls");
  if (!existsSync(join(dir, "cert.pem"))) {
    const staged = `${dir}.${process.pid}`;
    mkdirSync(staged, { recursive: true, mode: 0o700 });
    execFileSync("/usr/bin/openssl", ["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "3650", "-subj", "/CN=diff harness", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", join(staged, "key.pem"), "-out", join(staged, "cert.pem")], { stdio: "ignore" });
    try { renameSync(staged, dir); } catch { rmSync(staged, { recursive: true, force: true }); }
  }
  return { key: readFileSync(join(dir, "key.pem"), "utf8"), cert: readFileSync(join(dir, "cert.pem"), "utf8") };
}

export class Bitbucket {
  /** Starts the server with the project ENG and its repositories `app` and `odd` (no clone address). */
  static async start(d) {
    const self = new Bitbucket();
    const { key, cert } = certificate();
    Object.assign(self, { d, cert, root: join(d.root, "bitbucket"), keys: [], asked: [], pulls: [] });
    mkdirSync(self.root, { recursive: true });
    self.server = createServer({ key, cert }, (req, res) => self.answer(req, res));
    await new Promise((done) => self.server.listen(0, "127.0.0.1", done));
    const { port } = self.server.address();
    self.origin = `https://127.0.0.1:${port}`;
    self.url = `${self.origin}/bb`;
    d.pairs.push([`127.0.0.1:${port}`, "<BITBUCKET>"]);
    self.repos = [self.repo("ENG", "app"), self.repo("ENG", "odd", { clone: [] })];
    self.init("ENG", "app");
    self.work = join(d.root, "work");
    git(d, d.root, "init", "-q", self.work);
    self.commit("README.md", "from the server\n", "first");
    git(d, self.work, "checkout", "-q", "-b", "side");
    self.commit("side.txt", "side\n", "on the side");
    git(d, self.work, "checkout", "-q", "main");
    git(d, self.work, "tag", "v1");
    self.push("main", "side", "v1");
    return self;
  }

  stop() { this.server.closeAllConnections(); this.server.close(); }

  dir(project, slug) { return join(this.root, `${project.toLowerCase()}/${slug}.git`); }
  init(project, slug) { mkdirSync(this.dir(project, slug), { recursive: true }); git(this.d, this.dir(project, slug), "init", "-q", "--bare"); git(this.d, this.dir(project, slug), "config", "http.receivepack", "true"); }
  /** A commit in the server's own work tree, and its way into the bare repository. */
  commit(file, text, message) { execFileSync("/bin/sh", ["-c", 'printf %s "$2" > "$1"', "sh", join(this.work, file), text]); git(this.d, this.work, "add", "."); git(this.d, this.work, "commit", "-q", "-m", message); return git(this.d, this.work, "rev-parse", "HEAD").trim(); }
  push(...refs) { git(this.d, this.work, "push", "-q", this.dir("ENG", "app"), ...refs); }

  repo(key, slug, { clone, ...rest } = {}) {
    return { id: 7, slug, name: slug, public: false, description: `The ${slug}`, project: { key, name: `${key} project` }, links: { clone: clone ?? [{ name: "http", href: `${this.url.replace("://", "://alice@")}/scm/${key.toLowerCase()}/${slug}.git` }] }, ...rest };
  }

  answer(req, res) {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const url = new URL(req.url, this.origin);
      if (url.pathname.startsWith("/bb/scm/")) return this.gitHttp(req, res, url, body);
      let sent = body.length ? body.toString("utf8") : undefined;
      try { sent = JSON.parse(sent); } catch { /* recorded as text */ }
      const { host, connection, "accept-encoding": _encoding, "content-length": _length, ...headers } = req.headers;
      this.asked.push({ call: `${req.method} ${req.url}`, headers: Object.fromEntries(Object.entries(headers).sort()), ...(sent === undefined ? {} : { sent }) });
      const user = TOKENS[/^Bearer (.*)$/.exec(req.headers.authorization ?? "")?.[1]];
      const { status = 200, json, headers: extra = {} } = this.rest(req.method, url, user, sent);
      res.writeHead(status, { "content-type": "application/json", ...(user ? { "x-ausername": user } : {}), ...extra }).end(status === 204 ? undefined : JSON.stringify(json));
    });
  }

  rest(method, url, user, sent) {
    const path = url.pathname.replace(/^\/bb/, "");
    const error = (status, message) => ({ status, json: { errors: [{ message }] } });
    if (!url.pathname.startsWith("/bb/")) return error(404, "no such context");
    if (path === "/rest/api/1.0/application-properties") return { json: { version: "8.19.1", displayName: "Bitbucket" } };
    if (!user) return error(401, "Authentication failed");
    /** Pages of one row, so the daemon has to follow them. */
    const paged = (rows) => { const start = Number(url.searchParams.get("start") ?? 0); const last = start + 1 >= rows.length; return { json: { values: rows.slice(start, start + 1), size: 1, isLastPage: last, start, ...(last ? {} : { nextPageStart: start + 1 }) } }; };
    if (/^\/rest\/api\/1\.0\/users\//.test(path)) { const name = decodeURIComponent(path.split("/").at(-1)); return USERS[name] ? { json: { name, slug: name, displayName: USERS[name], emailAddress: `${name}@example.invalid` } } : error(404, "no such user"); }
    if (path === "/rest/ssh/1.0/keys" && method === "POST") {
      if (user === "carol") return error(403, "Keys are managed by hand");
      this.keys.push({ id: this.keys.length + 1, text: sent.text, user });
      return { status: 201, json: this.keys.at(-1) };
    }
    if (path === "/rest/ssh/1.0/keys") return paged(this.keys.filter((key) => key.user === user));
    if (path.startsWith("/rest/ssh/1.0/keys/") && method === "DELETE") { this.keys = this.keys.filter((key) => String(key.id) !== path.split("/").at(-1)); return { status: 204 }; }
    if (path === "/rest/api/1.0/repos") return paged(this.repos);
    if (path === "/rest/api/1.0/projects") return paged([{ key: "ENG", name: "Engineering" }, { key: "OPS", name: "Operations" }]);
    const [, project, , slug, rest] = /^\/rest\/api\/1\.0\/projects\/([^/]+)\/repos(\/([^/]+)(?:\/(.*))?)?$/.exec(path) ?? [];
    if (project && !slug && method === "POST") {
      if (this.repos.some((repo) => repo.slug === sent.name)) return error(409, "This repository URL is already taken.");
      this.init(project, sent.name);
      this.repos.push(this.repo(project, sent.name, { public: sent.public, description: sent.description ?? null }));
      return { status: 201, json: this.repos.at(-1) };
    }
    const repo = this.repos.find((item) => item.slug === slug && item.project.key.toLowerCase() === project?.toLowerCase());
    if (!repo) return error(404, `Repository ${project}/${slug} does not exist.`);
    if (!rest) return { json: repo };
    if (rest.startsWith("pull-requests")) return paged(this.pulls.filter((pull) => !url.searchParams.get("state") || pull.state === url.searchParams.get("state")));
    return error(404, "nothing here");
  }

  /** git's own smart HTTP, for whoever has a token. */
  gitHttp(req, res, url, body) {
    const [name, password] = Buffer.from(/^Basic (.*)$/.exec(req.headers.authorization ?? "")?.[1] ?? "", "base64").toString("utf8").split(":");
    if (!this.public && (!name || TOKENS[password] !== name)) return res.writeHead(401, { "www-authenticate": "Basic realm=\"Bitbucket\"" }).end("Authentication required");
    const child = spawn(join(this.d.world.bin, "git"), ["http-backend"], {
      env: { PATH: this.d.world.bin, HOME: this.d.world.home, GIT_CONFIG_NOSYSTEM: "1", GIT_PROJECT_ROOT: this.root, GIT_HTTP_EXPORT_ALL: "1", PATH_INFO: url.pathname.replace(/^\/bb\/scm/, ""), QUERY_STRING: url.search.slice(1), REQUEST_METHOD: req.method, CONTENT_TYPE: req.headers["content-type"] ?? "", CONTENT_LENGTH: String(body.length), REMOTE_USER: name, REMOTE_ADDR: "127.0.0.1", GIT_PROTOCOL: req.headers["git-protocol"] ?? "", HTTP_CONTENT_ENCODING: req.headers["content-encoding"] ?? "" }
    });
    const out = [];
    child.stdout.on("data", (chunk) => out.push(chunk));
    child.stdin.on("error", () => undefined); // git ended without reading it
    child.stdin.end(body);
    child.on("close", () => {
      const answer = Buffer.concat(out);
      const at = answer.indexOf("\r\n\r\n");
      const headers = Object.fromEntries(answer.subarray(0, at).toString("latin1").split("\r\n").map((line) => line.split(/: (.*)/s).slice(0, 2)));
      const status = Number(/^\d+/.exec(headers.Status ?? "200")[0]);
      delete headers.Status;
      res.writeHead(status, headers).end(answer.subarray(at + 4));
    });
  }
}
