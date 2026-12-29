import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { createLocalTailscale } from "../tailscale/local.ts";
import type { BoxError } from "./errors.ts";
import { MACOS_ROUTE_MESSAGE, type BlacksmithSetupDriver, type BlacksmithTailnetJoin } from "./settings.ts";
import { fakeAccounts, testBoxService, type TestService } from "./testing.ts";

// macOS (Blacksmith) boxes are GitHub Actions runners outside the tailnet: they dial the public URL
// whenever one is known, the tailnet URL only with a federated identity; the control repo step
// re-runs when the connection changes.

interface DriverCall {
  daemonUrl: string;
  tailscale: BlacksmithTailnetJoin | null;
}

function fakeDriver(): { driver: BlacksmithSetupDriver; calls: DriverCall[]; warms: Array<{ credentials: Record<string, string>; os: string }> } {
  const calls: DriverCall[] = [];
  const warms: Array<{ credentials: Record<string, string>; os: string }> = [];
  const driver: BlacksmithSetupDriver = {
    checkAccount: async () => ({ ok: true }),
    checkOrg: async () => ({ ok: true }),
    checkApp: async () => ({ ok: true }),
    ensureControlRepo: async (_token, org, options) => {
      calls.push({ daemonUrl: options.daemonUrl, tailscale: options.tailscale ?? null });
      return { repo: `${org}/orquester-macos-boxes`, workflowFile: "orquester-box.yml" };
    },
    adapterCredentials: ({ token, tailscale }) => ({ githubToken: token, ...(tailscale ? { tailscaleClientId: tailscale.oauthClientId } : {}) }),
    dispatchDeviceCacheWarm: async (credentials, request) => {
      warms.push({ credentials, os: request.os });
      return { runId: "9000000001", htmlUrl: null, runner: "blacksmith-8vcpu-ubuntu-2404" };
    },
    deviceCacheWarmStatus: async (_credentials, runId) => ({ runId, state: "queued", conclusion: null, htmlUrl: null })
  };
  return { driver, calls, warms };
}

async function harness(
  t: test.TestContext,
  publicOrigin: string | null,
  fetch?: typeof globalThis.fetch,
  accountsUnreadable: () => boolean = () => false
): Promise<TestService & ReturnType<typeof fakeDriver> & { root: string }> {
  if (fetch) t.mock.method(globalThis, "fetch", fetch);
  const root = await mkdtemp(join(tmpdir(), "orq-box-blacksmith-route-"));
  const { driver, calls, warms } = fakeDriver();
  const accounts = {
    ...fakeAccounts,
    list: async () => {
      if (accountsUnreadable()) throw new Error("accounts.json is unreadable");
      return fakeAccounts.list();
    }
  };
  const service = testBoxService({ baseDir: root, overrides: { publicOrigin: () => publicOrigin, blacksmith: driver, accounts } });
  await service.service.start();
  t.after(async () => {
    await service.service.stop();
    await rm(root, { recursive: true, force: true });
  });
  return { ...service, driver, calls, warms, root };
}

function deferred<T = void>(): { promise: Promise<T>; resolve: (value: T) => void } {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => (resolve = done));
  return { promise, resolve };
}

const repoStep = (h: TestService) => h.service.settings.blacksmithSteps().find((step) => step.id === "repo")!;

test("macOS boxes dial the public URL even in Tailscale mode", async (t) => {
  const h = await harness(t, "https://orq.example.test");
  const settings = h.service.settings;
  await settings.setConnection({ mode: "tailscale", tailscaleDaemonUrl: "https://pc.tail1234.ts.net:10000", tailscaleApiToken: "tskey-api-secretvalue" });
  assert.equal(settings.route().daemonUrl, "https://pc.tail1234.ts.net:10000");
  assert.deepEqual(settings.route("blacksmith"), { mode: "public-url", daemonUrl: "https://orq.example.test", tailscale: null });

  await settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  assert.equal(repoStep(h).state, "ok");
  assert.deepEqual(h.calls, [{ daemonUrl: "https://orq.example.test", tailscale: null }]);
});

