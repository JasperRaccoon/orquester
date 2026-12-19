import assert from "node:assert/strict";
import { test } from "node:test";
import { parseSecretsFile, secretsStorePath, serializeSecretsFile } from "./index.ts";

const allowed = (overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
  id: "cmd_aaaaaaaaaa",
  command: "./sign.sh",
  machineId: null,
  createdAt: "2026-12-19T10:00:00.000Z",
  ...overrides
});

const secret = (overrides: Record<string, unknown> = {}): Record<string, unknown> => ({
  id: "sec_aaaaaaaaaa",
  name: "KS_PASS",
  projectPath: "/ws/acme/app",
  repoKey: "github.com/acme/app",
  value: "hunter22",
  createdAt: "2026-12-19T10:00:00.000Z",
  updatedAt: "2026-12-19T10:00:00.000Z",
  allowed: [allowed()],
  ...overrides
});

test("secretsStorePath lives beside the other daemon-owned stores", () => {
  assert.equal(secretsStorePath("/srv/orq"), "/srv/orq/daemon/secrets.json");
});

test("unreadable records, repeated ids and a second name in one scope are kept aside verbatim", () => {
  const raw = {
    version: 1,
    future: { keep: true },
    secrets: [
      secret({ newerField: 1 }),
      secret({ id: "sec_bbbbbbbbbb" }), // same name, same repo
      secret({ id: "sec_aaaaaaaaaa", name: "OTHER" }), // repeated id
      secret({ id: "sec_cccccccccc", name: "lower" }),
      secret({ id: "sec_dddddddddd", projectPath: null, repoKey: null }), // global KS_PASS: another scope
      secret({ id: "sec_eeeeeeeeee", name: "TWO", allowed: [allowed(), allowed({ id: "bad" }), allowed()] })
    ]
  };
  const file = parseSecretsFile(raw);
  assert.deepEqual(file.secrets.map((s) => s.id), ["sec_aaaaaaaaaa", "sec_dddddddddd", "sec_eeeeeeeeee"]);
  assert.equal(file.rejected.length, 3);
  const two = file.secrets.find((s) => s.id === "sec_eeeeeeeeee")!;
  assert.equal(two.allowed.length, 1);
  assert.equal(two.allowedRejected?.length, 2);
  const written = serializeSecretsFile(file) as { future: unknown; secrets: Record<string, unknown>[] };
  assert.deepEqual(written.future, { keep: true });
  assert.equal(written.secrets.length, 6);
  assert.equal(written.secrets[0]!.newerField, 1);
  assert.equal((written.secrets.find((s) => s.id === "sec_eeeeeeeeee")!.allowed as unknown[]).length, 3);
  assert.deepEqual(parseSecretsFile(written).secrets.map((s) => s.id), file.secrets.map((s) => s.id));
});

test("a file of another version or shape is refused whole, so it is moved aside rather than overwritten", () => {
  assert.throws(() => parseSecretsFile({ version: 2, secrets: [] }));
  assert.throws(() => parseSecretsFile({ version: 1, secrets: {} }));
  assert.throws(() => parseSecretsFile([]));
  assert.deepEqual(parseSecretsFile({}).secrets, []);
});
