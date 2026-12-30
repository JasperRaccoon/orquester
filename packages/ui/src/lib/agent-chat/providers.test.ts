/**
 * Regressions of the provider-snapshot cache (and the
 * `auth.status {error}` toast the arbitration routes here).
 */

import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";

import type { AdapterCapabilities,ProviderSnapshot } from "@orquester/api/agent-chat";

let loadProviders: typeof import("./providers")["loadProviders"];
let providerForRefId: typeof import("./providers")["providerForRefId"];
let providersStore: typeof import("./providers")["providersStore"];
let refreshProvider: typeof import("./providers")["refreshProvider"];
let setProviderSideEffects: typeof import("./providers")["setProviderSideEffects"];
import type { AgentChatTransport } from "./transport";

import { isolatedPage } from "./testing/isolated-page";
let page: Awaited<ReturnType<typeof isolatedPage>>;
async function loadPage(): Promise<void> {
  await page?.dispose();
  page = await isolatedPage();
  ({ loadProviders, providerForRefId, providersStore, refreshProvider, setProviderSideEffects } = page.providers);
}
beforeEach(loadPage);
afterEach(async () => { await page.dispose(); });

const capabilities: AdapterCapabilities = {
  sessionModelSwitch: "in-session",
  showPlanModeToggle: true,
  reportsContextWindow: true,
  compaction: { type: "native" }
};

const provider = (overrides: Partial<ProviderSnapshot> = {}): ProviderSnapshot =>
  ({
    id: "claude",
    refIds: ["claude"],
    installed: true,
    version: "1",
    status: "ready",
    auth: { status: "authenticated" },
    checkedAt: "2026-01-01T00:00:00.000Z",
    models: [],
    slashCommands: [],
    skills: [],
    capabilities,
    ...overrides
  }) as ProviderSnapshot;

function transportServing(providers: ProviderSnapshot[], refreshed?: ProviderSnapshot) {
  return {
    async providers() {
      return { providers, hostInstanceId: "h1" };
    },
    async refreshProvider() {
      return { provider: refreshed ?? providers[0]!, changed: true };
    }
  } as unknown as AgentChatTransport;
}


describe("authErrorNotice — `unknown` is not `unauthenticated` (T3)", () => {

  it("says nothing at all for an `unknown` provider that merely is not installed", async () => {
    // Settings → Agents, not Settings → Accounts: an absent CLI has no
    // credential to fix, and a toast pointing at accounts is pure noise.
    const notices: unknown[] = [];
    setProviderSideEffects({ onAuthError: (notice) => notices.push(notice) });
    await loadProviders(transportServing([
      provider({ installed: false, status: "error", auth: { status: "unknown" }, message: "not installed" })
    ]));
    assert.deepEqual(notices, []);
  });

  it("is silent for a PENDING snapshot — nobody has looked at that provider yet", async () => {
    // Host layer one seeds every provider with this shape at construction
    // so `GET /providers` is never `[]`. It claims no verdict, so it must not
    // read as "sign in again": `status` is `unknown`, deliberately never
    // `error`, and `auth.status` is `unknown`, never `unauthenticated`.
    const pending = provider({
      installed: false,
      version: null,
      status: "unknown",
      auth: { status: "unknown" },
      message: "Claude provider status has not been checked in this session yet.",
      models: [{ slug: "default", name: "Default", isDefault: true, capabilities: null }]
    });
    const notices: unknown[] = [];
    setProviderSideEffects({ onAuthError: (notice) => notices.push(notice) });
    await loadProviders(transportServing([pending]));
    assert.deepEqual(notices, []);
  });
});

describe("auth errors are published for the sink to de-duplicate", () => {

  it("says nothing at all for a healthy catalog", async () => {
    const raised: string[] = [];
    setProviderSideEffects({ onAuthError: ({ message }) => raised.push(message) });
    await loadProviders(transportServing([provider()]), { force: true });
    assert.deepEqual(raised, []);
  });
});

