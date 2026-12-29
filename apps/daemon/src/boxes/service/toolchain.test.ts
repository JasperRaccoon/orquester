import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { type TestContext } from "node:test";

import { boxGitConfigCommands } from "./git-setup.ts";
import { boxSwapGiB, gitClientScript, nodeScript, planToolchain, swapScript, type ToolchainInput } from "./toolchain.ts";

function plan(files: Record<string, string>, extra: Partial<ToolchainInput> = {}) {
  return planToolchain({
    os: "linux",
    docker: false,
    projectDir: "/w/acme/app",
    present: new Set(Object.keys(files)),
    contents: files,
    ...extra
  });
}

test("a devcontainer with working Docker wins; without Docker the repo installs natively", () => {
  const files = { ".devcontainer/devcontainer.json": "{}", "package-lock.json": "{}" };
  const docker = plan(files, { docker: true });
  assert.equal(docker.mode, "devcontainer");
  assert.match(docker.commands[0]!.script, /npx -y @devcontainers\/cli up --workspace-folder '\/w\/acme\/app'/);
  const native = plan(files);
  assert.equal(native.mode, "native");
  assert.deepEqual(
    native.commands.map((command) => command.label),
    ["npm ci"]
  );
  assert.match(native.notes.join("\n"), /Docker does not work/);
});

test("version files go through mise, packageManager through corepack, then the lockfile's install", () => {
  const result = plan({
    ".nvmrc": "v20.11.1\n",
    ".python-version": "3.12.4\n",
    "go.mod": "module x\n\ngo 1.22\n\ntoolchain go1.22.5\n",
    "package.json": JSON.stringify({ packageManager: "pnpm@9.1.0" }),
    "pnpm-lock.yaml": "",
    "uv.lock": "",
    "Cargo.toml": ""
  });
  assert.deepEqual(
    result.commands.map((command) => command.label),
    [
      "install mise",
      "mise use -g node@20.11.1 python@3.12.4 go@1.22.5",
      "corepack enable",
      "pnpm install --frozen-lockfile",
      "uv sync --frozen",
      "cargo fetch",
      "go mod download"
    ]
  );
  for (const command of result.commands) assert.match(command.script, /^export PATH=/);
});

test("a repo's own mise config is trusted and installed; odd versions are ignored with a note", () => {
  const result = plan({ "mise.toml": "[tools]\nnode = '22'\n", ".node-version": "$(rm -rf /)\n" });
  assert.deepEqual(
    result.commands.map((command) => command.label),
    ["install mise", "mise install"]
  );
  assert.match(result.notes.join("\n"), /Ignored the version in \.node-version/);
});

test("an .nvmrc that names an LTS line installs that line; one no build knows is ignored with a note", () => {
  const labels = (nvmrc: string) => plan({ ".nvmrc": nvmrc }).commands.map((command) => command.label);
  assert.deepEqual(labels("lts/iron\n"), ["install mise", "mise use -g node@20"]);
  assert.deepEqual(labels("lts/Jod\n"), ["install mise", "mise use -g node@22"]);
  assert.deepEqual(labels("lts/*\n"), ["install mise", "mise use -g node@lts"]);
  assert.deepEqual(labels("lts-lithium\n"), ["install mise", "mise use -g node@26"]);
  assert.deepEqual(labels("lts-latest\n"), ["install mise", "mise use -g node@lts"]);
  for (const nvmrc of ["lts/nosuchline\n", "lts-nosuchline\n"]) {
    const unknown = plan({ ".nvmrc": nvmrc });
    assert.equal(unknown.mode, "none");
    assert.match(unknown.notes.join("\n"), /Ignored the version in \.nvmrc/);
  }
});

test("nothing to do, and Windows, are reported as such", () => {
  assert.equal(plan({ "README.md": "" }).mode, "none");
  assert.equal(plan({ "package.json": "{}" }).notes[0], "package.json has no lockfile: skipped the JavaScript install.");
  assert.equal(plan({ "package-lock.json": "" }, { os: "win32" }).mode, "unsupported");
});

