import { test } from "node:test";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import assert from "node:assert/strict";
import { mkdtemp, mkdir, readFile, writeFile, stat, lstat, symlink, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { AgentHooks, codexTrustHash } from "./agent-hooks.ts";

const silent = { error: () => {} };
const run = promisify(execFile);
const recordArguments = '#!/bin/sh\nprintf "%s\\n" "$@"\n';

async function scratch(): Promise<string> {
  return mkdtemp(join(tmpdir(), "orq-agent-hooks-"));
}

test("claude install is awaited and creates 0600 settings + 0755 script", async () => {
  const s = await scratch();
  try {
    const hooks = new AgentHooks(join(s, "d"), join(s, "h"), silent);
    await hooks.ensureForEntry("claude", {});

    const settingsStat = await stat(join(s, "h", ".claude", "settings.json"));
    assert.equal(settingsStat.mode & 0o777, 0o600);
    const scriptStat = await stat(join(s, "d", "hooks", "agent-hook.sh"));
    assert.equal(scriptStat.mode & 0o777, 0o755);

    const settings = JSON.parse(await readFile(join(s, "h", ".claude", "settings.json"), "utf8"));
    const command: string = settings.hooks.Stop[0].hooks[0].command;
    await writeFile(join(s, "d", "hooks", "agent-hook.sh"), recordArguments);
    assert.equal((await run("sh", ["-c", command])).stdout, "claude\nStop\n");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("claude install preserves an existing file's 0600 mode and its content", async () => {
  const s = await scratch();
  try {
    const settingsPath = join(s, "h", ".claude", "settings.json");
    await mkdir(join(s, "h", ".claude"), { recursive: true });
    await writeFile(settingsPath, JSON.stringify({ model: "opus" }), { mode: 0o600 });

    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("claude", {});

    assert.equal((await stat(settingsPath)).mode & 0o777, 0o600);
    const settings = JSON.parse(await readFile(settingsPath, "utf8"));
    assert.equal(settings.model, "opus");
    assert.ok(settings.hooks.Stop);
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("claude install writes THROUGH a symlinked settings.json (dotfiles setup)", async () => {
  const s = await scratch();
  try {
    const real = join(s, "dotfiles", "settings.json");
    await mkdir(join(s, "dotfiles"), { recursive: true });
    await writeFile(real, JSON.stringify({ model: "opus" }), { mode: 0o600 });
    await mkdir(join(s, "h", ".claude"), { recursive: true });
    const link = join(s, "h", ".claude", "settings.json");
    await symlink(real, link);

    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("claude", {});

    assert.ok((await lstat(link)).isSymbolicLink(), "the symlink survives");
    const target = JSON.parse(await readFile(real, "utf8"));
    assert.equal(target.model, "opus");
    assert.ok(target.hooks.Stop, "the dotfiles target received the hooks");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("unrecognized config shapes abort byte-identical (claude string hooks, non-array event, codex array hooks)", async () => {
  const s = await scratch();
  try {
    const cases: Array<{ home: string; file: string; content: string; entry: "claude" | "codex" }> = [
      {
        home: "h1",
        file: ".claude/settings.json",
        content: JSON.stringify({ hooks: "managed-elsewhere" }),
        entry: "claude"
      },
      {
        home: "h2",
        file: ".claude/settings.json",
        content: JSON.stringify({ hooks: { Stop: { not: "an array" } } }),
        entry: "claude"
      },
      { home: "h3", file: ".codex/hooks.json", content: JSON.stringify({ hooks: [] }), entry: "codex" }
    ];
    for (const c of cases) {
      const path = join(s, c.home, c.file);
      await mkdir(join(path, ".."), { recursive: true });
      await writeFile(path, c.content);
      await new AgentHooks(join(s, `d-${c.home}`), join(s, c.home), silent).ensureForEntry(c.entry, {});
      assert.equal(await readFile(path, "utf8"), c.content, `${c.file} (${c.home}) untouched`);
    }
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("codex install preserves metadata, appends after user groups, and writes 0600 trust blocks", async () => {
  const s = await scratch();
  try {
    const codexHome = join(s, "h", ".codex");
    await mkdir(codexHome, { recursive: true });
    await writeFile(
      join(codexHome, "hooks.json"),
      JSON.stringify({
        description: "my hooks",
        hooks: { Stop: [{ hooks: [{ type: "command", command: "/usr/bin/mine" }] }] }
      })
    );

    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("codex", {});

    const doc = JSON.parse(await readFile(join(codexHome, "hooks.json"), "utf8"));
    assert.equal(doc.description, "my hooks");
    assert.ok(JSON.stringify(doc.hooks.Stop[0]).includes("/usr/bin/mine"), "user group keeps index 0");
    assert.ok(JSON.stringify(doc.hooks.Stop[1]).includes("agent-hook.sh"), "managed group appended");

    const toml = await readFile(join(codexHome, "config.toml"), "utf8");
    assert.ok(toml.includes('[hooks.state."'));
    assert.ok(toml.includes("sha256:"));
    assert.equal((await stat(join(codexHome, "config.toml"))).mode & 0o777, 0o600);
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("codex trust block is keyed to the managed group's actual index when it is not last", async () => {
  const s = await scratch();
  try {
    const daemonDir = join(s, "d");
    const codexHome = join(s, "h", ".codex");
    await mkdir(codexHome, { recursive: true });
    // Pre-existing hooks.json where the managed group sits BEFORE a user group
    // and already matches what the installer would write (so the install
    // preserves this order). Trust must key on index 0, not length-1.
    const scriptPath = join(daemonDir, "hooks", "agent-hook.sh");
    const managed = {
      hooks: [{ type: "command", command: `'${scriptPath}' codex Stop`, timeout: 10 }]
    };
    const user = { hooks: [{ type: "command", command: "/usr/bin/mine" }] };
    const hooksJsonPath = join(codexHome, "hooks.json");
    await writeFile(hooksJsonPath, JSON.stringify({ hooks: { Stop: [managed, user] } }));

    await new AgentHooks(daemonDir, join(s, "h"), silent).ensureForEntry("codex", {});

    // Order preserved: managed still first.
    const doc = JSON.parse(await readFile(hooksJsonPath, "utf8"));
    assert.ok(JSON.stringify(doc.hooks.Stop[0]).includes("agent-hook.sh"), "managed group stays at index 0");

    const toml = await readFile(join(codexHome, "config.toml"), "utf8");
    assert.ok(
      toml.includes(`[hooks.state."${hooksJsonPath}:stop:0:0"]`),
      "trust block keyed to the managed group's actual index (0), not length-1"
    );
    assert.ok(
      !toml.includes(`[hooks.state."${hooksJsonPath}:stop:1:0"]`),
      "trust block is NOT keyed to the user group's index (1)"
    );
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("codex trust hash covers the event, the handler and the matcher, which a stop event drops", () => {
  // Codex silently drops a hook whose recorded hash differs from its own.
  assert.equal(codexTrustHash("stop", "'/a b' codex Stop"), "sha256:c3cdd4d0829db46f714bad19c4f8317c4db2acf6409f1eae28325862d9bcc8b2");
  assert.equal(codexTrustHash("stop", "c", "*"), "sha256:47cbc81c0d5a0bacdb88beea9795f099a57773094ba310378cae9e26631c9400");
  assert.equal(
    codexTrustHash("pre_tool_use", "'/x/agent-hook.sh' codex PreToolUse", "*"),
    "sha256:b9ceed5619db151defc36eabdffcc88e2f82321e26c1c793dc0e45e7dcba0d3d"
  );
});

test("codex install refuses a multiline-string config.toml BEFORE touching hooks.json", async () => {
  const s = await scratch();
  try {
    const codexHome = join(s, "h", ".codex");
    await mkdir(codexHome, { recursive: true });
    const ml = 'title = """\n[hooks.state."fake"]\n"""\n';
    await writeFile(join(codexHome, "config.toml"), ml);

    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("codex", {});

    assert.equal(await readFile(join(codexHome, "config.toml"), "utf8"), ml, "config.toml untouched");
    await assert.rejects(stat(join(codexHome, "hooks.json")), "hooks.json was never created");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("installs are idempotent: a second run is byte-identical (claude + codex)", async () => {
  const s = await scratch();
  try {
    const first = new AgentHooks(join(s, "d"), join(s, "h"), silent);
    await first.ensureForEntry("claude", {});
    await first.ensureForEntry("codex", {});
    const settings1 = await readFile(join(s, "h", ".claude", "settings.json"), "utf8");
    const toml1 = await readFile(join(s, "h", ".codex", "config.toml"), "utf8");

    // Fresh instance: no in-flight/latch state, exercises the reinstall path.
    const second = new AgentHooks(join(s, "d"), join(s, "h"), silent);
    await second.ensureForEntry("claude", {});
    await second.ensureForEntry("codex", {});

    assert.equal(await readFile(join(s, "h", ".claude", "settings.json"), "utf8"), settings1);
    assert.equal(await readFile(join(s, "h", ".codex", "config.toml"), "utf8"), toml1);
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("grok install writes a solely-owned orquester.json with grok-labelled notifier hooks", async () => {
  const s = await scratch();
  try {
    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("grok", {});

    const hookPath = join(s, "h", ".grok", "hooks", "orquester.json");
    const doc = JSON.parse(await readFile(hookPath, "utf8"));
    assert.deepEqual(Object.keys(doc.hooks).sort(), [
      "Notification",
      "PermissionDenied",
      "PreToolUse",
      "Stop",
      "UserPromptSubmit"
    ]);
    await writeFile(join(s, "d", "hooks", "agent-hook.sh"), recordArguments);
    type Group = { hooks: Array<{ type: string; command: string }> };
    for (const [event, groups] of Object.entries(doc.hooks as Record<string, Group[]>)) {
      assert.equal(groups.length, 1, `${event} has exactly the managed group`);
      const handler = groups[0].hooks[0];
      assert.equal(handler.type, "command");
      assert.equal((await run("sh", ["-c", handler.command])).stdout, `grok\n${event}\n`);
    }
    // Grok can read ~/.claude/settings.json; we must never rely on it.
    await assert.rejects(stat(join(s, "h", ".claude", "settings.json")), "no claude settings written");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("grok install honors GROK_HOME and is idempotent", async () => {
  const s = await scratch();
  try {
    const grokHome = join(s, "acc", ".grok");
    const hookPath = join(grokHome, "hooks", "orquester.json");
    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("grok", { GROK_HOME: grokHome });
    const first = await readFile(hookPath, "utf8");

    // Fresh instance: no in-flight state, exercises the reinstall path.
    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("grok", { GROK_HOME: grokHome });

    assert.equal(await readFile(hookPath, "utf8"), first);
    await assert.rejects(stat(join(s, "h", ".grok")), "default home untouched");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("grok install overwrites an edited orquester.json (solely owned)", async () => {
  const s = await scratch();
  try {
    const hookPath = join(s, "h", ".grok", "hooks", "orquester.json");
    await mkdir(join(s, "h", ".grok", "hooks"), { recursive: true });
    await writeFile(hookPath, JSON.stringify({ hooks: { Stop: [{ hooks: [{ type: "command", command: "/usr/bin/stale" }] }] } }));

    await new AgentHooks(join(s, "d"), join(s, "h"), silent).ensureForEntry("grok", {});

    const doc = JSON.parse(await readFile(hookPath, "utf8"));
    assert.ok(!JSON.stringify(doc).includes("/usr/bin/stale"), "stale content replaced wholesale");
    assert.ok(JSON.stringify(doc.hooks.Stop).includes("agent-hook.sh"));
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("per-account env overrides route installs to the account config home", async () => {
  const s = await scratch();
  try {
    const hooks = new AgentHooks(join(s, "d"), join(s, "h"), silent);
    await hooks.ensureForEntry("claude", { CLAUDE_CONFIG_DIR: join(s, "acc", ".claude") });
    await hooks.ensureForEntry("codex", { CODEX_HOME: join(s, "acc", ".codex") });

    const acc = JSON.parse(await readFile(join(s, "acc", ".claude", "settings.json"), "utf8"));
    assert.ok(acc.hooks.Stop);
    const toml = await readFile(join(s, "acc", ".codex", "config.toml"), "utf8");
    assert.ok(toml.includes(join(s, "acc", ".codex", "hooks.json")), "trust key uses the account path");
    await assert.rejects(stat(join(s, "h", ".claude", "settings.json")), "default home untouched");
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});

test("opencode installs its plugin into the GLOBAL config dir: OPENCODE_CONFIG_DIR is additive, XDG_CONFIG_HOME moves it", async () => {
  const s = await scratch();
  try {
    const hooks = new AgentHooks(join(s, "d"), join(s, "h"), silent);
    const plugin = (configDir: string) => join(configDir, "plugin", "orquester-status.js");

    await hooks.ensureForEntry("opencode", {});
    const globalSource = await readFile(plugin(join(s, "h", ".config", "opencode")), "utf8");
    assert.ok(globalSource.length > 0, "no override: ~/.config/opencode, as before");

    // OpenCode loads OPENCODE_CONFIG_DIR on top of the global dir and loads
    // each dir's plugins, so a copy there would run the plugin twice.
    await hooks.ensureForEntry("opencode", { OPENCODE_CONFIG_DIR: join(s, "extra") });
    await assert.rejects(stat(plugin(join(s, "extra"))), "nothing lands in the additive dir");
    assert.equal(await readFile(plugin(join(s, "h", ".config", "opencode")), "utf8"), globalSource);

    await hooks.ensureForEntry("opencode", { XDG_CONFIG_HOME: join(s, "xdg"), OPENCODE_CONFIG_DIR: join(s, "extra") });
    assert.equal(await readFile(plugin(join(s, "xdg", "opencode")), "utf8"), globalSource);
    await assert.rejects(stat(plugin(join(s, "extra"))));
  } finally {
    await rm(s, { recursive: true, force: true });
  }
});
