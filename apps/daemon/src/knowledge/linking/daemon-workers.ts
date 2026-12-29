/**
 * Knowledge Graph linking — worker chats through the daemon's own API (`DaemonApi`), exactly the
 * way the workflow Agent block starts its unattended chats (`workflows/agent/create.ts`,
 * `executor.ts`): `POST /api/sessions` with
 *
 * - `kind: "agent-chat"`, `refId: "claude"`, an EXPLICIT `accountId` (the selection's), the
 *   indexing model, `runtimeMode: "full-access"`, `unattended: true`;
 * - `owner: {kind: "knowledge-indexer", runId}` — the session is the plugin's (never pushed, never
 *   a recent project, its usage-limit recovery left to this pool, hidden from the sidebar because
 *   its project is no project);
 * - `projectPath` = `cwd` = the plugin's empty workers dir (no project files, no CLAUDE.md);
 * - `profileId` = the managed "Knowledge indexer" profile (no items, no built-in tools).
 *
 * Then one turn (`KNOWLEDGE_WORKER_PROMPT`); the chat works through the worker tools inside it.
 * Accounts come from the Agent block's selection and failover (`select.ts`, `failover.ts`) over
 * the settings' account policy (`settings.accountPolicy`: strategy, allow-list or fixed order,
 * System login, usage caps, unknown usage — a legacy `accountId` read as its policy), with the
 * workflows' shared cooldowns. The watch is the Agent block's unattended
 * watcher (`watch.ts`); an open question or approval (none is expected) is answered the way a
 * workflow answers it.
 */

import {
  type CreateSessionRequest,
  type KnowledgeSessionOwner,
  type KnowledgeSettings,
  type SessionSummary
} from "@orquester/api";
import type { AgentChainEntry } from "@orquester/config";
import { listSessions, readThread, sendCommand, ToolError, type DaemonApi } from "../../chat-client/index.ts";
import type { AccountsReader, Clock, CooldownStore, UsageReader } from "../../workflows/contracts.ts";
import type { AgentBaseline } from "../../workflows/agent/classify.ts";
import { AgentCatalog, createSession, profileRefusalMessage } from "../../workflows/agent/create.ts";
import { candidateKey, coolDown, pickCandidate, type AgentCandidate, type CandidateCheck, type FailoverDeps, type FailoverMemory } from "../../workflows/agent/failover.ts";
import { cooldownSubject } from "../../workflows/agent/families.ts";
import { autonomousAnswers, autonomousDecision, waitForIdle, watchAgent, type GoalResumeWait } from "../../workflows/agent/watch.ts";
import { KNOWLEDGE_WORKER_PROMPT } from "./indexer-profile.ts";
import { WorkerStartError, type WorkerCandidate, type WorkerOutcome, type WorkerPick, type WorkerSessionPort } from "./workers.ts";

/** The agent of every worker chat. */
const WORKER_AGENT = "claude";
/** The indexing model when the settings name none (a Sonnet-class model). */
const DEFAULT_KNOWLEDGE_MODEL = "sonnet";
/** A worker's turn never runs this long; past it the chat is treated as failed. */
const WATCH_DEADLINE_MS = 24 * 60 * 60_000;
/** How long an interrupted turn may take to end (the session's events end the wait sooner). */
const INTERRUPT_WAIT_MS = 60_000;
/**
 * A worker chat is watched from its beginning: its one turn is the pool's, so whatever its thread
 * says counts, also what it said while no daemon watched it.
 */
const FROM_THE_BEGINNING: AgentBaseline = { turn: { turnId: null, completedAt: null, running: false }, lastItemId: null, at: new Date(0).toISOString() };

export interface DaemonWorkerCandidate extends WorkerCandidate {
  agent: AgentCandidate;
}

export interface DaemonWorkerSessionsDeps {
  /** The always-on unix-socket app's client (`createInternalDaemonApi`). */
  api: DaemonApi;
  accounts: AccountsReader;
  usage: UsageReader;
  /** The workflows' shared cooldown store: a limit hit here cools the account for them too. */
  cooldowns: CooldownStore;
  clock: Clock;
  settings: () => KnowledgeSettings;
  /** `knowledgeWorkersDir(appdir)`, created by the caller. */
  workDir: string;
  /** Ensures the managed "Knowledge indexer" profile; answers its id. */
  ensureProfile: () => Promise<string>;
}

function workerModel(settings: KnowledgeSettings): string {
  return settings.model?.trim() || DEFAULT_KNOWLEDGE_MODEL;
}

