// deploy/build-daemon.sh against a real git repository and a stub toolchain (its cargo logs how it was
// called and writes a "daemon" that answers self-check), and the ExecStart line of
// deploy/orquester.service, run by /bin/sh as systemd would, against stub daemons.

import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, test } from "node:test";

const DEPLOY = join(dirname(fileURLToPath(import.meta.url)), "..");
const VERSION = /^RUST_VERSION=(.+)$/m.exec(readFileSync(join(DEPLOY, "install-rust.sh"), "utf8"))[1];
const DAEMON = "apps/daemon-rs/bin/orquester-daemon";

let root = "";
let repo = "";
let build = "";

function write(path, body, mode = 0o644) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, body);
  chmodSync(path, mode);
}

function git(cwd, ...args) {
  const env = { PATH: process.env.PATH, HOME: root, GIT_CONFIG_NOSYSTEM: "1", GIT_CONFIG_GLOBAL: "/dev/null" };
  const result = spawnSync("git", ["-c", "user.name=t", "-c", "user.email=t@example.invalid", ...args], { cwd, encoding: "utf8", env });
  assert.equal(result.status, 0, result.stderr);
  return result.stdout.trim();
}

/** A commit with `source` as the daemon's code, checked out as its own release. */
function release(name, source, from = repo) {
  write(join(from, "apps/daemon-rs/main.rs"), source);
  git(from, "add", "-A");
  git(from, "commit", "-q", "-m", name);
  const dir = join(root, name);
  git(from, "worktree", "add", "-q", "--detach", dir);
  return dir;
}

function repository(dir) {
  git(root, "init", "-q", dir);
  write(join(dir, "apps/daemon-rs/Cargo.lock"), "");
  write(join(dir, "apps/daemon-rs/.gitignore"), "/bin/\n");
  write(join(dir, "apps/daemon-rs/same.rs"), "unchanged\n");
  write(join(dir, "deploy/install-rust.sh"), `RUST_VERSION=${VERSION}\n`);
}

function buildDaemon(dir, env = {}) {
  const result = spawnSync("bash", [join(DEPLOY, "build-daemon.sh"), dir], {
    encoding: "utf8",
    env: { ...process.env, DAEMON_BUILD_DIR: build, RUST_ROOT: join(root, "rust"), DAEMON_BUILD_MIN_FREE_MB: "0", ...env }
  });
  return { code: result.status, out: result.stdout, err: result.stderr };
}

const cargoCalls = () => readFileSync(join(root, "cargo-calls"), "utf8").trim().split("\n");

beforeEach(() => {
  root = realpathSync(mkdtempSync(join(tmpdir(), "orq-build-daemon-")));
  repo = join(root, "repo");
  build = join(root, "build");
  repository(repo);
  // main.rs is the daemon: a shell script here.
  write(
    join(root, "rust", VERSION, "bin/cargo"),
    `#!/bin/sh
echo "cwd=$PWD flags=\${RUSTFLAGS:-none} $*" >> "${root}/cargo-calls"
grep -q broken main.rs && exit 101
mkdir -p "$CARGO_TARGET_DIR/release" && cp main.rs "$CARGO_TARGET_DIR/release/orquester-daemon"
`,
    0o755
  );
});

afterEach(() => rmSync(root, { recursive: true, force: true }));

const daemon = (name) => `#!/bin/sh\necho "${name} assets $(cd "$(dirname "$0")/.." && pwd)/assets/"\n`;

test("each release gets its own daemon, compiled in one kept tree whose unchanged files stay as they were", () => {
  const one = release("one", daemon("one"));
  const first = buildDaemon(one, { RUSTFLAGS: "-Cdebuginfo=2" });
  assert.equal(first.code, 0, first.out + first.err);
  assert.equal(readFileSync(join(one, DAEMON), "utf8"), daemon("one"));
  const source = join(build, "src/apps/daemon-rs");
  assert.match(cargoCalls()[0], new RegExp(`^cwd=${source} flags=none build --release --locked `));
  const { mtimeMs, ino } = statSync(join(source, "same.rs"));

  // Something left in the kept tree does not reach the next build.
  write(join(source, "main.rs"), "edited\n");
  write(join(source, "extra.rs"), "");
  const two = release("two", daemon("two"));
  const second = buildDaemon(two);
  assert.equal(second.code, 0, second.out + second.err);
  assert.equal(readFileSync(join(two, DAEMON), "utf8"), daemon("two"));
  assert.equal(readFileSync(join(one, DAEMON), "utf8"), daemon("one"));
  assert.ok(!existsSync(join(source, "extra.rs")));
  const after = statSync(join(source, "same.rs"));
  assert.deepEqual([after.mtimeMs, after.ino], [mtimeMs, ino]);

  // The host's releases now belong to another git dir.
  const other = join(root, "other");
  repository(other);
  const three = release("three", daemon("three"), other);
  const third = buildDaemon(three);
  assert.equal(third.code, 0, third.out + third.err);
  assert.equal(readFileSync(join(three, DAEMON), "utf8"), daemon("three"));
});

test("a daemon that does not compile, does not run or does not find its release's files leaves nothing in the release", () => {
  const cases = {
    compile: ["broken\n", /cargo build failed/],
    run: ["#!/bin/sh\nexit 1\n", /does not run here/],
    files: ["#!/bin/sh\necho assets /elsewhere\n", /does not find this release's files/]
  };
  for (const [name, [source, message]] of Object.entries(cases)) {
    const dir = release(name, source);
    const result = buildDaemon(dir);
    assert.equal(result.code, 1, name);
    assert.match(result.err, message);
    assert.deepEqual(existsSync(join(dir, dirname(DAEMON))) ? readdirSync(join(dir, dirname(DAEMON))) : [], [], name);
  }
});

test("too little disk space or no toolchain is refused before anything is compiled", () => {
  const dir = release("one", daemon("one"));
  assert.match(buildDaemon(dir, { DAEMON_BUILD_MIN_FREE_MB: "999999999" }).err, /not enough disk space/);
  assert.match(buildDaemon(dir, { RUST_ROOT: join(root, "none") }).err, /run deploy\/install-rust\.sh/);
  assert.ok(!existsSync(join(root, "cargo-calls")));
});

test("the unit starts the live release's Rust daemon, and the TypeScript one when it has none or the host asks for it", () => {
  const live = join(root, "live");
  const node = join(root, "node");
  write(node, '#!/bin/sh\necho "node $*"\n', 0o755);
  const line = /^ExecStart=\/bin\/sh -c '(.*)'$/m.exec(readFileSync(join(DEPLOY, "orquester.service"), "utf8"))[1];
  const command = line.replaceAll("$$", "$").replaceAll("/opt/orquester/", `${live}/`).replaceAll("/usr/bin/node", node);
  const start = (env = {}) => spawnSync("/bin/sh", ["-c", command], { encoding: "utf8", env }).stdout.trim();
  const typescript = `node --import tsx ${live}/apps/daemon/src/cli.ts --appdir /var/lib/orquester`;

  assert.equal(start(), typescript);
  write(join(live, DAEMON), '#!/bin/sh\necho "rust $*"\n', 0o755);
  assert.equal(start(), "rust --appdir /var/lib/orquester");
  assert.equal(start({ ORQUESTER_DAEMON_RUNTIME: "node" }), typescript);
});