test("the box's git is SSH only: no credential helper, the daemon's known_hosts, the URL rewrites and the workspace identity", () => {
  const entries = [{ key: "url.git@github.com:.insteadOf", value: "https://github.com/" }];
  const commands = boxGitConfigCommands({
    os: "linux",
    knownHostsPath: "/root/.ssh/orquester_known_hosts",
    strictHostKeys: true,
    entries,
    identity: { name: "Octo Cat", email: "octo@example.com" }
  });
  assert.deepEqual(commands, [
    { args: ["config", "--global", "--unset-all", "credential.helper"], mayBeMissing: true },
    { args: ["config", "--global", "--add", "credential.helper", ""] },
    { args: ["config", "--global", "core.sshCommand", "ssh -o UserKnownHostsFile='/root/.ssh/orquester_known_hosts' -o StrictHostKeyChecking=yes"] },
    { args: ["config", "--global", "--unset-all", "url.git@github.com:.insteadOf"], mayBeMissing: true },
    { args: ["config", "--global", "--add", "url.git@github.com:.insteadOf", "https://github.com/"] },
    { args: ["config", "--global", "user.name", "Octo Cat"] },
    { args: ["config", "--global", "user.email", "octo@example.com"] }
  ]);
  const windows = boxGitConfigCommands({ os: "win32", knownHostsPath: "C:\\Users\\a\\.ssh\\k", strictHostKeys: false, entries: [], identity: null });
  assert.equal(windows[2]!.args[3], 'ssh -o UserKnownHostsFile="C:/Users/a/.ssh/k" -o StrictHostKeyChecking=accept-new');
  assert.equal(windows.length, 3, "no rewrites and no identity without a git account");
});

/** An executable `sh` stub `name` in `dir`. */
async function stub(dir: string, name: string, body: string): Promise<void> {
  await writeFile(join(dir, name), `#!/bin/sh\n${body}\n`);
  await chmod(join(dir, name), 0o755);
}

/** Runs `script` with only `env` as its environment: its exit code, and what it printed on both streams. */
function runScript(script: string, env: Record<string, string>): Promise<{ code: number; out: string }> {
  return new Promise((resolve) => {
    execFile("/bin/sh", ["-c", script], { env }, (error, stdout, stderr) => {
      const code = error ? (typeof error.code === "number" ? error.code : 1) : 0;
      resolve({ code, out: `${stdout}${stderr}` });
    });
  });
}

/**
 * A PATH holding only stub commands: `id` reports `uid`, `sudo -n` runs its command, and `apt-get`
 * logs its calls and (unless `install` fails) puts `git` and `ssh` on the PATH.
 */
async function gitStubs(t: TestContext, options: { uid: number; sudo: boolean; aptGet: boolean; installFails?: boolean }): Promise<{ bin: string; log: string }> {
  const bin = await mkdtemp(join(tmpdir(), "orq-git-stubs-"));
  t.after(() => rm(bin, { recursive: true, force: true }));
  const log = join(bin, "calls.log");
  await symlink("/usr/bin/env", join(bin, "env"));
  await stub(bin, "true", "exit 0");
  await stub(bin, "id", `echo ${options.uid}`);
  if (options.sudo) await stub(bin, "sudo", '[ "$1" = -n ] && shift; exec "$@"');
  if (options.aptGet) {
    // A successful install drops `git` and `ssh` stubs next to it, as a real one puts them on PATH.
    const install = options.installFails ? "exit 100" : `for tool in git ssh; do /usr/bin/printf '#!/bin/sh\\n' > "${bin}/$tool"; /usr/bin/chmod 755 "${bin}/$tool"; done`;
    await stub(bin, "apt-get", `echo "apt-get $*" >> "${log}"\n[ "$1" = install ] || exit 0\n${install}`);
  }
  return { bin, log };
}

function runGitClientScript(bin: string): Promise<{ code: number; out: string }> {
  return runScript(gitClientScript(), { PATH: bin });
}

test("git and ssh missing: root installs them with apt (no recommends) and the script succeeds", async (t) => {
  const { bin, log } = await gitStubs(t, { uid: 0, sudo: false, aptGet: true });
  const { code, out } = await runGitClientScript(bin);
  assert.equal(code, 0, out);
  assert.match(out, /Installing git and the SSH client/);
  assert.match(await readFile(log, "utf8"), /^apt-get install -y -q --no-install-recommends git openssh-client$/m);
});

