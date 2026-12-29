/**
 * `list_secrets`, `run_with_secrets`, `get_secret_run` and `cancel_secret_run` through the executor,
 * against a fake DaemonApi: an allowed command runs without a card; any other raises the owner's
 * Admin card (command, secrets, machine, the Always allow option) and starts only once approved,
 * telling the run engine whether to remember it; a workflow-owned chat cannot raise one; a name
 * that resolves to nothing is refused by the engine without a card.
 */

import assert from "node:assert/strict";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test, type TestContext } from "node:test";

import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import type { SecretRunSummary, SecretSummary } from "@orquester/api";

import { FakeApprovalPort } from "../catalog/approval-double.ts";
import type { ThreadCaller } from "../catalog/contract.ts";
import type { DaemonOutcome, DaemonOperationOptions } from "../daemon-api.ts";
import { executeToolCall } from "../executor.ts";
import { FakeDaemonApi } from "../testing.ts";

class RunsApi extends FakeDaemonApi {
  starts: { body: unknown; approved?: { remember: boolean } }[] = [];
  next: DaemonOutcome<SecretRunSummary> | null = null;
  async secretRunStart(request: { body: unknown; approved?: { remember: boolean } }, _opts?: DaemonOperationOptions): Promise<DaemonOutcome<SecretRunSummary>> {
    this.starts.push(structuredClone(request));
    return this.next ?? { ok: true, value: summary("succeeded") };
  }
  reads: [runId: string, waitMs: number][] = [];
  cancels: string[] = [];
  async secretRunRead(runId: string, waitMs: number): Promise<DaemonOutcome<SecretRunSummary>> {
    this.reads.push([runId, waitMs]);
    return { ok: true, value: summary("succeeded") };
  }
  async secretRunCancel(runId: string): Promise<DaemonOutcome<SecretRunSummary>> {
    this.cancels.push(runId);
    return { ok: true, value: summary("cancelled") };
  }
}

function summary(status: SecretRunSummary["status"]): SecretRunSummary {
  return {
    runId: "srun_1",
    threadId: "thread-1",
    secrets: ["KS_PASS"],
    command: "./sign.sh",
    machineId: null,
    machineName: "Orquester host",
    cwd: null,
    status,
    exitCode: status === "succeeded" ? 0 : null,
    signal: null,
    startedAt: "2026-12-19T10:00:00.000Z",
    finishedAt: "2026-12-19T10:00:01.000Z",
    deadlineAt: "2026-12-19T12:00:00.000Z",
    output: "signed with «secret:KS_PASS»\n",
    outputBytes: 25
  };
}

async function rig(t: TestContext) {
  const root = await realpath(await mkdtemp(join(tmpdir(), "mcp-secret-runs-")));
  t.after(() => rm(root, { recursive: true, force: true }));
  await mkdir(join(root, "acme", "app"), { recursive: true });
  const api = new RunsApi();
  api.fsRoot = root;
  api.workspacesDir = root;
  const project = join(root, "acme", "app");
  const secret = (name: string, projectPath: string | null, allowed: { command: string; machineId: string | null }[]): SecretSummary => ({
    id: `sec_${name.toLowerCase()}aaaaaaaa`,
    name,
    projectPath,
    repoKey: null,
    createdAt: "2026-12-19T10:00:00.000Z",
    updatedAt: "2026-12-19T10:00:00.000Z",
    allowed: allowed.map((entry, index) => ({ id: `cmd_${index}aaaaaaaaa`, cwd: null, envNames: ["W"], ...entry, createdAt: "2026-12-19T10:00:00.000Z", source: "user" as const }))
  });
  api
    .on("GET", "/api/secrets", { status: 200, body: { secrets: [secret("KS_PASS", project, [{ command: "./gradlew bundleRelease *", machineId: "ts:pc" }]), secret("NPM_TOKEN", null, [])] } })
    .on("GET", "/api/machines/ts%3Apc", { status: 200, body: { machine: { id: "ts:pc", name: "jasper-pc" } } });
  const chat = (over: Partial<ThreadCaller> = {}): ThreadCaller => ({
    kind: "thread", threadId: "thread-1", title: "Release", projectPath: project, workspace: "acme", cwd: project,
    agentId: "codex", callId: "c1", runtimeMode: "full-access", planning: false, workflowOwned: false, exchange: null, ...over
  });
  const exec = (name: string, args: Record<string, unknown>, opts: { who?: ThreadCaller; port?: FakeApprovalPort } = {}): Promise<CallToolResult> =>
    executeToolCall({ approvals: opts.port ?? null, now: () => 0 }, { name, arguments: args }, { caller: opts.who ?? chat(), api, signal: new AbortController().signal });
  return { api, exec, chat };
}

function ok(result: CallToolResult): Record<string, any> {
  assert.ok(!result.isError, JSON.stringify(result.structuredContent));
  return result.structuredContent as Record<string, any>;
}