/**
 * The selection chain for the current settings: one Claude entry with the settings' account
 * policy as it is (a legacy `accountId` was already mapped to its policy when the settings were read).
 */
function knowledgeWorkerChain(settings: KnowledgeSettings): AgentChainEntry[] {
  return [{ agent: WORKER_AGENT, model: workerModel(settings), options: [], accounts: settings.accountPolicy }];
}

function chosen(agent: AgentCandidate): WorkerPick<DaemonWorkerCandidate> {
  return { kind: "chosen", candidate: { accountId: agent.accountId, model: agent.model, agent } };
}

export function createDaemonWorkerSessions(deps: DaemonWorkerSessionsDeps): WorkerSessionPort<DaemonWorkerCandidate> {
  const failover: FailoverDeps = { usage: deps.usage, accounts: deps.accounts, cooldowns: deps.cooldowns, clock: deps.clock };

  return {
    async pick(memory: FailoverMemory, busy: ReadonlyMap<string, number>): Promise<WorkerPick<DaemonWorkerCandidate>> {
      const chain = knowledgeWorkerChain(deps.settings());
      const catalog = new AgentCatalog(deps.api);
      const check = (candidate: AgentCandidate) => catalog.check(candidate);
      // The chats spread over the accounts: an eligible account with the fewest of this pool's chats
      // first, the policy's order among equals. Usage readings lag minutes behind, so the policy
      // alone puts every chat of a burst on the same account. Each level is tried on a copy of the
      // memory (passing over a busier account is no failure); the last try is the plain selection.
      const levels = [...new Set([0, ...busy.values()])].sort((a, b) => a - b).slice(0, -1);
      for (const level of levels) {
        const spread = await pickCandidate(failover, chain, structuredClone(memory), 0, async (candidate): Promise<CandidateCheck> =>
          (busy.get(candidate.accountId) ?? 0) > level
            ? { ok: false, scope: "account", skip: { agent: candidate.agent, accountId: candidate.accountId, why: "unavailable", detail: "busier than another account" } }
            : check(candidate)
        );
        if (spread.kind === "chosen") return chosen(spread.candidate);
      }
      const pick = await pickCandidate(failover, chain, memory, 0, check);
      if (pick.kind === "none") {
        const resumesAt = pick.decision.earliestResetAt ?? null;
        return { kind: "none", reason: resumesAt ? "usage-limit" : "no-account", resumesAt, message: pick.decision.reason };
      }
      return chosen(pick.candidate);
    },

    async start({ candidate, runId, memory }): Promise<{ sessionId: string }> {
      let profileId: string;
      try {
        profileId = await deps.ensureProfile();
      } catch (error) {
        throw new WorkerStartError(`The Knowledge indexer profile could not be prepared: ${error instanceof Error ? error.message : String(error)}`, true);
      }
      const owner: KnowledgeSessionOwner = { kind: "knowledge-indexer", runId };
      const agent = candidate.agent;
      const body: CreateSessionRequest = {
        kind: "agent-chat",
        refId: agent.agent,
        projectPath: deps.workDir,
        cwd: deps.workDir,
        title: `Knowledge indexer · ${runId}`,
        accountId: agent.accountId,
        profileId,
        chat: {
          accountId: agent.accountId,
          modelSelection: { model: agent.model, options: agent.options },
          runtimeMode: "full-access",
          unattended: true
        },
        owner
      };
      let summary: SessionSummary;
      try {
        summary = await createSession(deps.api, body);
      } catch (error) {
        if (!(error instanceof ToolError)) throw error;
        const refused = profileRefusalMessage(error.code, error.message, profileId);
        if (refused !== null) throw new WorkerStartError(refused, true);
        if (error.code !== "HOST_UNAVAILABLE") {
          // The daemon refused this launch (a gate, a missing account): pass the account over.
          const key = candidateKey(agent);
          if (!memory.unusable.includes(key)) memory.unusable.push(key);
        }
        throw new WorkerStartError(`The worker chat could not be created: ${error.message}`, false);
      }
      try {
        await sendCommand(deps.api, summary.id, "turn", { input: KNOWLEDGE_WORKER_PROMPT, interactionMode: "default" });
      } catch (error) {
        await closeSession(deps.api, summary.id);
        throw new WorkerStartError(`The worker chat could not be started: ${error instanceof Error ? error.message : String(error)}`, false);
      }
      return { sessionId: summary.id };
    },

    async watch(sessionId: string, signal: AbortSignal): Promise<WorkerOutcome> {
      const handled = new Set<string>();
      let goalResume: GoalResumeWait | undefined;
      const deadlineAt = new Date(deps.clock.now().getTime() + WATCH_DEADLINE_MS);
      for (;;) {
        const outcome = await watchAgent({ api: deps.api, sessionId, baseline: FROM_THE_BEGINNING, clock: deps.clock, signal, deadlineAt, whenOnlyWatchLoopsRemain: "finish", handled, ...(goalResume ? { goalResume } : {}) });
        switch (outcome.kind) {
          case "goal-resume":
            goalResume = outcome.wait ?? undefined;
            continue;
          case "account": // Only answered to a caller that names the account it expects.
            continue;
          case "done":
          case "plan":
            return { kind: "done" };
          case "failure":
            return {
              kind: "limit",
              reason: outcome.failure.reason,
              ...(outcome.failure.resetsAt ? { resetsAt: outcome.failure.resetsAt } : {}),
              message: outcome.failure.message
            };
          case "question":
            handled.add(outcome.request.requestId);
            await sendCommand(deps.api, sessionId, "answer", { requestId: outcome.request.requestId, answers: autonomousAnswers(outcome.request) }).catch(() => undefined);
            continue;
          case "approval":
            handled.add(outcome.request.requestId);
            await sendCommand(deps.api, sessionId, "approval", { requestId: outcome.request.requestId, decision: autonomousDecision(outcome.request) }).catch(() => undefined);
            continue;
          case "failed":
            return { kind: "failed", message: outcome.message };
          case "closed":
            return { kind: "closed" };
          case "timeout":
            return { kind: "failed", message: "The worker chat ran longer than a day." };
          case "cancelled":
            return { kind: "cancelled" };
        }
      }
    },

    async coolDown(accountId, memory, outcome): Promise<void> {
      const model = workerModel(deps.settings());
      const { family, account } = cooldownSubject(WORKER_AGENT, model, accountId);
      await coolDown(failover, memory, { chainIndex: 0, agent: WORKER_AGENT, model, options: [], accountId, family, cooldownAccount: account }, {
        reason: outcome.reason,
        ...(outcome.resetsAt ? { resetsAt: outcome.resetsAt } : {}),
        message: outcome.message
      });
    },

    async usage(sessionId: string): Promise<{ in: number; out: number }> {
      const snapshot = await readThread(deps.api, sessionId);
      let tokensIn = 0;
      let tokensOut = 0;
      for (const turn of snapshot.turns) {
        const usage = turn.tokenUsage;
        if (!usage) continue;
        // `inputTokens` already holds the cache reads and writes (the adapters' convention, see
        // `mcp/usage-view.ts`); a partial record without it counts what it does report.
        tokensIn += usage.inputTokens ?? (usage.cachedInputTokens ?? 0) + (usage.cacheCreationTokens ?? 0);
        tokensOut += usage.outputTokens ?? 0;
      }
      return { in: tokensIn, out: tokensOut };
    },

    async interrupt(sessionId: string): Promise<void> {
      try {
        await sendCommand(deps.api, sessionId, "interrupt", {}, { retryDelayMs: () => 0 });
      } catch {
        // No turn to interrupt, or the chat is gone: nothing to wait for.
        return;
      }
      // The turn reports its usage when it ends: wait for that on the session's events (the
      // watcher's bus subscription and clock timers; bounded), never a fixed sleep.
      const until = new Date(deps.clock.now().getTime() + INTERRUPT_WAIT_MS);
      await waitForIdle({ api: deps.api, sessionId, clock: deps.clock, signal: new AbortController().signal, until }).catch(() => undefined);
    },

    async stop(sessionId: string): Promise<void> {
      await closeSession(deps.api, sessionId);
    },

    async isRunning(sessionId: string): Promise<boolean> {
      const s = (await listSessions(deps.api)).find((session) => session.id === sessionId);
      if (!s) return false;
      return s.latestTurn?.state === "running" || s.latestTurn?.state === "pending" || s.chatSessionStatus === "running" || s.chatSessionStatus === "starting";
    }
  };
}

async function closeSession(api: DaemonApi, sessionId: string): Promise<void> {
  try {
    await api.request("DELETE", `/api/sessions/${encodeURIComponent(sessionId)}`);
  } catch {
    // A tab that is already gone, or a host that is down: nothing left to close.
  }
}