describe("only the newest answer of the current daemon is kept", () => {
  /** A transport whose reads answer when the test says so. */
  function heldTransport() {
    const answers: Array<(version: string) => void> = [];
    const refreshes: Array<(version: string) => void> = [];
    const transport = {
      providers: () =>
        new Promise((resolve) => {
          answers.push((version) => resolve({ providers: [provider({ version })], hostInstanceId: "h1" }));
        }),
      refreshProvider: () =>
        new Promise((resolve) => {
          refreshes.push((version) => resolve({ provider: provider({ version }), changed: true }));
        })
    } as unknown as AgentChatTransport;
    return { transport, answers, refreshes };
  }
  const shown = () => providersStore.getState().providers.map((row) => row.version);

  it("drops a late answer from the daemon the window left", async () => {
    const a = heldTransport();
    const b = heldTransport();
    const fromA = loadProviders(a.transport);
    await Promise.resolve();
    const refreshedOnA = refreshProvider(a.transport, "claude");
    const fromB = loadProviders(b.transport);
    a.answers[0]!("a");
    await fromA;
    assert.deepEqual(shown(), []);
    assert.equal(loadProviders(b.transport), fromB, "the read still out is joined, not repeated");
    b.answers[0]!("b");
    await fromB;
    a.refreshes[0]!("a");
    await refreshedOnA;
    assert.deepEqual(shown(), ["b"]);
  });

  it("follows the read that is out with one more, however many changes are told meanwhile", async () => {
    const { transport, answers } = heldTransport();
    const first = loadProviders(transport);
    await Promise.resolve();
    const told = [1, 2, 3].map(() => loadProviders(transport, { force: true }));
    assert.equal(answers.length, 1, "nothing goes out beside the read that is out");
    answers[0]!("old");
    await first;
    await Promise.resolve();
    answers[1]!("new");
    await Promise.all(told);
    assert.equal(answers.length, 2);
    assert.deepEqual(shown(), ["new"]);
  });

  it("reads the new daemon again after a failed first read", async () => {
    await loadProviders(transportServing([provider({ version: "a" })]));
    let reads = 0;
    const b = {
      async providers() {
        reads += 1;
        if (reads === 1) throw new Error("offline");
        return { providers: [provider({ version: "b" })], hostInstanceId: "h2" };
      },
      async refreshProvider() {
        return { provider: provider({ id: "codex", refIds: ["codex"] }), changed: true };
      }
    } as unknown as AgentChatTransport;
    await loadProviders(b);
    // One refreshed row is not the catalog: the rest is still the left daemon's.
    await refreshProvider(b, "codex");
    await loadProviders(b);
    assert.deepEqual(shown(), ["b"]);
  });
});

describe("a read names what the page holds", () => {
  /** A daemon that answers conditional reads: `revision` is what its content hashes to. */
  function daemon(revision: string | undefined) {
    const queries: Array<{ revision?: string; cwds: string[] }> = [];
    const transport = {
      async providers(_signal: undefined, query: { revision: string; cwds: string }) {
        queries.push({ revision: query.revision, cwds: JSON.parse(query.cwds) });
        return revision !== undefined && query.revision === revision
          ? { unchanged: true, revision }
          : { providers: [provider()], hostInstanceId: "h1", ...(revision === undefined ? {} : { revision }) };
      },
      async refreshProvider() {
        return { provider: provider({ version: "2" }), changed: true };
      }
    } as unknown as AgentChatTransport;
    return { transport, queries };
  }

  it("keeps the rows it holds, across a reconnect, when the daemon says nothing changed", async () => {
    await loadProviders(daemon("r1").transport);
    const held = providersStore.getState().providers;
    const again = daemon("r1");
    await loadProviders(again.transport);
    assert.equal(again.queries[0]!.revision, "r1");
    assert.equal(providersStore.getState().providers, held);
    assert.notEqual(providersStore.getState().loadedAt, null);
    // A row refreshed on its own is not what `r1` names: the next read is a full one.
    await refreshProvider(again.transport, "claude");
    await loadProviders(again.transport, { force: true });
    assert.equal(again.queries[1]!.revision, "");
    assert.equal(providersStore.getState().providers[0]?.version, "1");
  });

  it("reads again for a chat opened in a directory it did not ask for, and only then", async () => {
    const { transport, queries } = daemon("r1");
    await Promise.all([loadProviders(transport), loadProviders(transport, { cwd: "/a" })]);
    await loadProviders(transport, { cwd: "/a" });
    assert.deepEqual(queries.map(({ cwds }) => cwds), [["/a"]]);
    await loadProviders(transport, { cwd: "/b" });
    assert.deepEqual(queries.at(-1)!.cwds, ["/a", "/b"]);
    assert.equal(queries.length, 2);
    // An older daemon sends every overlay, and no revision.
    const older = daemon(undefined);
    await loadProviders(older.transport);
    await loadProviders(older.transport, { cwd: "/c" });
    assert.equal(older.queries.length, 1);
  });
});