test("without a public URL or a federated identity, the control repo step says how to fix it", async (t) => {
  const h = await harness(t, null);
  const settings = h.service.settings;
  await settings.setConnection({ mode: "tailscale", tailscaleDaemonUrl: "https://pc.tail1234.ts.net:10000", tailscaleApiToken: "tskey-api-secretvalue" });
  assert.throws(() => settings.route("blacksmith"), (error: BoxError) => error.code === "BOX_CONNECTION_NOT_CONFIGURED" && error.message === MACOS_ROUTE_MESSAGE);
  // Linux boxes still go over the tailnet.
  assert.equal(settings.route().mode, "tailscale");

  await settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  assert.deepEqual(repoStep(h), { id: "repo", label: "Control repository", state: "action-needed", message: MACOS_ROUTE_MESSAGE, actionUrl: null });
  assert.equal(h.calls.length, 0);

  // Adding the federated identity re-runs the steps by itself: the runner joins the tailnet.
  const answer = await settings.setConnection({ tailscaleWorkloadClientId: "kJ2x7CNTRL", tailscaleWorkloadAudience: "api.tailscale.com/kJ2x7CNTRL" });
  assert.deepEqual(answer.tailscale.workloadIdentity, { clientId: "kJ2x7CNTRL", audience: "api.tailscale.com/kJ2x7CNTRL" });
  await settings.blacksmithChecksSettled();
  assert.equal(repoStep(h).state, "ok");
  assert.deepEqual(h.calls, [
    { daemonUrl: "https://pc.tail1234.ts.net:10000", tailscale: { oauthClientId: "kJ2x7CNTRL", audience: "api.tailscale.com/kJ2x7CNTRL" } }
  ]);
  assert.deepEqual(settings.route("blacksmith"), { mode: "tailscale", daemonUrl: "https://pc.tail1234.ts.net:10000", tailscale: null });

  // Setting a public URL re-runs them again; the public URL wins and the workflow has no Tailscale step.
  await settings.setConnection({ publicUrl: "https://orq.example.org" });
  await settings.blacksmithChecksSettled();
  assert.deepEqual(h.calls.at(-1), { daemonUrl: "https://orq.example.org", tailscale: null });
});

test("a stored route error is re-checked after a passing Check, not a failing one", async (t) => {
  let status = 502;
  const fetchCalls: string[] = [];
  const h = await harness(t, null, (async (url: string | URL) => {
    fetchCalls.push(String(url));
    return new Response("", { status });
  }) as typeof fetch);
  const settings = h.service.settings;
  await settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  assert.equal(repoStep(h).state, "action-needed");

  await settings.setConnection({ publicUrl: "https://orq.example.org" });
  await settings.blacksmithChecksSettled();
  const runs = h.calls.length;
  assert.equal(runs, 1, "saving the URL re-ran the steps");

  await settings.testConnection();
  await settings.blacksmithChecksSettled();
  assert.equal(h.calls.length, runs, "a failed Check re-runs nothing");
  status = 401;
  await settings.testConnection();
  await settings.blacksmithChecksSettled();
  assert.equal(h.calls.length, runs + 1, "a passing Check re-runs the steps");
  assert.equal(fetchCalls.length, 2);
});

test("a check still running for the old org leaves its repo out of the new org's setup", async (t) => {
  const h = await harness(t, "https://orq.example.test");
  const settings = h.service.settings;
  const asked = deferred();
  const release = deferred();
  h.driver.ensureControlRepo = async (_token, org) => {
    asked.resolve();
    await release.promise;
    return { repo: `${org}/orquester-macos-boxes`, workflowFile: "orquester-box.yml" };
  };
  h.driver.checkApp = async (_token, org) => (org === "OrgA" ? { ok: true } : { ok: false, message: "Install the app.", actionUrl: null });
  const first = settings.setBlacksmith({ gitAccountId: "acct", org: "OrgA" });
  await asked.promise;
  const second = settings.setBlacksmith({ org: "OrgB" });
  release.resolve();
  await Promise.all([first, second]);
  const setup = settings.blacksmithResponse();
  assert.deepEqual([setup.org, setup.repo, repoStep(h).state], ["OrgB", null, "todo"]);
  assert.equal(settings.blacksmithReady(), false);
});

test("steps stored as running by a daemon that ended can be run again after the next start", async (t) => {
  const h = await harness(t, "https://orq.example.test");
  for (const id of ["repo", "test"] as const) await h.service.settings.setBlacksmithStep(id, { state: "running", message: "Working…", actionUrl: null });
  await h.service.stop();
  const next = testBoxService({ baseDir: h.root }).service;
  await next.start();
  const states = Object.fromEntries(next.settings.blacksmithSteps().map((step) => [step.id, step.state]));
  await next.stop();
  assert.deepEqual([states.repo, states.test], ["failed", "failed"]);
});

test("a re-check that cannot read the hosting accounts says so instead of staying running", async (t) => {
  let unreadable = false;
  const h = await harness(t, "https://orq.example.test", undefined, () => unreadable);
  const settings = h.service.settings;
  await settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  unreadable = true;
  await settings.setConnection({ publicUrl: "https://orq.example.org" });
  await settings.blacksmithChecksSettled();
  const [account] = settings.blacksmithSteps();
  assert.deepEqual([account!.state, account!.message], ["failed", "accounts.json is unreadable"]);
  assert.equal(repoStep(h).state, "todo");
});

