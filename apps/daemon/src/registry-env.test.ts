import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { mkdir, mkdtemp, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test, { after } from "node:test";
import { RegistryService, parseEnvFile } from "./registry.ts";

/**
 * This file's process resolves only what it is given. `RegistryService`
 * resolves every catalog entry against the process's PATH and HOME, and
 * `init()` runs each agent it finds with `--version` in the background: left
 * alone, this file ran the machine's real claude, codex and grok on every
 * run. So HOME is a scratch dir and PATH an empty one; the one entry the test
 * writes names its bin by absolute path. Each test file runs in a process of
 * its own, so no other file sees this.
 */
const sandbox = mkdtempSync(join(tmpdir(), "orquester-registry-sandbox-"));
mkdirSync(join(sandbox, "bin"));
process.env.HOME = sandbox;
process.env.PATH = join(sandbox, "bin");
after(() => rmSync(sandbox, { recursive: true, force: true }));

test("parseEnvFile handles common dotenv syntax", () => {
  assert.deepEqual(
    parseEnvFile(`
# comment
HTTPS_PROXY=http://proxy.example:8080
HTTP_PROXY='http://proxy.example:8080'
export NO_PROXY="localhost,127.0.0.1,::1"
bad-key=ignored
NO_VALUE
ESCAPED="C:\\\\new\\\\\\"x\\"\\n\\d"
`),
    {
      HTTPS_PROXY: "http://proxy.example:8080",
      HTTP_PROXY: "http://proxy.example:8080",
      NO_PROXY: "localhost,127.0.0.1,::1",
      ESCAPED: 'C:\\new\\"x"\n\\d'
    }
  );
});

test("RegistryService applies per-launcher env files without exposing them in registry responses", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-registry-env-"));
  try {
    await mkdir(join(root, "env"));
    await writeFile(
      join(root, "agents.json"),
      JSON.stringify([
        {
          id: "opencode",
          name: "OpenCode",
          kind: "agent",
          bin: [process.execPath]
        }
      ])
    );
    await writeFile(
      join(root, "env", "opencode.env"),
      [
        "HTTPS_PROXY=http://proxy.example:8080",
        "HTTP_PROXY=http://proxy.example:8080",
        "NO_PROXY=localhost,127.0.0.1,::1"
      ].join("\n")
    );

    const registry = new RegistryService(root);
    await registry.init();

    const internal = registry.get("opencode");
    assert.equal(internal?.env?.HTTPS_PROXY, "http://proxy.example:8080");
    assert.equal(internal?.env?.NO_PROXY, "localhost,127.0.0.1,::1");

    const listed = registry.list().agents.find((entry) => entry.id === "opencode");
    assert.equal(listed?.enabled, true);
    assert.equal(listed?.env, undefined);
    assert.ok(registry.get("agy")?.bin.includes(join(sandbox, ".local/bin/agy")), "$HOME is the one init() runs with");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("opening a target whose binary has gone reports that it did not start", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-registry-open-"));
  try {
    const bin = join(root, "editor");
    await symlink("/bin/sh", bin);
    await writeFile(join(root, "ides.json"), JSON.stringify([{ id: "editor", name: "Editor", bin }]));
    const registry = new RegistryService(root);
    await registry.init();
    assert.deepEqual(registry.openTarget("editor", root), { ok: true });

    await rm(bin);
    assert.deepEqual(registry.openTarget("editor", root), { ok: false, message: `Could not start ${bin}.` });
    // The child's `error` event comes before this turn of the loop ends.
    await new Promise(setImmediate);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

/** A registry whose OpenCode answers `--version` with this script. */
async function registryAsking(root: string, script: string): Promise<RegistryService> {
  const bin = join(root, "opencode");
  await writeFile(bin, `#!/bin/sh\n${script}\n`, { mode: 0o755 });
  await writeFile(join(root, "agents.json"), JSON.stringify([{ id: "opencode", name: "OpenCode", bin, versionFlag: "--version" }]));
  const registry = new RegistryService(root);
  await registry.init();
  return registry;
}

test("who waits for the version detection of the boot reads the version it found", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-registry-version-"));
  try {
    const registry = await registryAsking(root, "echo 1.2.3");
    await registry.versionDetected("opencode");
    assert.equal(registry.get("opencode")?.version, "1.2.3");
    await registry.versionDetected("claude");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a CLI that hangs on --version does not hold back who waits for its version", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orquester-registry-hung-"));
  try {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const registry = await registryAsking(root, "/bin/sleep 2; echo 1.2.3");
    t.mock.timers.tick(10_000);
    await registry.versionDetected("opencode");
    assert.equal(registry.get("opencode")?.version, undefined);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("the Claude entry turns its task tools on, and a per-launcher env file still decides", async () => {
  const root = await mkdtemp(join(tmpdir(), "orquester-registry-todo-"));
  try {
    const registry = new RegistryService(root);
    await registry.init();
    assert.equal(registry.get("claude")?.env?.CLAUDE_CODE_ENABLE_TODO_TOOLS, "1");

    await mkdir(join(root, "env"));
    await writeFile(join(root, "env", "claude.env"), "CLAUDE_CODE_ENABLE_TODO_TOOLS=0\n");
    const overridden = new RegistryService(root);
    await overridden.init();
    assert.equal(overridden.get("claude")?.env?.CLAUDE_CODE_ENABLE_TODO_TOOLS, "0");
    assert.equal(overridden.get("claude")?.env?.CLAUDE_CODE_NO_FLICKER, "1");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
