import assert from "node:assert/strict";
import { once } from "node:events";
import { watch } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { delimiter, dirname, join } from "node:path";
import test from "node:test";
import { AgentProfileError } from "../errors.ts";
import {
  buildAgentCliEnv,
  redactCliOutput,
  runAgentCli,
  runAgentCliOrThrow
} from "./cli-runner.ts";

/**
 * A fake agent CLI: `#!/usr/bin/env node` plus `body`, executable. It gets
 * `process.argv.slice(2)` as `args`.
 */
async function fakeCli(t: test.TestContext, body: string): Promise<string> {
  const dir = await realpath(await mkdtemp(join(tmpdir(), "orquester-profile-cli-")));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const bin = join(dir, "fake-agent");
  await writeFile(bin, `#!/usr/bin/env node\nconst args = process.argv.slice(2);\n${body}\n`);
  await chmod(bin, 0o755);
  return bin;
}

/** Sets process env vars for one test; restored after it. */
function withProcessEnv(t: test.TestContext, vars: Record<string, string>): void {
  const before = new Map(Object.keys(vars).map((key) => [key, process.env[key]]));
  Object.assign(process.env, vars);
  t.after(() => {
    for (const [key, value] of before) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
  });
}

test("exit code, stdout and stderr come back; argv reaches the CLI verbatim with no shell", async (t) => {
  const bin = await fakeCli(
    t,
    `process.stdout.write(JSON.stringify(args)); process.stderr.write("warn\\n"); process.exit(Number(args[0]));`
  );
  const tricky = ["3", "$(whoami)", "a b; rm -rf /", "'\"`"];
  const result = await runAgentCli({ bin, args: tricky, timeoutMs: 10_000 });
  assert.equal(result.code, 3);
  assert.equal(result.signal, null);
  assert.equal(result.timedOut, false);
  assert.deepEqual(JSON.parse(result.stdout), tricky);
  assert.equal(result.stderr, "warn\n");

  const ok = await runAgentCli({ bin, args: ["0"], timeoutMs: 10_000 });
  assert.equal(ok.code, 0);
});

test("the CLI's stdin is empty", async (t) => {
  const bin = await fakeCli(
    t,
    `let data = ""; process.stdin.on("data", (c) => (data += c)); process.stdin.on("end", () => process.stdout.write("[" + data + "]"));`
  );
  assert.equal((await runAgentCli({ bin, args: [], timeoutMs: 10_000 })).stdout, "[]");
});

test("the child's env is built explicitly: agent homes, ORQUESTER_* and NODE_OPTIONS never leak", async (t) => {
  withProcessEnv(t, {
    ORQUESTER_HTTP_PASSWORD: "hunter2-secret",
    CLAUDE_CONFIG_DIR: "/somewhere/.claude-account",
    CODEX_HOME: "/somewhere/.codex-account",
    GROK_HOME: "/somewhere/.grok-account",
    OPENCODE_CONFIG_DIR: "/somewhere/.opencode-account",
    NODE_OPTIONS: "--no-warnings",
    SOME_RANDOM_TOKEN: "abc",
    HTTPS_PROXY: "http://proxy.local:3128"
  });
  const bin = await fakeCli(t, `process.stdout.write(JSON.stringify(process.env));`);
  const result = await runAgentCli({ bin, args: [], timeoutMs: 10_000, env: { CODEX_HOME: "/var/lib/orquester/.codex" } });
  const env = JSON.parse(result.stdout) as Record<string, string>;
  for (const key of ["ORQUESTER_HTTP_PASSWORD", "CLAUDE_CONFIG_DIR", "GROK_HOME", "OPENCODE_CONFIG_DIR", "NODE_OPTIONS", "SOME_RANDOM_TOKEN"]) {
    assert.equal(env[key], undefined, key);
  }
  assert.equal(env.CODEX_HOME, "/var/lib/orquester/.codex", "an explicit extra is passed");
  assert.equal(env.HTTPS_PROXY, "http://proxy.local:3128");
  assert.equal(env.HOME, process.env.HOME ?? homedir());
  assert.equal(env.TERM, "dumb");
  assert.equal(env.NO_COLOR, "1");
  assert.ok(env.PATH?.split(delimiter).includes(join(homedir(), ".local", "bin")), "the session PATH");
  assert.ok(env.PATH?.split(delimiter).includes(join(bin, "..")), "the bin's own dir");
});