test("a Check that ends after the route changed says nothing about the new one", async (t) => {
  const asked = deferred();
  const answer = deferred<Response>();
  const h = await harness(t, "https://a.example.test", (() => {
    asked.resolve();
    return answer.promise;
  }) as typeof fetch);
  const settings = h.service.settings;
  const checked = settings.testConnection();
  await asked.promise;
  await settings.setConnection({ publicUrl: "https://b.example.test" });
  answer.resolve(new Response("", { status: 401 }));
  const { publicUrl, reachable, reachableMessage } = await checked;
  assert.deepEqual({ publicUrl, reachable, reachableMessage }, { publicUrl: "https://b.example.test", reachable: "unknown", reachableMessage: null });
});

test("the connection still shows Tailscale on this machine when a Tailscale change ends during its read", async (t) => {
  const root = await mkdtemp(join(tmpdir(), "orq-box-connection-"));
  t.after(() => rm(root, { recursive: true, force: true }));
  const reading = deferred();
  const release = deferred();
  const localTailscale = createLocalTailscale({
    daemonHttp: () => ({ host: "127.0.0.1", port: 47831 }),
    user: () => "orq",
    run: async (_file, args) => {
      if (args[0] === "status") {
        reading.resolve();
        await release.promise;
      }
      return { stdout: '{"BackendState":"Running"}', stderr: "" };
    }
  });
  const { settings } = testBoxService({ baseDir: root, overrides: { localTailscale } }).service;
  const shown = settings.loadConnectionSettings();
  await reading.promise;
  assert.ok((await localTailscale.setOperator()).ok);
  release.resolve();
  assert.equal((await shown).tailscale.local?.running, true);
});

test("nothing is re-run before an account is picked; the identity is validated", async (t) => {
  const h = await harness(t, null);
  const settings = h.service.settings;
  await settings.setConnection({ publicUrl: "https://orq.example.org" });
  await settings.blacksmithChecksSettled();
  assert.equal(h.calls.length, 0);
  assert.equal(repoStep(h).state, "todo");
  await assert.rejects(settings.setConnection({ tailscaleWorkloadClientId: "only-id" }), /together/);
  await assert.rejects(settings.setConnection({ tailscaleWorkloadClientId: "bad id", tailscaleWorkloadAudience: "x" }), /letters, digits/);
  await settings.setConnection({ tailscaleWorkloadClientId: "id", tailscaleWorkloadAudience: "aud" });
  assert.deepEqual(settings.connectionSettings().tailscale.workloadIdentity, { clientId: "id", audience: "aud" });
  await settings.setConnection({ tailscaleWorkloadClientId: null, tailscaleWorkloadAudience: "" });
  assert.equal(settings.connectionSettings().tailscale.workloadIdentity, null);
});

test("of two test runs asked for at the same time, the second is refused", async (t) => {
  const h = await harness(t, "https://orq.example.test");
  await h.service.settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  const [first, second] = await Promise.allSettled([h.service.startBlacksmithTest(), h.service.startBlacksmithTest()]);
  assert.equal(first.status, "fulfilled");
  assert.equal(second.status === "rejected" && (second.reason as BoxError).message, "A test run is already in progress.");
  // Once it ended (here it fails: no provider can make the box), another may start.
  await h.service.settled();
  await h.service.startBlacksmithTest();
  await h.service.settled();
});

test("device-cache runs go through the Blacksmith setup's credentials, with the current tailnet join", async (t) => {
  const h = await harness(t, null);
  const settings = h.service.settings;
  await assert.rejects(h.service.dispatchDeviceCacheWarm({ os: "linux" }), (error: BoxError) => error.code === "BOX_PROVIDER_NOT_CONFIGURED");
  await settings.setConnection({ mode: "tailscale", tailscaleDaemonUrl: "https://pc.tail1234.ts.net:10000", tailscaleApiToken: "tskey-api-secretvalue" });
  await settings.setConnection({ tailscaleWorkloadClientId: "kJ2x7CNTRL", tailscaleWorkloadAudience: "api.tailscale.com/kJ2x7CNTRL" });
  await settings.setBlacksmith({ gitAccountId: "acct", org: "Org" });
  assert.equal(repoStep(h).state, "ok");

  assert.deepEqual(await h.service.dispatchDeviceCacheWarm({ os: "linux" }), { runId: "9000000001", htmlUrl: null, runner: "blacksmith-8vcpu-ubuntu-2404" });
  assert.equal(h.warms.length, 1);
  assert.equal(h.warms[0]!.credentials.tailscaleClientId, "kJ2x7CNTRL", "the adapter re-commits the workflow with the join");
  assert.equal((await h.service.deviceCacheWarmStatus("9000000001")).state, "queued");
  await assert.rejects(h.service.deviceCacheWarmStatus("../x"), (error: BoxError) => error.code === "BOX_INVALID_REQUEST");
});
