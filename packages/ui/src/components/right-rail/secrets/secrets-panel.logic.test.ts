import assert from "node:assert/strict";
import test from "node:test";

import type { MachineSummary, SecretSummary } from "@orquester/api";

import { editSecretProblem, machineChoices, newSecretProblem, normalizeSecretNameInput, secretSections } from "./secrets-panel.logic.ts";

const secret = (id: string, name: string, projectPath: string | null): SecretSummary => ({
  id,
  name,
  projectPath,
  repoKey: null,
  createdAt: "2026-12-19T10:00:00.000Z",
  updatedAt: "2026-12-19T10:00:00.000Z",
  allowed: []
});

test("a project list splits into the project's secrets and the global ones, each by name", () => {
  const sections = secretSections([secret("3", "ZED", null), secret("1", "KS_PASS", "/ws/a/app"), secret("2", "API", null)]);
  assert.deepEqual(sections.project.map((s) => s.name), ["KS_PASS"]);
  assert.deepEqual(sections.global.map((s) => s.name), ["API", "ZED"]);
});

test("a typed name becomes an environment variable name as the user types", () => {
  assert.equal(normalizeSecretNameInput("jasper android-ks.pass"), "JASPER_ANDROID_KS_PASS");
});

test("the forms refuse what the daemon would refuse before anything is sent", () => {
  assert.equal(newSecretProblem({ name: "KS_PASS", value: "hunter22" }), null);
  assert.notEqual(newSecretProblem({ name: "KS_PASS", value: "" }), null);
  assert.notEqual(newSecretProblem({ name: "9LIVES", value: "x" }), null);
  assert.notEqual(newSecretProblem({ name: "BIG", value: "x".repeat(64 * 1024 + 1) }), null);
  const existing = secret("1", "KS_PASS", null);
  assert.equal(editSecretProblem(existing, { name: "KS_PASS", value: "" }), "", "nothing to save");
  assert.equal(editSecretProblem(existing, { name: "KS_PASS", value: "new" }), null);
  assert.equal(editSecretProblem(existing, { name: "RENAMED", value: "" }), null, "a rename keeps the value");
  assert.notEqual(editSecretProblem(existing, { name: "bad name", value: "" }), null);
});

test("an allowed command may run on the host or a machine that runs commands; one it already names stays", () => {
  const machine = (id: string, name: string, commands: boolean, extra: Partial<MachineSummary> = {}): MachineSummary =>
    ({ id, name, visibility: "free", capabilities: { devices: false, commands, chats: false }, ...extra }) as MachineSummary;
  const machines = [machine("ts:b", "jasper", true), machine("ts:a", "mac", false), machine("ts:c", "self", true, { self: true }), machine("ts:d", "hidden", true, { visibility: "hidden" })];
  assert.deepEqual(machineChoices(machines).map((c) => c.id), [null, "ts:b"]);
  assert.deepEqual(
    machineChoices(machines, { machineId: "ts:gone", machineName: "old pc" }).map((c) => c.label),
    ["Orquester host", "jasper", "old pc"]
  );
});
