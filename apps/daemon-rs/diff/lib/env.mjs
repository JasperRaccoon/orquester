// The world a daemon under test sees: a private bin dir, a HOME, a TMPDIR and an environment made
// from nothing. Nothing is inherited from the harness's own environment.
import { chmodSync, existsSync, mkdirSync, readFileSync, realpathSync, symlinkSync, writeFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { join } from "node:path";
import { BASE, DIFF_DIR, TSX_CACHE } from "./paths.mjs";

const SYSTEM_DIRS = ["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/** Everything the daemon, git and the test shells call. No tailscale, docker, systemctl, sudo, pkill, npm, curl. */
const TOOLS = `git ssh-keygen sh bash env tar gzip gunzip zip bsdtar rg grep sed awk find xargs which
cat cp mv rm mkdir rmdir ls ln touch chmod readlink realpath stat id uname hostname tee dirname basename seq mktemp
head tail wc sort uniq tr cut date sleep true false printf echo test [ pwd whoami nproc nohup stty tty od base64
sha256sum md5sum ps du df timeout setsid less diff cmp getent locale`.split(/\s+/);

const find = (tool) => SYSTEM_DIRS.map((dir) => join(dir, tool)).find((path) => existsSync(path));

/** Builds (once per source change) the LD_PRELOAD guard; the harness refuses to run without it. */
export function buildGuard() {
  const source = join(DIFF_DIR, "lib", "netguard.c");
  const target = join(BASE, "netguard.so");
  const stamp = `${target}.source`;
  const text = readFileSync(source, "utf8");
  if (existsSync(target) && existsSync(stamp) && readFileSync(stamp, "utf8") === text) return target;
  const staged = `${target}.${process.pid}`;
  execFileSync("/usr/bin/cc", ["-shared", "-fPIC", "-O2", "-Wall", "-Werror", "-o", staged, source, "-ldl"], { stdio: "inherit" });
  execFileSync("/bin/mv", [staged, target]);
  writeFileSync(stamp, text);
  return target;
}

/** The clock tick now: a process started before it is not ours, and the guard refuses to signal it. */
export function currentTicks() {
  const stat = readFileSync("/proc/self/stat", "utf8");
  return Number(stat.slice(stat.lastIndexOf(")") + 2).split(" ")[19]);
}

/**
 * One side's directories below `root` and its environment.
 * What a scenario's world has: `{ without: ["tmux"], tools: ["Xvnc"], fakes: ["claude"] }`.
 */
export function createWorld(root, { without = [], tools = [], fakes = [], extraEnv = {} } = {}, guard) {
  const dirs = { root, bin: join(root, "bin"), home: join(root, "home"), tmp: join(root, "tmp"), appdir: join(root, "app") };
  for (const dir of Object.values(dirs)) mkdirSync(dir, { recursive: true, mode: 0o700 });
  mkdirSync(TSX_CACHE, { recursive: true });
  if (!existsSync(join(dirs.tmp, `tsx-${process.getuid()}`))) symlinkSync(TSX_CACHE, join(dirs.tmp, `tsx-${process.getuid()}`));

  const link = (name, target) => {
    if (!existsSync(join(dirs.bin, name))) symlinkSync(target, join(dirs.bin, name));
  };
  link("node", realpathSync(process.execPath));
  for (const tool of [...TOOLS, "tmux", ...tools]) {
    if (without.includes(tool)) continue;
    const path = find(tool);
    if (path) link(tool, path);
  }
  for (const fake of fakes) installFake(dirs.bin, fake, dirs.root);

  writeFileSync(
    join(dirs.home, ".gitconfig"),
    "[user]\n\tname = Diff Harness\n\temail = diff@example.invalid\n[init]\n\tdefaultBranch = main\n[commit]\n\tgpgsign = false\n[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n"
  );
  writeFileSync(join(dirs.home, ".bashrc"), "PS1='$ '\nunset HISTFILE\n");
  writeFileSync(join(dirs.home, ".profile"), ". ~/.bashrc\n");

  const env = {
    HOME: dirs.home,
    PATH: dirs.bin,
    TMPDIR: dirs.tmp,
    USER: "differ",
    LOGNAME: "differ",
    SHELL: "/bin/bash",
    LANG: "C.UTF-8",
    TZ: "UTC",
    TERM: "xterm-256color",
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_TERMINAL_PROMPT: "0",
    // The second layer under the guard: anything that honours a proxy meets a closed port.
    HTTP_PROXY: "http://127.0.0.1:9",
    HTTPS_PROXY: "http://127.0.0.1:9",
    NO_PROXY: "127.0.0.1,localhost,::1",
    LD_PRELOAD: guard.library,
    DIFF_GUARD_ROOT: dirs.root,
    DIFF_GUARD_LOG: join(dirs.root, "guard.log"),
    DIFF_GUARD_PIDS: join(dirs.root, "pids"),
    DIFF_GUARD_TICKS: String(guard.ticks),
    ...extraEnv
  };
  return { ...dirs, env };
}

/** A fake agent CLI: a shell script on the private PATH that runs `fakes/<name>.mjs` with node. */
export function installFake(bin, name, root) {
  const file = join(bin, name);
  const node = realpathSync(process.execPath);
  writeFileSync(file, `#!/bin/sh\nDIFF_FAKE_STATE='${join(root, "fake")}' exec '${node}' '${join(DIFF_DIR, "fakes", `${name}.mjs`)}' "$@"\n`);
  chmodSync(file, 0o755);
  mkdirSync(join(root, "fake"), { recursive: true });
}