describe("refresh appends a provider the catalog has not seen", () => {
  it("appends rather than silently dropping it", async () => {
    await loadProviders(transportServing([provider()]), { force: true });
    assert.equal(providersStore.getState().providers.length, 1);

    const codex = provider({ id: "codex", refIds: ["codex"] });
    await refreshProvider(transportServing([provider()], codex), "codex");
    assert.equal(providersStore.getState().providers.length, 2);
    assert.equal(providerForRefId(providersStore.getState().providers, "codex")?.id, "codex");
  });

  it("still replaces one it already has", async () => {
    await loadProviders(transportServing([provider()]), { force: true });
    const updated = provider({ version: "2" });
    await refreshProvider(transportServing([provider()], updated), "claude");
    assert.equal(providersStore.getState().providers.length, 1);
    assert.equal(providersStore.getState().providers[0]?.version, "2");
  });
});

describe("rate limits", () => {
  it("reports a snapshot's windows under each registry id it serves", async () => {
    const seen: Array<{ refId: string; windows: Array<{ id: string; usedPercent: number }> }> = [];
    setProviderSideEffects({
      onRateLimits: (refId, update) =>
        seen.push({ refId, windows: update.windows.map(({ id, usedPercent }) => ({ id, usedPercent })) })
    });
    await loadProviders(
      transportServing([
        provider({
          refIds: ["claude", "claude-alias"],
          usageLimits: {
            checkedAt: "2026-01-01T00:00:00.000Z",
            windows: [{ id: "w1", kind: "weekly", label: "Weekly", usedPercent: 10 }]
          }
        })
      ]),
      { force: true }
    );
    assert.deepEqual(seen, [
      { refId: "claude", windows: [{ id: "w1", usedPercent: 10 }] },
      { refId: "claude-alias", windows: [{ id: "w1", usedPercent: 10 }] }
    ]);
  });
});

describe("the values the host actually writes reach the toast", () => {
  /**
   * The markings the host writes for a credential failure must reach the toast;
   * the one it writes for non-credential trouble must not.
   */
  const raise = (): Array<{ adapterId: string; agentName: string; message: string; tone: string }> => {
    const raised: Array<{ adapterId: string; agentName: string; message: string; tone: string }> = [];
    setProviderSideEffects({ onAuthError: (error) => raised.push(error) });
    return raised;
  };

  it("toasts end-to-end when the host writes `auth: unauthenticated`", async () => {
    const raised = raise();
    await loadProviders(
      transportServing([
        provider({
          id: "codex",
          refIds: ["codex"],
          status: "error",
          auth: { status: "unauthenticated", label: "Codex sign-in expired." }
        })
      ]),
      { force: true }
    );
    assert.deepEqual(raised, [
      {
        adapterId: "codex",
        agentName: "codex",
        message: "Codex sign-in expired.",
        tone: "sign-in",
        providerStatus: "error",
        authStatus: "unauthenticated"
      }
    ]);
  });

  it("still surfaces `status: error` with auth unresolved — but never as a sign-in demand", async () => {
    const raised = raise();
    await loadProviders(
      transportServing([
        provider({ status: "error", auth: { status: "unknown" }, message: "401 from the API" })
      ]),
      { force: true }
    );
    assert.deepEqual(raised, [
      {
        adapterId: "claude",
        agentName: "claude",
        message: "401 from the API",
        tone: "status",
        providerStatus: "error",
        authStatus: "unknown"
      }
    ]);
  });

  it("stays silent for `status: degraded`, which is not a credential verdict", async () => {
    // The Codex and OpenCode probes set `degraded` for a missing binary or a
    // version advisory. Widening the predicate to cover it would turn every
    // such snapshot into a "sign in again" toast — the failure mode this row
    // must never trade for the one it fixed.
    const raised = raise();
    await loadProviders(
      transportServing([
        provider({
          status: "degraded",
          auth: { status: "unknown" },
          message: "codex is 2 minor versions behind"
        })
      ]),
      { force: true }
    );
    assert.deepEqual(raised, []);
  });

  it("reports a refresh's auth error too, not just the catalog read", async () => {
    await loadProviders(transportServing([provider()]), { force: true });
    const raised = raise();
    await refreshProvider(
      transportServing([provider()], provider({ auth: { status: "unauthenticated" } })),
      "claude"
    );
    assert.equal(raised.length, 1);
    assert.equal(raised[0]!.adapterId, "claude");
    assert.equal(raised[0]!.tone, "sign-in");
  });
});

