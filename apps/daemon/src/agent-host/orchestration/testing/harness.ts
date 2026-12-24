/**
 * Agent host — the orchestration test harness (spec §9).
 *
 * Ported in spirit from T3 Code (MIT):
 * `apps/server/integration/OrchestrationEngineHarness.integration.ts`
 * (`waitForReceipt` / `drainProviderRuntime` — the handles a test waits on
 * instead of sleeping).
 *
 * Wires a real {@link createOrchestrator} onto the in-memory fakes, a scripted
 * adapter, a manual clock, and hands back the drain
 * seams. No test that uses it needs a timeout to pass.
 */

import type {
  AgentAdapterId,
  DomainEvent,
  ProviderSnapshot,
  RuntimeEvent
} from "@orquester/api/agent-chat";

import type { HostThreadProfile, HostThreadServerPool } from "../../host-protocol.ts";
import type { ThreadIndex } from "../../index/index.ts";
import type { ProviderSnapshotRegistry } from "../../services.ts";
import { createLivenessRegistry } from "../liveness.ts";
import {
  createOrchestrator,
  type HostThreadStore,
  type Orchestrator,
  type OrchestratorOptions
} from "../orchestrator.ts";
import {
  createFakeCheckpointService,
  createMemoryLaunchConfigStore,
  createFakeIngestion,
  createFakeThreadStore,
  createRecordingLogger,
  createTestClock,
  createTestIdGen,
  type FakeCheckpointService,
  type FakeIngestion,
  type FakeThreadStore,
  type RecordingLogger,
  type TestClock
} from "./fakes.ts";
import {
  type LaunchConfigStore,
  type ThreadLaunchConfig
} from "../launch-config.ts";
import { createScriptedAdapter, type ScriptedAdapter } from "./scripted-adapter.ts";

/**
 * `S` is the store the orchestrator runs on: the in-memory fake unless a test
 * hands in another — an earlier host's fake, or the real one
 * (`createThreadStore`) where what is under test is the store's own path.
 */
export interface TestHostOptions<S extends HostThreadStore = FakeThreadStore> {
  adapters?: Partial<Record<AgentAdapterId, ScriptedAdapter>>;
  /** Reuse a store from an earlier host, to assert a restart (§3.3), or run on the real one. */
  store?: S;
  continuationEnabled?: (projectPath: string) => boolean;
  isThreadClosed?: (threadId: string) => boolean;
  /** Leave the gate shut so queue-before-ready can be asserted. */
  openGate?: boolean;
  /** Reuse a launch-config store, to assert what survives a host restart. */
  launchConfigs?: LaunchConfigStore & { readonly entries: Map<string, ThreadLaunchConfig> };
  /** The production thread-index interface (design 2026-09-23, C). */
  index?: ThreadIndex;
  /** Told on every host-initiated interrupt (session tools, design 2026-10-14 §1.1). */
  onTurnInterrupt?: (threadId: string) => void;
  /** Unified MCP §9.3: the session-tool list moved and needs a restart at the next idle point. */
  sessionToolsStale?: (threadId: string) => boolean;
  /** The user's autocompact limits, read at every ensure. */
  autoCompactLimits?: OrchestratorOptions["autoCompactLimits"];
  /** boxes: told of every live turn start (a box thread's config-change mark). */
  onTurnStarted?: OrchestratorOptions["onTurnStarted"];
  /** The orchestrator's `secrets` option (fork links, MCP App answers). */
  secrets?: OrchestratorOptions["secrets"];
  /** Where a transcript fork's handoff waits (default: in memory). */
  forkHandoffs?: OrchestratorOptions["forkHandoffs"];
  /**
   * Agent Profiles: the daemon's refresh before a profile thread's session start. Default: a
   * daemon that answers the thread's launch config as it stands (the same version, nothing moved).
   */
  launchProfile?: OrchestratorOptions["launchProfile"];
  /** Host updates (spec 2026-11-01 P2.3): the threads this host owns, and whether it retires. */
  ownership?: OrchestratorOptions["ownership"];
  /** Host updates (P2.3 R19): told of every release. */
  onThreadReleased?: OrchestratorOptions["onThreadReleased"];
  /** Host updates (P2.3 R17): what an adoption stops of the previous owner's processes. */
  stopForeignProviderProcesses?: OrchestratorOptions["stopForeignProviderProcesses"];
}

