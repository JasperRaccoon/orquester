// The daemon's binary, built once by .github/workflows/daemon.yml and downloaded by each server
// instead of compiling it there. Node built-ins only: it runs before anything is installed.
//
//   node deploy/lib/prebuilt-daemon.mjs install <release-dir>
//       Puts the release's binary in <release>/apps/daemon-rs/bin/orquester-daemon. While GitHub is
//       still building that commit, waits for it. Exit 0: installed. 1: there is none to use (the
//       reason is printed), and the caller compiles it (deploy/build-daemon.sh). Never leaves half a file.
//   node deploy/lib/prebuilt-daemon.mjs name <checkout> [arch]    the build's name (CI)
//   node deploy/lib/prebuilt-daemon.mjs sign <dir>    sign every <name>.zst in it (CI);
//       DAEMON_SIGNING_KEY holds the Ed25519 private key (PEM) of PUBLIC_KEY
//
// A build is named after what is compiled, not after the commit, so commits that leave the daemon as
// it was share one. Two files of the `daemon-builds` release of the repository origin points at:
//   <name>.zst      the binary
//   <name>.json     {"name","sha256","size"} of it on one line, its signature (base64) on the next
// The name is signed too: another build, however genuine, is not taken for this one.
//
// Environment (tests): PREBUILT_DOWNLOADS, PREBUILT_API, PREBUILT_PUBLIC_KEY, PREBUILT_POLL_MS,
// PREBUILT_WAIT_MS. STATUS_FILE (set by orquester-update.service): the self-update's record, which
// says so while this waits.