test("a non-root user installs git through sudo -n; without sudo the script says why it cannot", async (t) => {
  const withSudo = await gitStubs(t, { uid: 1000, sudo: true, aptGet: true });
  assert.equal((await runGitClientScript(withSudo.bin)).code, 0);
  const without = await gitStubs(t, { uid: 1000, sudo: false, aptGet: true });
  const { code, out } = await runGitClientScript(without.bin);
  assert.equal(code, 1);
  assert.match(out, /no root access/);
});

test("a stopped setup script ends what it runs through sudo, and what it pipes there arrives", async (t) => {
  const { bin } = await gitStubs(t, { uid: 1000, sudo: true, aptGet: false });
  await stub(bin, "apt-get", "echo started; (/bin/sleep 3; echo survived)");
  const child = spawn("/bin/sh", ["-c", gitClientScript()], { env: { PATH: bin }, detached: true, stdio: ["ignore", "pipe", "ignore"] });
  let out = "";
  child.stdout.on("data", (chunk: Buffer) => {
    out += chunk.toString();
    if (out.endsWith("started\n")) child.kill("SIGTERM");
  });
  // stdout closes only once nothing the script started holds it.
  await once(child, "close");
  assert.match(out, /started\n$/);

  const { dir, bin: swapBin } = await swapStubs(t, { uid: 1000, availKiB: 100 * 1024 * 1024 });
  await stub(swapBin, "true", "exit 0");
  await stub(swapBin, "sudo", 'shift; exec "$@"');
  const swapped = await runSwapScript(dir, swapBin);
  assert.equal(swapped.code, 0, swapped.out);
  assert.equal(await readFile(join(dir, "fstab"), "utf8"), `${dir}/swapfile none swap sw 0 0\n`);
});

test("a failed install refreshes the package lists, retries, then fails with a message; no package manager fails too", async (t) => {
  const failing = await gitStubs(t, { uid: 0, sudo: false, aptGet: true, installFails: true });
  const failed = await runGitClientScript(failing.bin);
  assert.equal(failed.code, 1);
  assert.match(failed.out, /Installing git and the SSH client failed/);
  assert.deepEqual((await readFile(failing.log, "utf8")).trim().split("\n").map((line) => line.split(" ")[1]), ["install", "update", "install"]);
  const none = await gitStubs(t, { uid: 0, sudo: false, aptGet: false });
  const missing = await runGitClientScript(none.bin);
  assert.equal(missing.code, 1);
  assert.match(missing.out, /no known package manager/);
});

/**
 * A home and a PATH of stubs for {@link nodeScript}: `grep`, and `mise` (logging its calls), whose
 * `use -g node@lts` puts `node` and `npm` stubs in its shims dir. `node: true` puts them on PATH first.
 */
async function nodeStubs(
  t: TestContext,
  options: { node: boolean; miseFails?: boolean; miseNeedsLibatomic?: boolean; aptFails?: boolean }
): Promise<{ home: string; bin: string; log: string }> {
  const home = await mkdtemp(join(tmpdir(), "orq-node-home-"));
  t.after(() => rm(home, { recursive: true, force: true }));
  const bin = join(home, "stubs");
  await mkdir(bin);
  const log = join(home, "mise.log");
  await symlink("/bin/grep", join(bin, "grep"));
  const shims = join(home, ".local", "share", "mise", "shims");
  await symlink("/usr/bin/env", join(bin, "env"));
  const libatomic = join(home, "libatomic-installed");
  await stub(bin, "id", "echo 0");
  await stub(bin, "apt-get", `echo "apt-get $*" >> "${log}"\n${options.aptFails ? "exit 100" : `[ "$1" != install ] || : > "${libatomic}"`}`);
  const install = options.miseFails
    ? "exit 1"
    : `${options.miseNeedsLibatomic ? `[ -e "${libatomic}" ] || exit 127; ` : ""}/bin/mkdir -p "${shims}"; for tool in node npm; do /usr/bin/printf '#!/bin/sh\\n' > "${shims}/$tool"; /bin/chmod 755 "${shims}/$tool"; done`;
  await stub(bin, "mise", `echo "mise $*" >> "${log}"\n${install}`);
  if (options.node) for (const tool of ["node", "npm"]) await stub(bin, tool, "exit 0");
  return { home, bin, log };
}