export interface TestHost<S extends HostThreadStore = FakeThreadStore> {
  orchestrator: Orchestrator;
  adapter: ScriptedAdapter;
  adapters: Map<AgentAdapterId, ScriptedAdapter>;
  store: S;
  ingestion: FakeIngestion;
  checkpoints: FakeCheckpointService;
  snapshots: ProviderSnapshotRegistry & {
    set(snapshot: ProviderSnapshot): void;
    applyAuthStatus?(adapterId: AgentAdapterId, event: RuntimeEvent): void;
  };
  logger: RecordingLogger;
  launchConfigs: LaunchConfigStore & { readonly entries: Map<string, ThreadLaunchConfig> };
  clock: TestClock;
  /** Every event published to subscribers, in order. */
  published: DomainEvent[];
  createThread(input?: {
    threadId?: string;
    refId?: string;
    cwd?: string;
    accountId?: string;
    home?: "system" | "account";
    /** §6.1 create-time resume, for the E5/E6 paths. */
    resume?: { home: "system" | "account"; conversationId: string };
    launchEnv?: Record<string, string>;
    unsetEnv?: string[];
    homePath?: string;
    serverPool?: HostThreadServerPool;
    profile?: HostThreadProfile;
  }): Promise<string>;
  settle(): Promise<void>;
  stop(): Promise<void>;
}

function createStubSnapshotRegistry(): ProviderSnapshotRegistry & {
  set(snapshot: ProviderSnapshot): void;
  applyAuthStatus?(adapterId: AgentAdapterId, event: RuntimeEvent): void;
} {
  const snapshots = new Map<AgentAdapterId, ProviderSnapshot>();
  const listeners = new Set<(adapterId: AgentAdapterId) => void>();
  return {
    set(snapshot: ProviderSnapshot): void {
      snapshots.set(snapshot.id, snapshot);
    },
    all: () => [...snapshots.values()],
    get: (adapterId) => snapshots.get(adapterId) ?? null,
    async refresh(adapterId) {
      const snapshot = snapshots.get(adapterId);
      if (!snapshot) throw new Error(`no snapshot for ${adapterId}`);
      return snapshot;
    },
    ensureWorkspaceSnapshot() {},
    applyUsageLimits() {},
    onChange(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    }
  };
}