test("buildAgentCliEnv refuses ORQUESTER_* and malformed extras", () => {
  assert.throws(() => buildAgentCliEnv({ extra: { ORQUESTER_TOKEN: "x" } }), AgentProfileError);
  assert.throws(() => buildAgentCliEnv({ extra: { "BAD NAME": "x" } }), AgentProfileError);
  assert.throws(() => buildAgentCliEnv({ extra: { OK: "a\0b" } }), AgentProfileError);
  const env = buildAgentCliEnv({}, { HOME: "/home/test", LANG: "de_DE.UTF-8", ORQUESTER_X: "no", PATH: "/usr/bin" });
  assert.equal(env.HOME, "/home/test");
  assert.equal(env.LANG, "de_DE.UTF-8");
  assert.equal(env.ORQUESTER_X, undefined);
});

test("a deadline kills the child and says so", async (t) => {
  const bin = await fakeCli(t, `setInterval(() => {}, 1000);`);
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const pending = runAgentCli({ bin, args: [], timeoutMs: 200 });
  t.mock.timers.tick(200);
  const result = await pending;
  assert.equal(result.timedOut, true);
  assert.equal(result.code, null);
  assert.equal(result.signal, "SIGTERM");
});

test("a child that ignores SIGTERM is SIGKILLed after the grace period", async (t) => {
  const bin = await fakeCli(t, `process.on("SIGTERM", () => {}); require("node:fs").writeFileSync(args[0], "ready"); setInterval(() => {}, 1000);`);
  const watcher = watch(join(bin, ".."));
  const ready = once(watcher, "change", { signal: AbortSignal.timeout(10_000) });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const pending = runAgentCli({ bin, args: [join(bin, "..", "ready")], timeoutMs: 30_000, killGraceMs: 100 });
  try {
    await ready; // SIGTERM is ignored before the deadline can fire, even on a loaded host.
  } finally {
    watcher.close();
    t.mock.timers.tick(30_000);
    t.mock.timers.tick(100);
  }
  const result = await pending;
  assert.equal(result.timedOut, true);
  assert.equal(result.signal, "SIGKILL");
});

test("a helper that escaped the group does not hold the run of an ended CLI past the deadline", async (t) => {
  // The helper gets ready once its parent is gone, and ends by itself so that a run waiting for it ends too.
  const bin = await fakeCli(
    t,
    `const helper = \`const { mkdirSync, writeFileSync } = require("node:fs"); const parent = \${process.pid}; const poll = setInterval(() => {
      if (process.ppid === parent) return;
      clearInterval(poll); writeFileSync(process.argv[1], String(process.pid)); mkdirSync(process.argv[2]); setTimeout(() => {}, 10_000);
    }, 5);\`;
    require("node:child_process").spawn(process.execPath, ["-e", helper, ...args], { detached: true, stdio: "inherit" }).unref();`
  );
  const pidFile = join(dirname(bin), "pid");
  const watched = join(dirname(bin), "watched");
  await mkdir(watched);
  const watcher = watch(watched);
  const ready = once(watcher, "change", { signal: AbortSignal.timeout(10_000) });
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const pending = runAgentCli({ bin, args: [pidFile, join(watched, "ready")], timeoutMs: 30_000, killGraceMs: 100 });
  try {
    await ready;
  } finally {
    watcher.close();
    t.mock.timers.tick(30_000);
    t.mock.timers.tick(100);
  }
  const result = await pending;
  // Alive until here: the run did not wait for it.
  process.kill(Number(await readFile(pidFile, "utf8")), "SIGKILL");
  assert.equal(result.timedOut, true);
  assert.equal(result.code, 0);
});