function runNodeScript(home: string, bin: string, systemPackages = false): Promise<{ code: number; out: string }> {
  return runScript(nodeScript({ systemPackages }), { HOME: home, PATH: bin });
}

test("Node.js already on PATH: the node script changes nothing", async (t) => {
  const { home, bin, log } = await nodeStubs(t, { node: true });
  const { code, out } = await runNodeScript(home, bin);
  assert.equal(code, 0, out);
  assert.match(out, /Node\.js is installed/);
  await assert.rejects(readFile(log, "utf8"), "mise is never called");
  await assert.rejects(readFile(join(home, ".profile"), "utf8"));
});

test("no Node.js: mise installs the LTS globally and the profiles get its shims and npm's global bin, once; the package manager is left alone", async (t) => {
  const { home, bin, log } = await nodeStubs(t, { node: false });
  const first = await runNodeScript(home, bin);
  assert.equal(first.code, 0, first.out);
  assert.match(first.out, /Installing Node\.js LTS with mise/);
  assert.equal(await readFile(log, "utf8"), "mise use -g node@lts\n");
  // A second run finds the shims and leaves the profiles as they are.
  assert.equal((await runNodeScript(home, bin)).code, 0);
  for (const file of [".profile", ".bashrc", ".zshrc"]) {
    const profile = await readFile(join(home, file), "utf8");
    assert.equal(profile.match(/\.local\/share\/mise\/shims/g)?.length, 1, file);
    assert.equal(profile.match(/\.npm-global\/bin/g)?.length, 1, file);
  }
});

test("no Node.js where system packages may be installed: libatomic goes in first, as Node.js cannot start without it", async (t) => {
  const { home, bin, log } = await nodeStubs(t, { node: false, miseNeedsLibatomic: true });
  const { code, out } = await runNodeScript(home, bin, true);
  assert.equal(code, 0, out);
  assert.match(await readFile(log, "utf8"), /^apt-get install .*libatomic1$/m);
});

test("libatomic that cannot be installed does not stop the Node.js install: an image may have it already", async (t) => {
  const { home, bin, log } = await nodeStubs(t, { node: false, aptFails: true });
  const { code, out } = await runNodeScript(home, bin, true);
  assert.equal(code, 0, out);
  assert.match(await readFile(log, "utf8"), /^mise use -g node@lts$/m);
});

test("a Node.js without corepack gets it from npm, and pnpm is on the PATH of the install after it", async (t) => {
  const { home, bin, log } = await nodeStubs(t, { node: true });
  await symlink("/bin/mkdir", join(bin, "mkdir"));
  // npm puts corepack in its prefix; corepack puts pnpm in the install directory it is given.
  await stub(bin, "pnpm.src", `echo "pnpm $*" >> "${log}"`);
  await stub(bin, "corepack.src", `[ "$1" != enable ] || /bin/cp "${bin}/pnpm.src" "$3/pnpm"`);
  await stub(bin, "npm", `echo "npm $1 $2" >> "${log}"\n/bin/cp "${bin}/corepack.src" "$HOME/.npm-global/bin/corepack"`);
  for (const command of plan({ "pnpm-lock.yaml": "" }).commands) {
    const { code, out } = await runScript(command.script, { HOME: home, PATH: bin });
    assert.equal(code, 0, `${command.label}: ${out}`);
  }
  assert.equal(await readFile(log, "utf8"), "npm install -g\npnpm install --frozen-lockfile\n");
});

test("a failed Node.js install fails the node script", async (t) => {
  const { home, bin } = await nodeStubs(t, { node: false, miseFails: true });
  assert.notEqual((await runNodeScript(home, bin)).code, 0);
});

/**
 * A dir for {@link swapScript}: its swapfile and fstab, and a PATH of stubs — `id` reports `uid`,
 * `df` reports `availKiB` free, `swapon` lists the swap once one was turned on (logging its calls),
 * `fallocate` and `mkswap` log theirs; the rest are the real tools.
 */