export function createTestHost<S extends HostThreadStore = FakeThreadStore>(
  options: TestHostOptions<S> = {}
): TestHost<S> {
  const clock = createTestClock(1_700_000_000_000);
  const ids = createTestIdGen();
  const logger = createRecordingLogger();
  // Without one handed in, `S` is the default: the fake.
  const store = options.store ?? (createFakeThreadStore() as HostThreadStore as S);
  const checkpoints = createFakeCheckpointService();
  const snapshots = createStubSnapshotRegistry();
  const launchConfigs = options.launchConfigs ?? createMemoryLaunchConfigStore();
  const liveness = createLivenessRegistry({ clock });

  const adapters = new Map<AgentAdapterId, ScriptedAdapter>();
  for (const [id, adapter] of Object.entries(options.adapters ?? {})) {
    adapters.set(id as AgentAdapterId, adapter);
  }
  if (adapters.size === 0) {
    adapters.set("claude", createScriptedAdapter({ id: "claude" }));
  }
  const adapter = adapters.values().next().value as ScriptedAdapter;

  let orchestrator: Orchestrator;
  const ingestion = createFakeIngestion({
    sink: (threadId, events) => orchestrator.ingestionSink(threadId, events)
  });

  orchestrator = createOrchestrator({
    store,
    ingestion,
    checkpoints,
    liveness,
    snapshots,
    adapters,
    logger,
    hostInstanceId: "host-test",
    adapterForRefId: (refId) =>
      adapters.has(refId as AgentAdapterId) ? (refId as AgentAdapterId) : null,
    // Mirrors `main.ts`: the daemon's resolved `homePath` is the authority.
    resolveHome: async ({ home, accountId, threadId }) => {
      const launch = orchestrator.launchConfig(threadId);
      return {
        kind: home,
        ...(home === "account" ? { accountId } : {}),
        path: launch?.homePath ?? `/tmp/home/${accountId}`
      };
    },
    ...(options.continuationEnabled ? { continuationEnabled: options.continuationEnabled } : {}),
    ...(options.isThreadClosed ? { isThreadClosed: options.isThreadClosed } : {}),
    ...(options.index ? { index: options.index } : {}),
    ...(options.onTurnInterrupt ? { onTurnInterrupt: options.onTurnInterrupt } : {}),
    ...(options.sessionToolsStale ? { sessionToolsStale: options.sessionToolsStale } : {}),
    ...(options.autoCompactLimits ? { autoCompactLimits: options.autoCompactLimits } : {}),
    ...(options.onTurnStarted ? { onTurnStarted: options.onTurnStarted } : {}),
    ...(options.secrets ? { secrets: options.secrets } : {}),
    ...(options.forkHandoffs ? { forkHandoffs: options.forkHandoffs } : {}),
    ...(options.ownership ? { ownership: options.ownership } : {}),
    ...(options.onThreadReleased ? { onThreadReleased: options.onThreadReleased } : {}),
    ...(options.stopForeignProviderProcesses ? { stopForeignProviderProcesses: options.stopForeignProviderProcesses } : {}),
    launchProfile:
      options.launchProfile ??
      (async (threadId) => {
        const { profile, profileUnreadable: _unreadable, ...fields } = launchConfigs.entries.get(threadId) ?? {};
        // A launch config that lost its profile: a daemon that cannot help (the start refuses).
        if (profile === undefined) return { kind: "unavailable", reason: "the test daemon knows no profile" };
        return { kind: "launch", launch: { profile, ...fields } };
      }),
    launchConfigs,
    clock,
    ids
  });

  if (options.openGate !== false) {
    orchestrator.openGate();
  }

  const published: DomainEvent[] = [];

  const host: TestHost<S> = {
    orchestrator,
    adapter,
    adapters,
    store,
    ingestion,
    checkpoints,
    snapshots,
    logger,
    launchConfigs,
    clock,
    published,
    async createThread(input = {}): Promise<string> {
      const threadId = input.threadId ?? "thread-1";
      await orchestrator.createThread({
        threadId,
        projectPath: "/work/project",
        cwd: input.cwd ?? "/work/project",
        title: "Test thread",
        refId: input.refId ?? adapter.id,
        accountId: input.accountId ?? "acc1",
        home: input.home ?? "account",
        modelSelection: { model: "test-model" },
        runtimeMode: "approval-required",
        ...(input.resume ? { resume: input.resume } : {}),
        ...(input.launchEnv ? { launchEnv: input.launchEnv } : {}),
        ...(input.unsetEnv ? { unsetEnv: input.unsetEnv } : {}),
        ...(input.homePath ? { homePath: input.homePath } : {}),
        ...(input.serverPool ? { serverPool: input.serverPool } : {}),
        ...(input.profile ? { profileId: input.profile.profileId, profile: input.profile } : {})
      });
      await orchestrator.subscribe(threadId, {
        onEvents: (events) => {
          published.push(...events);
        }
      });
      return threadId;
    },
    async settle(): Promise<void> {
      await orchestrator.drain();
    },
    async stop(): Promise<void> {
      for (const scripted of adapters.values()) {
        scripted.close();
      }
      await orchestrator.stop();
    }
  };

  return host;
}