test("output is capped per stream with a marker, and the child is still drained to its exit", async (t) => {
  const bin = await fakeCli(
    t,
    `process.stdout.write("x".repeat(4 * 1024 * 1024 + 1)); process.stderr.write("y".repeat(50)); process.exitCode = 0;`
  );
  const result = await runAgentCli({ bin, args: [], timeoutMs: 10_000 });
  const cap = 4 * 1024 * 1024;
  assert.equal(result.code, 0);
  assert.ok(result.stdout.startsWith("x".repeat(cap)));
  assert.match(result.stdout, /\n\[output truncated at 4194304 bytes\]$/);
  assert.equal(result.stdout.replace(/\n\[output truncated.*$/, "").length, cap);
  assert.equal(result.stderr, "y".repeat(50));
});

test("runAgentCli rejects when the binary cannot be started", async () => {
  await assert.rejects(runAgentCli({ bin: "/nonexistent/agent-cli", args: [], timeoutMs: 1000 }), { code: "ENOENT" });
});

test("runAgentCliOrThrow answers on success and throws AGENT_CLI_FAILED with redacted stderr", async (t) => {
  const bin = await fakeCli(
    t,
    `if (args[0] === "ok") { process.stdout.write("done"); process.exit(0); }
     process.stderr.write([
       "Authorization: Bearer abcdefghijklmnop",
       "key sk-ant-abcdefghijklmnopqrstuvwxyz",
       "clone https://user:pa55word@example.com/repo.git",
       "API_KEY=supersecretvalue",
       "in " + require("node:os").homedir() + "/.claude/settings.json",
       "\\u001b[31mred\\u001b[0m"
     ].join("\\n"));
     process.exit(2);`
  );
  const ok = await runAgentCliOrThrow({ bin, args: ["ok"], timeoutMs: 10_000 });
  assert.equal(ok.stdout, "done");

  await assert.rejects(runAgentCliOrThrow({ bin, args: ["plugin", "install", "x"], timeoutMs: 10_000 }), (error: unknown) => {
    assert.ok(error instanceof AgentProfileError);
    assert.equal(error.status, 502);
    assert.equal(error.code, "AGENT_CLI_FAILED");
    for (const secret of ["abcdefghijklmnop", "sk-ant-", "pa55word", "supersecretvalue", homedir() + "/", "\u001b"]) {
      assert.ok(!error.message.includes(secret), `leaked ${JSON.stringify(secret)}: ${error.message}`);
    }
    assert.match(error.message, /~\/\.claude\/settings\.json/);
    assert.match(error.message, /red/);
    return true;
  });
});

test("redactCliOutput masks credential shapes and named secrets but keeps ordinary text", () => {
  const out = redactCliOutput(
    [
      "x-api-key: abc123",
      '"client_secret": "s3cr3t-value"',
      "password=hunter2",
      "ghp_abcdefghijklmnopqrstuvwxyz0123",
      "Installed plugin superpowers@claude-plugins-official (3 skills)"
    ].join("\n"),
    { homeDirs: [], literals: ["literal-secret-value"] }
  );
  assert.ok(!out.includes("abc123"));
  assert.ok(!out.includes("s3cr3t-value"));
  assert.ok(!out.includes("hunter2"));
  assert.ok(!out.includes("ghp_abcdefghijklmnopqrstuvwxyz0123"));
  assert.match(out, /Installed plugin superpowers@claude-plugins-official \(3 skills\)/);
  assert.equal(redactCliOutput("value literal-secret-value here", { homeDirs: [], literals: ["literal-secret-value"] }), "value [redacted] here");
});