async function swapStubs(t: TestContext, options: { uid: number; availKiB: number }): Promise<{ dir: string; bin: string; log: string }> {
  const dir = await mkdtemp(join(tmpdir(), "orq-swap-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const bin = join(dir, "stubs");
  await mkdir(bin);
  const log = join(dir, "calls.log");
  const on = join(dir, "swap-on");
  for (const tool of ["awk", "chmod", "dirname", "grep", "rm", "tee"]) {
    const found = ["/usr/bin", "/bin"].map((d) => join(d, tool));
    await symlink(found.find((f) => existsSync(f))!, join(bin, tool));
  }
  await stub(bin, "id", `echo ${options.uid}`);
  await stub(bin, "df", `echo 'Filesystem 1024-blocks Used Available Capacity Mounted'; echo "/dev/sda1 100 0 ${options.availKiB} 0% /"`);
  await stub(bin, "swapon", `echo "swapon $*" >> "${log}"\nif [ "$1" = --noheadings ]; then [ -e "${on}" ] && echo "${dir}/swapfile file 8G 0B -2"; exit 0; fi\n: > "${on}"`);
  await stub(bin, "fallocate", `echo "fallocate $*" >> "${log}"\n: > "$3"`);
  await stub(bin, "mkswap", `echo "mkswap $*" >> "${log}"`);
  return { dir, bin, log };
}

function runSwapScript(dir: string, bin: string): Promise<{ code: number; out: string }> {
  return runScript(swapScript(8, join(dir, "swapfile"), join(dir, "fstab")), { PATH: bin });
}

test("a box without swap gets a swapfile, listed in fstab once; a box with swap is left alone", async (t) => {
  const { dir, bin, log } = await swapStubs(t, { uid: 0, availKiB: 100 * 1024 * 1024 });
  const first = await runSwapScript(dir, bin);
  assert.equal(first.code, 0, first.out);
  assert.equal((await stat(join(dir, "swapfile"))).mode & 0o777, 0o600);
  const calls = (await readFile(log, "utf8")).trim().split("\n");
  assert.deepEqual(calls.filter((call) => !call.startsWith("swapon --noheadings")), [`fallocate -l 8G ${dir}/swapfile`, `mkswap ${dir}/swapfile`, `swapon ${dir}/swapfile`]);
  assert.equal(await readFile(join(dir, "fstab"), "utf8"), `${dir}/swapfile none swap sw 0 0\n`);
  const again = await runSwapScript(dir, bin);
  assert.equal(again.code, 0, again.out);
  assert.equal((await readFile(log, "utf8")).match(/^fallocate /gm)?.length, 1, "existing swap is not allocated again");
  assert.equal(await readFile(join(dir, "fstab"), "utf8"), `${dir}/swapfile none swap sw 0 0\n`);
});

test("no root access or too little disk skips swap successfully without changing files", async (t) => {
  const user = await swapStubs(t, { uid: 1000, availKiB: 100 * 1024 * 1024 });
  const skipped = await runSwapScript(user.dir, user.bin);
  assert.equal(skipped.code, 0);
  await assert.rejects(readFile(join(user.dir, "swapfile")), { code: "ENOENT" });
  await assert.rejects(readFile(join(user.dir, "fstab")), { code: "ENOENT" });
  const small = await swapStubs(t, { uid: 0, availKiB: 20 * 1024 * 1024 });
  const tight = await runSwapScript(small.dir, small.bin);
  assert.equal(tight.code, 0);
  await assert.rejects(readFile(join(small.dir, "swapfile")), { code: "ENOENT" });
  await assert.rejects(readFile(join(small.dir, "fstab")), { code: "ENOENT" });
});

test("a box's swap is its memory, from 1 to 8 GiB", () => {
  assert.equal(boxSwapGiB(512 * 1024 ** 2), 1);
  assert.equal(boxSwapGiB(7.56 * 1024 ** 3), 8);
  assert.equal(boxSwapGiB(4 * 1024 ** 3), 4);
  assert.equal(boxSwapGiB(64 * 1024 ** 3), 8);
});
