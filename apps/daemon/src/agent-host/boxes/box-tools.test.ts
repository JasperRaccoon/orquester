import assert from "node:assert/strict";
import { chmod, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";

import { localBoxConnection } from "../../boxes/testing.ts";
import { boxLoginPath, ensureBoxAgentCli } from "./box-tools.ts";
import { BoxLaunchError } from "./errors.ts";
import { createAgentHostBoxes } from "./index.ts";
import { hideHostBinDirs, recordingSync, recordingTokens } from "./testing.ts";

/**
 * A "box" with neither Node.js nor npm: its login PATH holds only stubs (with this machine's npm
 * out of reach), and its `mise` puts an `npm` in the shims dir (one whose `install` drops the CLI
 * under the prefix), or fails with `miseError`.
 */
async function boxWithoutNpm(t: TestContext, options: { miseError?: string } = {}) {
  const home = await mkdtemp(join(tmpdir(), "box-tools-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const stubs = join(home, "stubs");
  const shims = join(home, ".local", "share", "mise", "shims");
  const miseBin = join(home, ".local", "bin");
  await mkdir(stubs);
  await mkdir(shims, { recursive: true });
  await mkdir(miseBin, { recursive: true });
  const log = join(home, "calls.log");
  await writeFile(log, "");
  const write = async (path: string, body: string): Promise<void> => {
    await writeFile(path, `#!/bin/sh\n${body}\n`);
    await chmod(path, 0o755);
  };
  await symlink("/bin/grep", join(stubs, "grep"));
  await symlink("/usr/bin/env", join(stubs, "env"));
  await write(join(home, "sh"), `printf "%s" "${stubs}"`);
  await write(join(stubs, "id"), "echo 0");
  await write(join(stubs, "apt-get"), `echo "apt-get $*" >> "${log}"`);
  await write(
    join(home, "npm-stub"),
    '[ "$1" = install ] || exit 0\n/bin/mkdir -p "$NPM_CONFIG_PREFIX/bin"\nprintf "#!/bin/sh\\n" > "$NPM_CONFIG_PREFIX/bin/codex"\n/bin/chmod +x "$NPM_CONFIG_PREFIX/bin/codex"'
  );
  const install = `/bin/cp "${join(home, "npm-stub")}" "${shims}/npm"; /bin/cp "${join(home, "npm-stub")}" "${shims}/node"`;
  await write(join(miseBin, "mise"), `echo "mise $*" >> "${log}"\n${options.miseError !== undefined ? `echo '${options.miseError}' >&2; exit 1` : install}`);
  const connection = localBoxConnection({ sys: { os: "linux", home, shell: join(home, "sh"), agentPath: "/opt/orq-agent" } });
  const exec = connection.exec.bind(connection);
  connection.exec = (exe) => exec({ ...exe, env: { ...exe.env, HOME: home } });
  hideHostBinDirs(connection);
  return { connection, log, path: `${stubs}:${shims}`, target: join(home, ".npm-global", "bin", "codex") };
}

test("a CLI that installs with npm, in a box without npm: Node.js goes in first, then the CLI", async (t) => {
  const box = await boxWithoutNpm(t);
  const progress: string[] = [];
  const found = await ensureBoxAgentCli(box.connection, "codex", { path: box.path, onProgress: (line) => progress.push(line) });
  assert.equal(found.bin, box.target);
  assert.equal(found.installed, true);
  const calls = await readFile(box.log, "utf8");
  assert.match(calls, /^mise use -g node@lts$/m);
  assert.doesNotMatch(calls, /apt-get/, "system packages are not asked for");
  assert.ok(progress.some((line) => /Node\.js/.test(line)));
});

/** The box service of an agent host whose only box is `box`. */
function boxesOf(box: Awaited<ReturnType<typeof boxWithoutNpm>>) {
  return createAgentHostBoxes({
    appdir: join(box.connection.sys.home, "appdir"),
    connector: () => box.connection,
    tokens: recordingTokens({ accessToken: "t", expiresAt: null }),
    sync: recordingSync(),
    logger: { debug: () => undefined, info: () => undefined, warn: () => undefined, error: () => undefined }
  });
}

/** `box` as a thread names it. */
const threadBox = ({ connection }: Awaited<ReturnType<typeof boxWithoutNpm>>) => ({
  boxId: connection.boxId,
  socketPath: "/unused",
  sys: connection.sys,
  paths: connection.paths,
  tooling: { pathPrepend: [], env: {}, nodeRequire: [] },
  systemPackages: true
});

/** A Codex chat launched in `box`. */
function launchCodex(box: Awaited<ReturnType<typeof boxWithoutNpm>>) {
  return boxesOf(box).launch({
    threadId: "t1",
    agent: "codex",
    box: threadBox(box),
    home: { kind: "account", accountId: "a", path: "/accounts/codex/a/home" },
    cwd: "/w/p"
  });
}

/** The first command of `box` that has `arg` among its arguments runs `script` instead. Returns how often such a command ran. */
function replaceFirst(box: Awaited<ReturnType<typeof boxWithoutNpm>>, arg: string, script: string): () => number {
  const exec = box.connection.exec.bind(box.connection);
  let runs = 0;
  box.connection.exec = (exe) => {
    if (exe.args?.includes(arg) !== true) return exec(exe);
    runs += 1;
    return exec(runs === 1 ? { ...exe, command: "/bin/sh", args: ["-c", script] } : exe);
  };
  return () => runs;
}

test("a chat's launch in a box whose system is Orquester's to change: the Node.js install gets libatomic too", async (t) => {
  const box = await boxWithoutNpm(t);
  const launch = await launchCodex(box);
  assert.equal(launch.bin, box.target);
  assert.match(await readFile(box.log, "utf8"), /^apt-get install .*libatomic1$/m);
});

test("a link that drops while the agent CLI is looked up runs the launch again: the CLI the box has is not installed over", async (t) => {
  for (const arg of ["-lc", 'command -v "$1"']) {
    const box = await boxWithoutNpm(t);
    const codex = join(box.connection.sys.home, "stubs", "codex");
    await writeFile(codex, "#!/bin/sh\n", { mode: 0o755 });
    // A dropped link ends a command that is not detached as SIGHUP.
    replaceFirst(box, arg, "kill -HUP $$");
    assert.equal((await launchCodex(box)).bin, codex);
    assert.equal(await readFile(box.log, "utf8"), "");
  }
});

test("a login PATH probe that failed is asked again by the next chat, and one that answered is kept", async (t) => {
  const box = await boxWithoutNpm(t);
  const stubs = join(box.connection.sys.home, "stubs");
  const probes = replaceFirst(box, "-lc", "exit 1");
  assert.ok(!(await boxLoginPath(box.connection)).split(":").includes(stubs));
  assert.ok((await boxLoginPath(box.connection)).split(":").includes(stubs));
  await boxLoginPath(box.connection);
  assert.equal(probes(), 2);
});

test("a login PATH probe that fails after one that answered keeps what the box reported", async (t) => {
  const box = await boxWithoutNpm(t);
  const reported = await boxLoginPath(box.connection);
  const probes = replaceFirst(box, "-lc", "exit 1");
  assert.equal(await boxLoginPath(box.connection, { refresh: true }), reported);
  await boxLoginPath(box.connection);
  assert.equal(probes(), 2, "the failed probe is asked again");
});

test("a box's git takes the login PATH a later probe reports, after one that failed", async (t) => {
  const box = await boxWithoutNpm(t);
  const { home } = box.connection.sys;
  await writeFile(join(home, "stubs", "git"), "#!/bin/sh\necho own git\n", { mode: 0o755 });
  replaceFirst(box, "-lc", "exit 1");
  const boxes = boxesOf(box);
  await boxes.gitRunner(threadBox(box));
  // The next git command asks for the PATH again, without waiting for it.
  await boxes.gitRunner(threadBox(box));
  await boxLoginPath(box.connection);
  const git = await boxes.gitRunner(threadBox(box));
  assert.equal((await git.run({ operation: "version", cwd: home, args: ["--version"] })).stdout, "own git\n");
});

test("a lookup of the agent CLI that takes too long is the box's error: nothing is installed", async (t) => {
  const box = await boxWithoutNpm(t);
  replaceFirst(box, 'command -v "$1"', "exec /bin/sleep 600");
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const refused = assert.rejects(
    ensureBoxAgentCli(box.connection, "codex", { path: box.path }),
    (error: unknown) => error instanceof BoxLaunchError && error.code === "BOX_UNAVAILABLE" && /timed out/.test(error.message)
  );
  t.mock.timers.tick(30_000);
  await refused;
  assert.equal(await readFile(box.log, "utf8"), "");
});

test("Node.js that cannot be installed is the chat's error, with its cause rather than npm's absence", async (t) => {
  const box = await boxWithoutNpm(t, { miseError: "node: error while loading shared libraries: libfoo.so.1" });
  await assert.rejects(
    ensureBoxAgentCli(box.connection, "codex", { path: box.path }),
    (error: unknown) =>
      error instanceof BoxLaunchError &&
      error.code === "BOX_CLI_INSTALL_FAILED" &&
      /installing Node\.js in the box failed/.test(error.message) &&
      /libfoo\.so\.1/.test(error.message) &&
      !/not found/.test(error.message)
  );
});
