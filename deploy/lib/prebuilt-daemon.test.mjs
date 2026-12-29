// deploy/lib/prebuilt-daemon.mjs against a real git repository and a stand-in for GitHub: its
// release downloads and its list of workflow runs. The "daemon" is a shell script that answers self-check.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, test } from "node:test";
import { zstdCompressSync } from "node:zlib";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "prebuilt-daemon.mjs");
const BIN = "apps/daemon-rs/bin";
const DAEMON = '#!/bin/sh\necho "assets $(cd "$(dirname "$0")/.." && pwd)/assets"\n';
const pair = () => generateKeyPairSync("ed25519", { publicKeyEncoding: { type: "spki", format: "pem" }, privateKeyEncoding: { type: "pkcs8", format: "pem" } });
const KEYS = pair();

let root = "";
let release = "";
let files = "";
let server;
let runs = [];
/** How the next downloads are answered before the files are: an HTTP status, "cut" (half of the file), null (the file). */
let answers = [];
/** The HTTP statuses of the next questions about the workflow's runs, before they are answered. */
let refusals = [];
/** The path of every request, in order. */
let requests = [];
/** Called after each question about the workflow's runs, once it is answered. */
let asked = () => {};

function write(path, body) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, body);
}

function git(...args) {
  const env = { PATH: process.env.PATH, HOME: root, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" };
  const result = spawnSync("git", ["-C", release, "-c", "user.name=t", "-c", "user.email=t@example.invalid", ...args], { encoding: "utf8", env });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

function commit(path, body) {
  write(join(release, path), body);
  git("add", "-A");
  git("commit", "-q", "-m", path);
}

async function run(args, env = {}) {
  const base = `http://127.0.0.1:${server.address().port}`;
  const child = spawn(process.execPath, [SCRIPT, ...args], {
    env: { PATH: process.env.PATH, PREBUILT_DOWNLOADS: `${base}/files`, PREBUILT_API: `${base}/api`, PREBUILT_PUBLIC_KEY: KEYS.publicKey, PREBUILT_POLL_MS: "5", ...env }
  });
  let out = "";
  child.stdout.on("data", (chunk) => (out += chunk));
  child.stderr.on("data", (chunk) => (out += chunk));
  const code = await new Promise((done) => child.on("close", done));
  return { code, out };
}

const name = async () => (await run(["name", release])).out.trim();

/** Publishes `daemon` under `as`, as the workflow does. */
async function publish(daemon = DAEMON, as = undefined, key = KEYS) {
  write(join(files, `${as ?? (await name())}.zst`), zstdCompressSync(daemon));
  const signed = await run(["sign", files], { DAEMON_SIGNING_KEY: key.privateKey, PREBUILT_PUBLIC_KEY: key.publicKey });
  assert.equal(signed.code, 0, signed.out);
}

beforeEach(async () => {
  root = realpathSync(mkdtempSync(join(tmpdir(), "orq-prebuilt-")));
  release = join(root, "release");
  files = join(root, "files");
  mkdirSync(release);
  mkdirSync(files);
  git("init", "-q");
  git("remote", "add", "origin", "git@github.com:owner/repo.git");
  for (const path of ["crates/a.rs", "assets/a", ".cargo/config.toml", "Cargo.toml", "Cargo.lock"]) write(join(release, "apps/daemon-rs", path), "one\n");
  write(join(release, "apps/daemon-rs/.gitignore"), "/bin/\n");
  commit("deploy/install-rust.sh", "RUST_VERSION=1\n");
  runs = [];
  answers = [];
  refusals = [];
  requests = [];
  asked = () => {};
  server = createServer((request, response) => {
    const url = new URL(request.url, "http://x");
    requests.push(url.pathname);
    if (url.pathname === "/api/actions/workflows/daemon.yml/runs") {
      if (refusals.length > 0) {
        response.statusCode = refusals.shift();
        response.end();
        return;
      }
      const mine = runs.filter((entry) => entry.head_sha === url.searchParams.get("head_sha"));
      response.end(JSON.stringify({ workflow_runs: mine }), () => asked());
      return;
    }
    const path = join(files, url.pathname.replace("/files/", ""));
    const answer = answers.shift() ?? null;
    if (answer === "cut") {
      const whole = readFileSync(path);
      response.setHeader("content-length", whole.length);
      response.write(whole.subarray(0, whole.length / 2), () => request.socket.destroy());
      return;
    }
    if (answer !== null) {
      response.statusCode = answer;
      response.end();
      return;
    }
    if (!existsSync(path)) response.statusCode = 404;
    response.end(existsSync(path) ? readFileSync(path) : "");
  });
  await new Promise((done) => server.listen(0, "127.0.0.1", done));
});

afterEach(async () => {
  await new Promise((done) => server.close(done));
  rmSync(root, { recursive: true, force: true });
});

const left = () => (existsSync(join(release, BIN)) ? readdirSync(join(release, BIN)) : []);

test("installs the build of the release's daemon sources, which later commits elsewhere share", async () => {
  await publish();
  commit("packages/ui/app.ts", "new\n");
  const { code, out } = await run(["install", release]);
  assert.equal(code, 0, out);
  assert.equal(readFileSync(join(release, BIN, "orquester-daemon"), "utf8"), DAEMON);
  assert.ok(statSync(join(release, BIN, "orquester-daemon")).mode & 0o100);
  assert.deepEqual(left(), ["orquester-daemon"]);

  const before = await name();
  commit("apps/daemon-rs/crates/a.rs", "two\n");
  assert.notEqual(await name(), before);
  assert.equal((await run(["install", release])).code, 1, "the changed daemon has no build");
});

test("waits for a build in progress, says so in the self-update's record, and installs it", async () => {
  runs = [{ head_sha: git("rev-parse", "HEAD"), status: "in_progress" }];
  const status = join(root, "status.json");
  writeFileSync(status, '{"state":"running","from":null,"startedAt":"s"}\n');
  let recorded;
  const build = await name();
  let published;
  asked = () => {
    published ??= (async () => {
      // The record is written after the answer arrives: published only once it is there.
      while (!recorded?.waitingForBuild) {
        recorded = JSON.parse(readFileSync(status, "utf8"));
        await new Promise((done) => setImmediate(done));
      }
      await publish(DAEMON, build);
    })();
  };
  const { code, out } = await run(["install", release], { STATUS_FILE: status });
  await published;
  assert.equal(code, 0, out);
  assert.match(out, /still building this version/);
  assert.deepEqual(JSON.parse(readFileSync(status, "utf8")), { state: "running", from: null, startedAt: "s" });
  assert.deepEqual(left(), ["orquester-daemon"]);
});

test("a download question GitHub does not answer ends neither the wait nor the last look for the build", async () => {
  await publish();
  runs = [{ head_sha: git("rev-parse", "HEAD"), status: "in_progress" }];
  // The build ends after the first question about it, while the downloads answer errors.
  asked = () => (runs = []);
  answers = [404, 503, 502];
  const { code, out } = await run(["install", release]);
  assert.equal(code, 0, out);
  assert.match(out, /still building this version/);
  assert.deepEqual(left(), ["orquester-daemon"]);
});

test("a first question or a download GitHub does not answer is made again", async () => {
  await publish();
  const [json, zst] = ["json", "zst"].map((type) => `/files/${readdirSync(files).find((file) => file.endsWith(type))}`);
  const runsAsked = "/api/actions/workflows/daemon.yml/runs";
  answers = [502, 404, null, 503, "cut"];
  refusals = [429, 500];
  const { code, out } = await run(["install", release]);
  assert.equal(code, 0, out);
  assert.deepEqual(requests, [json, json, runsAsked, runsAsked, runsAsked, json, zst, zst, zst]);
  assert.deepEqual(left(), ["orquester-daemon"]);
});

test("a request GitHub never answers is given up, and one it refuses is not made again", async () => {
  await publish();
  answers = Array(20).fill(503);
  const unanswered = await run(["install", release]);
  assert.equal(unanswered.code, 1);
  assert.match(unanswered.out, /answered 503/);
  assert.equal(requests.length, 4);
  for (const [refused, why] of [[[403], /answered 403/], [[null, 404], /its file is missing/]]) {
    answers = [...refused];
    requests = [];
    const { code, out } = await run(["install", release]);
    assert.equal(code, 1);
    assert.match(out, why);
    assert.equal(requests.length, refused.length);
  }
  assert.deepEqual(left(), []);
});

test("a build that failed, or that takes too long, is not waited for", async () => {
  const head_sha = git("rev-parse", "HEAD");
  runs = [{ head_sha, status: "completed", conclusion: "failure" }];
  const failed = await run(["install", release]);
  assert.equal(failed.code, 1);
  assert.match(failed.out, /not building one/);
  runs = [{ head_sha, status: "queued" }];
  const late = await run(["install", release], { PREBUILT_WAIT_MS: "0" });
  assert.equal(late.code, 1);
  assert.match(late.out, /did not finish it/);
});

test("refuses anything but the signed build of these sources, and one that does not work here", async () => {
  const mine = await name();
  const refused = async (why) => {
    const { code, out } = await run(["install", release]);
    assert.equal(code, 1, out);
    assert.match(out, why);
    assert.deepEqual(left(), []);
  };
  await publish(DAEMON, undefined, pair());
  await refused(/signature is not ours/);

  // A genuine build of other sources, served under this name.
  await publish(DAEMON, "orquester-daemon-other");
  for (const type of ["json", "zst"]) writeFileSync(join(files, `${mine}.${type}`), readFileSync(join(files, `orquester-daemon-other.${type}`)));
  await refused(/another build/);
  rmSync(files, { recursive: true });

  await publish();
  const packed = readFileSync(join(files, `${mine}.zst`));
  packed[packed.length - 1] ^= 1;
  writeFileSync(join(files, `${mine}.zst`), packed);
  await refused(/not the file that was signed/);

  await publish("#!/bin/sh\necho 'GLIBC_9.9 not found' >&2\nexit 1\n");
  await refused(/does not run here: GLIBC_9\.9 not found/);
  await publish("#!/bin/sh\necho assets /elsewhere\n");
  await refused(/does not find this release's files/);
});

test("an origin that is not on GitHub has no builds", async () => {
  await publish();
  git("remote", "set-url", "origin", join(root, "elsewhere.git"));
  const { code, out } = await run(["install", release]);
  assert.equal(code, 1);
  assert.match(out, /not a GitHub repository/);
});