describe("a provider row from an older host is repaired, never trusted", () => {
  /**
   * a host that survived a deploy runs OLD code, so the wire can hand this
   * client a snapshot shape it predates. Consumers read
   * `provider?.capabilities.showPlanModeToggle` — the `?.` guards the provider,
   * not the block — so one such row used to crash the composer for every thread.
   */
  const load = async (rows: unknown[]): Promise<ProviderSnapshot[]> => {
    await loadProviders(
      {
        async providers() {
          return { providers: rows, hostInstanceId: "h1" };
        }
      } as unknown as AgentChatTransport,
      { force: true }
    );
    return providersStore.getState().providers;
  };

  it("defaults a missing `capabilities` block to the withholding shape", async () => {
    const [row] = await load([
      { id: "claude", refIds: ["claude"], status: "ready", auth: { status: "authenticated" } }
    ]);
    assert.ok(row, "the row survives rather than being dropped");
    assert.equal(row.capabilities.showPlanModeToggle, false);
    assert.equal(row.capabilities.reportsContextWindow, false);
    assert.equal(row.capabilities.supportsConversationRollback, false);
    assert.equal(row.capabilities.sessionModelSwitch, "unsupported");
  });

  it("keeps what a partial `capabilities` block does carry", async () => {
    const [row] = await load([
      {
        id: "claude",
        refIds: ["claude"],
        capabilities: { sessionModelSwitch: "in-session", showPlanModeToggle: true }
      }
    ]);
    assert.equal(row?.capabilities.sessionModelSwitch, "in-session");
    assert.equal(row?.capabilities.showPlanModeToggle, true);
    // Absent from the older block, so it withholds rather than guesses.
    assert.equal(row?.capabilities.reportsContextWindow, false);
  });

  it("defaults the list fields so `.map` on them cannot throw", async () => {
    const [row] = await load([{ id: "grok", capabilities }]);
    assert.deepEqual(row?.models, []);
    assert.deepEqual(row?.slashCommands, []);
    assert.deepEqual(row?.skills, []);
    // An empty `refIds` would orphan the row from every lookup and from the
    // rate-limit fan-out, so it falls back to the adapter id.
    assert.deepEqual(row?.refIds, ["grok"]);
  });

  it("repairs a missing `auth` block into `unknown` rather than toasting or crashing", async () => {
    const raised: string[] = [];
    setProviderSideEffects({ onAuthError: ({ message }) => raised.push(message) });
    const [row] = await load([{ id: "claude", refIds: ["claude"], status: "ready", capabilities }]);
    assert.equal(row?.auth.status, "unknown");
    assert.deepEqual(raised, [], "an unreadable auth block is not a sign-in verdict");
  });

  it("drops only the rows that cannot be repaired, keeping the rest of the catalog", async () => {
    const rows = await load([
      null,
      { refIds: ["claude"] },
      { id: "codex", refIds: ["codex"], capabilities }
    ]);
    assert.deepEqual(
      rows.map((row) => row?.id),
      ["codex"]
    );
  });
});

describe("`capabilities.goals` is validated field-wise; a malformed block is absent", () => {

  it("a row from the catalog read is repaired the same way", async () => {
    await loadProviders(
      transportServing([
        provider({
          capabilities: { ...capabilities, goals: { command: "host" } } as unknown as AdapterCapabilities
        })
      ]),
      { force: true }
    );
    const [row] = providersStore.getState().providers;
    assert.ok(row);
    assert.equal(row.capabilities.goals, undefined);
  });
});
