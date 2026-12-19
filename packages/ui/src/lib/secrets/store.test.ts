import assert from "node:assert/strict";
import test from "node:test";

import type { SecretsListResponse } from "@orquester/api";

import { applySecretsEvent, deleteSecret, loadSecrets, resetSecrets, secretsListKey, secretsStore, updateSecret, type SecretsApi } from "./store.ts";

const PROJECT = "/ws/acme/app";

const summary = (id: string, extra: Record<string, unknown> = {}): Record<string, unknown> => ({
  id,
  name: `NAME_${id}`,
  projectPath: null,
  repoKey: null,
  createdAt: "2026-12-19T10:00:00.000Z",
  updatedAt: "2026-12-19T10:00:00.000Z",
  allowed: [],
  ...extra
});

function fakeApi(overrides: Partial<SecretsApi> = {}): SecretsApi {
  const fail = async (): Promise<never> => {
    throw new Error("not used");
  };
  return {
    connection: { id: "c1" },
    listSecrets: async () => ({ secrets: [] }),
    createSecret: fail,
    updateSecret: fail,
    deleteSecret: fail,
    addSecretAllowedCommand: fail,
    updateSecretAllowedCommand: fail,
    deleteSecretAllowedCommand: fail,
    ...overrides
  };
}

const listed = (projectPath: string | null) => secretsStore.getState().lists.get(secretsListKey(projectPath));

test("a value a daemon sends by mistake never reaches state; malformed entries are dropped", async () => {
  resetSecrets();
  const api = fakeApi({
    listSecrets: async () =>
      ({
        secrets: [
          summary("a", { value: "hunter22", allowed: [{ id: "cmd_1", command: "./sign.sh", machineId: null, createdAt: "2026-12-19T10:00:00.000Z", source: "card" }, { id: 5 }] }),
          { id: "b" },
          summary("a")
        ]
      }) as unknown as SecretsListResponse
  });
  await loadSecrets(api, PROJECT);
  const secrets = listed(PROJECT)!.secrets;
  assert.equal(secrets.length, 1);
  assert.equal(JSON.stringify(secrets).includes("hunter22"), false);
  assert.deepEqual(secrets[0]!.allowed.map((entry) => [entry.id, entry.source]), [["cmd_1", "card"]]);
});

test("an older answer landing after a newer one is dropped", async () => {
  resetSecrets();
  let releaseFirst!: () => void;
  let call = 0;
  const api = fakeApi({
    listSecrets: async () => {
      call += 1;
      if (call === 1) {
        await new Promise<void>((resolve) => (releaseFirst = resolve));
        return { secrets: [summary("old")] } as unknown as SecretsListResponse;
      }
      return { secrets: [summary("new")] } as unknown as SecretsListResponse;
    }
  });
  const first = loadSecrets(api, null);
  await loadSecrets(api, null);
  releaseFirst();
  await first;
  assert.deepEqual(listed(null)!.secrets.map((s) => s.id), ["new"]);
});

test("a change event and every mutation make the lists reload; a delete leaves no trace", async () => {
  resetSecrets();
  const api = fakeApi({
    listSecrets: async () => ({ secrets: [summary("a"), summary("b")] }) as unknown as SecretsListResponse,
    updateSecret: async () => ({ secret: summary("a", { name: "RENAMED" }) }) as never,
    deleteSecret: async () => undefined
  });
  await loadSecrets(api, PROJECT);
  const before = secretsStore.getState().revision;
  applySecretsEvent({ type: "secrets.changed", payload: { id: "a" } });
  applySecretsEvent({ type: "something.else", payload: {} });
  assert.equal(secretsStore.getState().revision, before + 1);
  await updateSecret(api, "a", { name: "RENAMED" });
  assert.equal(listed(PROJECT)!.secrets.find((s) => s.id === "a")!.name, "RENAMED");
  await deleteSecret(api, "b");
  assert.deepEqual(listed(PROJECT)!.secrets.map((s) => s.id), ["a"]);
  assert.ok(secretsStore.getState().revision > before + 1);
});

test("a load through another connection forgets what the previous one listed", async () => {
  resetSecrets();
  await loadSecrets(fakeApi({ listSecrets: async () => ({ secrets: [summary("a")] }) as unknown as SecretsListResponse }), PROJECT);
  await loadSecrets(fakeApi({ connection: { id: "c2" }, listSecrets: async () => ({ secrets: [summary("g")] }) as unknown as SecretsListResponse }), null);
  assert.equal(listed(PROJECT), undefined);
  assert.deepEqual(listed(null)!.secrets.map((s) => s.id), ["g"]);
});