test("list_secrets: names, scopes and allowed commands, never a value", async (t) => {
  const { exec } = await rig(t);
  const listed = ok(await exec("list_secrets", {}));
  assert.deepEqual(listed.secrets, [
    { name: "KS_PASS", scope: "project", allowed_commands: [{ command: "./gradlew bundleRelease *", machine: "ts:pc", machine_id: "ts:pc", env_names: ["W"] }] },
    { name: "NPM_TOKEN", scope: "global", allowed_commands: [] }
  ]);
});

test("an allowed command on its machine starts at once, without a card and without an approval", async (t) => {
  const { api, exec } = await rig(t);
  const port = new FakeApprovalPort();
  const result = ok(await exec("run_with_secrets", { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info", machine_id: "ts:pc", env: { W: "/tmp/w" } }, { port }));
  assert.equal(port.cards.length, 0);
  assert.deepEqual(api.starts, [{ body: { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info", machineId: "ts:pc", env: { W: "/tmp/w" } } }]);
  assert.equal(result.status, "succeeded");
  assert.equal(result.output, "signed with «secret:KS_PASS»\n");
});

test("a plain variable the allowed command does not name, or another directory, raises the card", async (t) => {
  const { api, exec } = await rig(t);
  const port = new FakeApprovalPort({ outcome: "denied", approvalId: "" });
  await exec("run_with_secrets", { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info", machine_id: "ts:pc", env: { GIT_CONFIG_COUNT: "1" } }, { port });
  await exec("run_with_secrets", { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info", machine_id: "ts:pc", cwd: "/tmp/planted" }, { port });
  assert.equal(port.cards.length, 2);
  assert.equal(api.starts.length, 0);
});

test("any other command waits for the owner's card; Always allow reaches the run engine, a denial starts nothing", async (t) => {
  const { api, exec } = await rig(t);
  const port = new FakeApprovalPort({ outcome: "approved", approvalId: "", remember: true });
  const result = ok(await exec("run_with_secrets", { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info" }, { port }));
  const [card] = port.cards;
  assert.equal(card?.kind, "admin");
  assert.equal(card?.family, "secrets");
  assert.deepEqual(card?.grantOptions, []);
  assert.ok(card?.rememberOption);
  assert.ok(card?.sections.some((section) => section.kind === "code" && section.text === "./gradlew bundleRelease --info"));
  assert.deepEqual(api.starts.at(-1)?.approved, { remember: true });
  // The engine says whether it was kept; the tool says so only then.
  assert.equal(result.remembered, undefined);
  api.next = { ok: true, value: { ...summary("succeeded"), remembered: true } };
  assert.ok(ok(await exec("run_with_secrets", { secrets: ["KS_PASS"], command: "./gradlew bundleRelease --info" }, { port })).remembered);
  api.next = null;

  const once = new FakeApprovalPort({ outcome: "approved", approvalId: "" });
  ok(await exec("run_with_secrets", { secrets: ["NPM_TOKEN"], command: "npm publish" }, { port: once }));
  assert.deepEqual(api.starts.at(-1)?.approved, { remember: false });

  const starts = api.starts.length;
  const denied = await exec("run_with_secrets", { secrets: ["NPM_TOKEN"], command: "npm publish" }, { port: new FakeApprovalPort({ outcome: "denied", approvalId: "" }) });
  assert.equal(denied.isError, true);
  assert.equal(api.starts.length, starts);
});

test("a workflow-owned chat runs allowed commands only; a name that resolves to nothing is the engine's refusal, with no card", async (t) => {
  const { api, exec, chat } = await rig(t);
  const port = new FakeApprovalPort();
  const refused = await exec("run_with_secrets", { secrets: ["NPM_TOKEN"], command: "npm publish" }, { who: chat({ workflowOwned: true }), port });
  assert.equal(refused.isError, true);
  assert.equal((refused.structuredContent as { code: string }).code, "ADMIN_NOT_AVAILABLE");
  assert.equal(api.starts.length, 0);

  api.next = { ok: false, code: "SECRET_NOT_FOUND", message: "No secret named MISSING." };
  const missing = await exec("run_with_secrets", { secrets: ["MISSING"], command: "true" }, { port });
  assert.equal((missing.structuredContent as { code: string }).code, "SECRET_NOT_FOUND");
  assert.equal(port.cards.length, 0);
});

test("get_secret_run reads the named run, waiting as long as asked; cancel_secret_run stops it, neither with a card", async (t) => {
  const { api, exec } = await rig(t);
  const port = new FakeApprovalPort();
  const read = ok(await exec("get_secret_run", { run_id: "srun_1", wait_seconds: 5 }, { port }));
  assert.deepEqual([read.status, read.output, api.reads], ["succeeded", "signed with «secret:KS_PASS»\n", [["srun_1", 5_000]]]);
  const cancelled = ok(await exec("cancel_secret_run", { run_id: "srun_1" }, { port }));
  assert.deepEqual([cancelled.status, api.cancels, port.cards.length], ["cancelled", ["srun_1"], 0]);
});