import { execFileSync, spawnSync } from "node:child_process";
import { createHash, createPublicKey, sign, verify } from "node:crypto";
import { chmodSync, createWriteStream, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { basename, dirname, join, resolve } from "node:path";
import { Readable } from "node:stream";
import { pipeline } from "node:stream/promises";
import { createZstdDecompress } from "node:zlib";

/** Of the key in the repository's `daemon-builds` environment, which only a workflow on `main` can read. */
const PUBLIC_KEY =
  process.env.PREBUILT_PUBLIC_KEY ?? "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEAI9lCvLm0PUBJs+rPs8+jqB2tookMXl/YCLEYxx4t9+c=\n-----END PUBLIC KEY-----\n";
const WORKFLOW = "daemon.yml";
/** What the binary is made from: nothing else in the repository changes it. */
const SOURCES = ["crates", "assets", ".cargo", "Cargo.toml", "Cargo.lock"].map((path) => `apps/daemon-rs/${path}`).concat("deploy/install-rust.sh");
const BINARY = "apps/daemon-rs/bin/orquester-daemon";
const POLL_MS = Number(process.env.PREBUILT_POLL_MS ?? 20_000);
const WAIT_MS = Number(process.env.PREBUILT_WAIT_MS ?? 40 * 60_000);
/** GitHub's API answers 60 requests an hour without a login, so it is asked once in this many polls. */
const POLLS_PER_API_CALL = 6;
/** How often a request that GitHub did not answer is made before giving up. */
const TRIES = 4;
/** The pause after the first of them; doubles. */
const RETRY_MS = Math.min(1_000, POLL_MS);
/** A daemon is ~60 MB compressed; more than this is not one. */
const MAX_BYTES = 512 * 1024 * 1024;

const log = (message) => console.log(`[prebuilt-daemon] ${message}`);
const git = (dir, ...args) => execFileSync("git", ["-C", dir, ...args], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"] }).trim();
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

/** No binary to use, for a reason worth telling; anything else thrown is told the same way. */
class Unavailable extends Error {}
/** An answer that another try may change: a server error, or too many requests. */
class Unanswered extends Unavailable {}

function buildName(dir, arch = process.arch) {
  const cpu = { x64: "x86_64", arm64: "aarch64" }[arch] ?? arch;
  const ids = SOURCES.map((path) => `${path} ${git(dir, "rev-parse", `HEAD:${path}`)}\n`);
  return `orquester-daemon-${createHash("sha256").update(ids.join("")).digest("hex").slice(0, 20)}-linux-${cpu}`;
}

function githubRepo(dir) {
  const url = git(dir, "remote", "get-url", "origin");
  const found = /^(?:git@github\.com:|https:\/\/(?:[^@/\s]+@)?github\.com\/|ssh:\/\/git@github\.com\/)([\w.-]+\/[\w.-]+?)(?:\.git)?\/?$/i.exec(url);
  if (!found) throw new Unavailable("origin is not a GitHub repository");
  return found[1];
}

/**
 * What `read` makes of the response, or null for a 404. A request that fails on the network, also while it is read, or is
 * `Unanswered`, is made up to `tries` times, all of them within `timeoutMs`.
 */
async function get(url, timeoutMs, read, { tries = TRIES, headers = {} } = {}) {
  const signal = AbortSignal.timeout(timeoutMs);
  for (let attempt = 1; ; attempt++) {
    try {
      const response = await fetch(url, { headers: { "User-Agent": "orquester-deploy", ...headers }, signal });
      if (response.ok) return await read(response);
      await response.body?.cancel().catch(() => undefined);
      if (response.status === 404) return null;
      const Refusal = response.status >= 500 || response.status === 429 ? Unanswered : Unavailable;
      throw new Refusal(`${new URL(url).host} answered ${response.status}`);
    } catch (error) {
      const final = error instanceof Unavailable && !(error instanceof Unanswered);
      if (final || signal.aborted || attempt >= tries) throw error;
    }
    await sleep(RETRY_MS * 2 ** (attempt - 1));
  }
}

/**
 * The signed description of build `name`, checked; null while there is none.
 * With `waiting`, undefined when GitHub did not answer: that one question does not end a wait, and the next poll asks again.
 */
async function manifestOf(downloads, name, waiting = false) {
  let body;
  try {
    body = await get(`${downloads}/${name}.json`, 30_000, (response) => response.text(), waiting ? { tries: 1 } : {});
    if (body === null) return null;
  } catch (error) {
    if (waiting) return undefined;
    throw error;
  }
  const [text, signature = ""] = body.split("\n");
  if (!verify(null, Buffer.from(text), createPublicKey(PUBLIC_KEY), Buffer.from(signature, "base64"))) {
    throw new Unavailable("its signature is not ours");
  }
  const manifest = JSON.parse(text);
  if (manifest.name !== name) throw new Unavailable(`it is another build (${manifest.name})`);
  if (!(manifest.size > 0 && manifest.size <= MAX_BYTES)) throw new Unavailable(`its size is ${manifest.size}`);
  return manifest;
}

/** Whether GitHub is building (or about to build) `commit`. */
async function isBuilding(api, commit, waiting) {
  const answer = await get(`${api}/actions/workflows/${WORKFLOW}/runs?head_sha=${commit}&per_page=20`, 30_000, (response) => response.json(), {
    tries: waiting ? 1 : TRIES,
    headers: { Accept: "application/vnd.github+json" }
  });
  const runs = answer === null ? [] : answer.workflow_runs;
  return runs.some((run) => run.status !== "completed");
}

/** Says in the self-update's record that it waits for GitHub, or that it no longer does. */
function recordWaiting(waiting) {
  const path = process.env.STATUS_FILE;
  if (!path) return;
  try {
    const record = JSON.parse(readFileSync(path, "utf8"));
    if (record.state !== "running") return;
    if (waiting) record.waitingForBuild = true;
    else delete record.waitingForBuild;
    const next = join(dirname(path), `.status.waiting.${process.pid}`);
    writeFileSync(next, `${JSON.stringify(record)}\n`, { mode: 0o644 });
    renameSync(next, path);
  } catch {
    // Only the interface's text depends on it.
  }
}

/** The build's description, waiting for GitHub to finish it. */
async function waitForManifest(downloads, api, name, commit) {
  const ready = await manifestOf(downloads, name);
  if (ready) return ready;
  const deadline = Date.now() + WAIT_MS;
  let waiting = false;
  try {
    for (let poll = 0; ; poll++) {
      // Also asked again at once after a "no": a run can show up seconds after its push.
      if (poll <= 1 || poll % POLLS_PER_API_CALL === 0) {
        // Once it was seen being built, a question GitHub does not answer does not end the wait.
        const building = await isBuilding(api, commit, waiting).catch((error) => {
          if (waiting) return true;
          throw error;
        });
        if (building && !waiting) {
          waiting = true;
          log("GitHub is still building this version: waiting for it (the running daemon is not touched)");
          recordWaiting(true);
        } else if (!building && poll > 0) {
          // It may have ended between the two questions.
          const ended = await manifestOf(downloads, name, waiting);
          if (ended) return ended;
          if (ended === null) throw new Unavailable("GitHub has none for this version and is not building one");
        }
      }
      if (Date.now() >= deadline) throw new Unavailable(`GitHub did not finish it in ${Math.round(WAIT_MS / 60_000)} minutes`);
      await sleep(POLL_MS);
      const manifest = await manifestOf(downloads, name, waiting);
      if (manifest) return manifest;
    }
  } finally {
    if (waiting) recordWaiting(false);
  }
}

async function install(release) {
  if (process.platform !== "linux") throw new Unavailable(`none is built for ${process.platform}`);
  const repo = githubRepo(release);
  const downloads = process.env.PREBUILT_DOWNLOADS ?? `https://github.com/${repo}/releases/download/daemon-builds`;
  const api = process.env.PREBUILT_API ?? `https://api.github.com/repos/${repo}`;
  const name = buildName(release);
  const manifest = await waitForManifest(downloads, api, name, git(release, "rev-parse", "HEAD"));

  log(`downloading ${name} (${Math.ceil(manifest.size / 1024 / 1024)} MB)`);
  const packed = await get(`${downloads}/${name}.zst`, 15 * 60_000, async (response) => {
    const chunks = [];
    let size = 0;
    for await (const chunk of response.body) {
      chunks.push(chunk);
      size += chunk.length;
      if (size > manifest.size) break;
    }
    return Buffer.concat(chunks);
  });
  if (packed === null) throw new Unavailable("its file is missing");
  if (packed.length !== manifest.size || createHash("sha256").update(packed).digest("hex") !== manifest.sha256) {
    throw new Unavailable("the download is not the file that was signed");
  }

  const binary = join(release, BINARY);
  const partial = join(dirname(binary), ".orquester-daemon.new");
  mkdirSync(dirname(binary), { recursive: true });
  try {
    await pipeline(Readable.from([packed]), createZstdDecompress(), createWriteStream(partial));
    chmodSync(partial, 0o755);
    // As build-daemon.sh does: proven where it will run (its C library, the release's files, a node).
    const checked = spawnSync(partial, ["self-check"], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
    if (checked.status !== 0) throw new Unavailable(`it does not run here: ${(checked.stderr || checked.error?.message || "").trim().split("\n")[0]}`);
    if (!checked.stdout.includes(join(release, "apps/daemon-rs/assets"))) throw new Unavailable(`it does not find this release's files: ${checked.stdout.trim()}`);
    renameSync(partial, binary);
  } finally {
    rmSync(partial, { force: true });
  }
  log(`installed ${binary}`);
}

function signAll(dir) {
  const key = process.env.DAEMON_SIGNING_KEY;
  if (!key) throw new Error("DAEMON_SIGNING_KEY is not set");
  for (const file of readdirSync(dir).filter((entry) => entry.endsWith(".zst"))) {
    const bytes = readFileSync(join(dir, file));
    const name = basename(file, ".zst");
    const text = JSON.stringify({ name, sha256: createHash("sha256").update(bytes).digest("hex"), size: bytes.length });
    const signature = sign(null, Buffer.from(text), key);
    if (!verify(null, Buffer.from(text), createPublicKey(PUBLIC_KEY), signature)) throw new Error("DAEMON_SIGNING_KEY is not the key of PUBLIC_KEY");
    writeFileSync(join(dir, `${name}.json`), `${text}\n${signature.toString("base64")}\n`);
  }
}

const [command, first, arch] = process.argv.slice(2);
if (command === "install" && first && existsSync(first)) {
  try {
    await install(resolve(first));
  } catch (error) {
    const reason = error instanceof Unavailable ? error.message : `${error.message}${error.cause ? ` (${error.cause.message})` : ""}`;
    log(`no prebuilt daemon to use: ${reason}`);
    process.exitCode = 1;
  }
} else if (command === "name" && first) {
  console.log(buildName(resolve(first), arch));
} else if (command === "sign" && first) {
  signAll(first);
} else {
  console.error("usage: prebuilt-daemon.mjs install <release-dir> | name <checkout> [arch] | sign <dir>");
  process.exitCode = 2;
}
