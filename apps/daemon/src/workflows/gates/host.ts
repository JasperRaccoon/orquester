// Automated workflows — gates: the engine's gate records. One host per engine;
// the engine hands it a narrow view of each active run (`GateRunAccess`). Every change to a gate goes
// through here: it is made on the run's record, PERSISTED (the run's save), published, and only then
// are the waiters (the gate executor, a loop-limit wait) woken and the person pushed — so a decision is
// on disk before the engine moves on, and a restart re-arms exactly what was recorded. A change that
// cannot be written is undone and refused; until it is written, the waiters read the gate as it was.
//
// The first decision wins: JavaScript runs each check-and-set to completion, so of two decisions the
// second always finds the first, waits until it is written and answers `alreadyDecided`.

import {
  isGateWaiting,
  type DecideWorkflowGateRequest,
  type DecideWorkflowGateResponse,
  type ListWorkflowGatesResponse,
  type Workflow,
  type WorkflowGateChoiceView,
  type WorkflowGateDecision,
  type WorkflowGateState,
  type WorkflowRunStartedBy
} from "@orquester/api";
import type { CallerPrincipal } from "@orquester/api/agent-chat";
import { resolve } from "node:path";

import type { Clock, GateChange, GateServices, MintId, PersistedRun, WorkflowLogger, WorkflowNotifier } from "../contracts.ts";
import { EngineStoppedError, rootRun, sleepUntil, WaitNotSavedError } from "../run-context.ts";
import {
  actorFor,
  clipChars,
  decisionFrom,
  extrasOf,
  GateRefusal,
  normalizeComment,
  ownGateCounts,
  PERSON_LABEL,
  personDeadline,
  waitingOnFor
} from "./state.ts";

/** One active run, as the gate host sees it (the engine builds it). */
export interface GateRunAccess {
  /** The live record: changes made here are what the next save writes. */
  readonly run: PersistedRun;
  /** The definition the run executes. */
  readonly workflow: Workflow;
  alive(): boolean;
  redact<T>(value: T): T;
  /** Persist the run (coalesced); resolves with null once the state asked for is written, else with why it was not. */
  save(): Promise<string | null>;
  /**
   * A gate (or, without an id, only the run's summary) changed: publish it, and persist it unless
   * `persist` is false (the caller's own next save writes it).
   */
  touched(gateId?: string, persist?: boolean): void;
  parent(): GateRunAccess | null;
  children(): GateRunAccess[];
}

export interface GateHostDeps {
  clock: Clock;
  mintId: MintId;
  logger: WorkflowLogger;
  access(runId: string): GateRunAccess | null;
  activeRuns(): GateRunAccess[];
  /** A run's record from disk (one this engine does not hold). */
  loadRun(runId: string): Promise<PersistedRun | null>;
  /** Retained runs for `listGates({includeDecided})` (newest first, bounded by the caller). */
  retainedRuns(): Promise<PersistedRun[]>;
  notifier(): WorkflowNotifier | undefined;
  /** The engine no longer writes: a decision could not be persisted. */
  stopped(): boolean;
}

/** A person-only gate opened by the engine itself (a loop edge at its limit). */
export interface OpenPersonGateSpec {
  /**
   * The gate's id, when the caller minted and persisted it first (a loop-limit wait records it on
   * its block before the gate exists, so a restart in between opens that same gate); else minted.
   */
  gateId?: string;
  /** The block the gate belongs to (the loop edge's source). */
  nodeId: string;
  /** Its pass. */
  pass?: number;
  source: "gate" | "loop_limit";
  /** The loop edge that reached its limit. */
  edgeId?: string;
  question: string;
  details?: string;
  choices: WorkflowGateChoiceView[];
}

/** How a programmatic gate ended. */
export type PersonGateResult =
  | { kind: "decided"; decision: WorkflowGateDecision; gate: WorkflowGateState }
  | { kind: "expired"; gate: WorkflowGateState }
  | { kind: "cancelled" };

export interface GateHost extends GateServices {
  /** The route's decide: authorization from the daemon's records (`actorFor`), first wins. */
  decideRequest(runId: string, gateId: string, request: DecideWorkflowGateRequest, principal: CallerPrincipal): Promise<DecideWorkflowGateResponse>;
  list(query: { projectPath?: string; includeDecided?: boolean }): Promise<ListWorkflowGatesResponse>;
  /** Every waiting gate of a run that is ending: cancelled (before its final save). */
  cancelAll(runId: string): void;
  /** The first waiting gate of a run or its children (the overlap skip's reason). */
  waitingGateOf(runId: string): WorkflowGateState | undefined;
  /**
   * Engine-internal (loop limits): open a person-decided gate on a block — persisted, then the
   * person is pushed. Its deadline is the 7-day maximum (then it expires). Throws
   * `WaitNotSavedError` when it could not be written: the caller cancels it.
   */
  openPersonGate(runId: string, spec: OpenPersonGateSpec): Promise<WorkflowGateState>;
  /**
   * Engine-internal: wait for a gate's decision — also after a restart (its deadline re-armed from
   * the record). Resolves `cancelled` when `signal` aborts or the run ends.
   */
  awaitGate(runId: string, gateId: string, signal: AbortSignal): Promise<PersonGateResult>;
}

const ESCALATION_REASON_CHARS = 500;

export function createGateHost(deps: GateHostDeps): GateHost {
  const { clock, logger } = deps;
  const waiters = new Map<string, Set<(change: GateChange) => void>>();
  const key = (runId: string, gateId: string): string => `${runId}\u0000${gateId}`;

  const record = (a: GateRunAccess, gateId: string): WorkflowGateState | undefined => {
    const gates = a.run.gates;
    return gates !== undefined && Object.hasOwn(gates, gateId) ? gates[gateId] : undefined;
  };

  /** Changes being written, by gate: the gate as it was, and the save that settles them. */
  const unsaved = new Map<string, { before: WorkflowGateState; saved: Promise<string | null> }>();

  /** The gate as its waiters may act on it: without a change that is not on disk yet. */
  const settledRecord = (a: GateRunAccess, gateId: string): WorkflowGateState | undefined => unsaved.get(key(a.run.id, gateId))?.before ?? record(a, gateId);

  const emit = (runId: string, gateId: string, change: GateChange): void => {
    const set = waiters.get(key(runId, gateId));
    if (!set) return;
    waiters.delete(key(runId, gateId));
    for (const wake of set) wake(change);
  };

  const timeoutOf = (a: GateRunAccess, gate: WorkflowGateState) => {
    if (gate.source !== "gate") return undefined;
    const node = a.workflow.nodes.find((candidate) => candidate.id === gate.nodeId);
    return node?.type === "gate" ? node.config.timeout : undefined;
  };

  /** The block's WaitingOn follows the record's phase (a gate block's own gate only). */
  const syncWaitingOn = (a: GateRunAccess, gate: WorkflowGateState): void => {
    const block = a.run.blocks[gate.nodeId];
    if (block?.waitingOn?.kind !== "gate" || block.waitingOn.gateId !== gate.gateId) return;
    block.waitingOn = waitingOnFor(gate, extrasOf(block.waitingOn));
  };

  /** Recompute a run's pending counts (own gates plus its children's) and its ancestors'. */
  const refreshCounts = (a: GateRunAccess, persist = true): void => {
    const own = ownGateCounts(a.run.gates);
    let pending = own.pending;
    let person = own.person;
    for (const child of a.children()) {
      pending += child.run.pendingGates ?? 0;
      person += child.run.pendingPersonGates ?? 0;
    }
    if ((a.run.pendingGates ?? 0) === pending && (a.run.pendingPersonGates ?? 0) === person) return;
    if (pending > 0) a.run.pendingGates = pending;
    else delete a.run.pendingGates;
    if (person > 0) a.run.pendingPersonGates = person;
    else delete a.run.pendingPersonGates;
    a.touched(undefined, persist);
    // A parent's counts are its own record: always saved (its child's record is the child's save).
    const parent = a.parent();
    if (parent) refreshCounts(parent);
  };

  const changed = (a: GateRunAccess, gate: WorkflowGateState, persist = true): void => {
    syncWaitingOn(a, gate);
    a.touched(gate.gateId, persist);
    refreshCounts(a, persist);
  };

  /** Publish and write the change just made to `gate`; one that cannot be written is undone and throws. */
  const commit = async (a: GateRunAccess, gate: WorkflowGateState, before: WorkflowGateState): Promise<void> => {
    changed(a, gate);
    const pending = { before, saved: a.save() };
    unsaved.set(key(a.run.id, gate.gateId), pending);
    const failed = await pending.saved;
    unsaved.delete(key(a.run.id, gate.gateId));
    if (failed === null) return;
    // A run that ended meanwhile keeps the change: its final save writes it.
    if (a.alive()) {
      a.run.gates![gate.gateId] = pending.before;
      changed(a, pending.before);
    }
    throw new WaitNotSavedError(failed);
  };

  /** A request's change: one that was not written is refused, so the caller sends it again. */
  const requested = async <T>(what: string, change: Promise<T>): Promise<T> => {
    try {
      return await change;
    } catch (error) {
      if (error instanceof WaitNotSavedError) throw new GateRefusal(503, "WORKFLOWS_UNAVAILABLE", `The ${what} could not be saved (${error.detail}); send it again.`);
      throw error;
    }
  };

  const rootOf = (a: GateRunAccess): GateRunAccess => rootRun(a, (run) => run.parent());

  const notifyPerson = async (runId: string, gateId: string): Promise<void> => {
    const a = deps.access(runId);
    if (!a || !a.alive()) return;
    const gate = record(a, gateId);
    if (!gate || !isGateWaiting(gate) || gate.phase !== "person" || gate.test === true) return;
    const phaseStart = gate.phaseStartedAt ?? gate.openedAt;
    if (a.run.gateNotices?.[gateId] === phaseStart) return;
    const notifier = deps.notifier();
    try {
      notifier?.gateWaiting?.(structuredClone(gate), a.workflow);
    } catch (error) {
      logger.warn("workflow gate push failed", { runId, gateId, error: error instanceof Error ? error.message : String(error) });
    }
    // At least once: a restart before this lands pushes the phase again, never not at all.
    a.run.gateNotices = { ...(a.run.gateNotices ?? {}), [gateId]: phaseStart };
    await a.save();
  };

  const decide = async (
    runId: string,
    gateId: string,
    decision: WorkflowGateDecision,
    opts: { byDecider: boolean }
  ): Promise<{ decision: WorkflowGateDecision; alreadyDecided: boolean }> => {
    const a = deps.access(runId);
    if (!a || !a.alive()) throw new GateRefusal(409, "RUN_NOT_ACTIVE", "The run is no longer active.");
    const gate = record(a, gateId);
    if (!gate) throw new GateRefusal(404, "GATE_NOT_FOUND", `No gate "${gateId}" in run "${runId}".`);
    if (gate.decision !== undefined) return { decision: structuredClone(gate.decision), alreadyDecided: true };
    if (!isGateWaiting(gate)) throw new GateRefusal(409, "RUN_NOT_ACTIVE", gate.expired ? "The gate expired before a decision." : "The gate was cancelled with its run.");
    if (deps.stopped()) throw new GateRefusal(503, "ENGINE_UNAVAILABLE", "The workflow engine is stopping; decide again once it is back.");
    const before = structuredClone(gate);
    gate.decision = a.redact(structuredClone(decision));
    await commit(a, gate, before);
    emit(runId, gateId, { kind: "decided", byDecider: opts.byDecider });
    return { decision: structuredClone(gate.decision), alreadyDecided: false };
  };

  const escalate = async (runId: string, gateId: string, reason: string, opts: { byDecider: boolean }): Promise<WorkflowGateState | null> => {
    while (unsaved.has(key(runId, gateId))) await unsaved.get(key(runId, gateId))!.saved;
    const a = deps.access(runId);
    // Nothing more reaches disk for this run: the waiter must stop, never spin on its deadline.
    if (!a || !a.alive()) throw new EngineStoppedError();
    const gate = record(a, gateId);
    if (!gate || !isGateWaiting(gate)) return null;
    if (gate.phase === "person") return structuredClone(gate);
    const before = structuredClone(gate);
    const now = clock.now();
    gate.phase = "person";
    gate.escalated = true;
    gate.escalatedAt = now.toISOString();
    gate.phaseStartedAt = now.toISOString();
    gate.phaseDeadlineAt = personDeadline(now, timeoutOf(a, gate)).toISOString();
    gate.escalationReason = a.redact(clipChars(reason, ESCALATION_REASON_CHARS).text);
    if (opts.byDecider) await commit(a, gate, before);
    else {
      // The engine's own stands unwritten too: a restart finds the agent's phase over and escalates again.
      changed(a, gate);
      await a.save();
    }
    emit(runId, gateId, { kind: "escalated", byDecider: opts.byDecider });
    await notifyPerson(runId, gateId);
    return structuredClone(gate);
  };

  const expire = async (runId: string, gateId: string, then: { kind: "choice"; choice: string } | { kind: "fail" }): Promise<WorkflowGateState | null> => {
    while (unsaved.has(key(runId, gateId))) await unsaved.get(key(runId, gateId))!.saved;
    const a = deps.access(runId);
    if (!a || !a.alive()) throw new EngineStoppedError();
    const gate = record(a, gateId);
    if (!gate || !isGateWaiting(gate)) return gate ? structuredClone(gate) : null;
    if (then.kind === "choice" && gate.choices.some((choice) => choice.id === then.choice)) {
      await decide(runId, gateId, { choice: then.choice, decidedBy: { kind: "timeout", label: "timeout" }, decidedAt: clock.now().toISOString() }, { byDecider: false });
    } else {
      const before = structuredClone(gate);
      gate.expired = true;
      await commit(a, gate, before);
      emit(runId, gateId, { kind: "expired", byDecider: false });
    }
    return structuredClone(record(a, gateId) ?? gate);
  };

  const cancel = (runId: string, gateId: string): void => {
    const a = deps.access(runId);
    if (!a) return;
    // A change being written may still be undone: what it returns to is cancelled too.
    const pending = unsaved.get(key(runId, gateId));
    if (pending) pending.before.cancelled = true;
    const gate = record(a, gateId);
    if (!gate || !isGateWaiting(gate)) return;
    gate.cancelled = true;
    changed(a, gate);
    emit(runId, gateId, { kind: "cancelled", byDecider: false });
  };

  const nextChange = (runId: string, gateId: string, signal: AbortSignal): Promise<GateChange | null> =>
    new Promise((resolve) => {
      if (signal.aborted) {
        resolve(null);
        return;
      }
      const k = key(runId, gateId);
      let set = waiters.get(k);
      if (!set) {
        set = new Set();
        waiters.set(k, set);
      }
      const wake = (change: GateChange): void => {
        signal.removeEventListener("abort", onAbort);
        resolve(change);
      };
      const onAbort = (): void => {
        const current = waiters.get(k);
        current?.delete(wake);
        if (current?.size === 0) waiters.delete(k);
        resolve(null);
      };
      set.add(wake);
      signal.addEventListener("abort", onAbort, { once: true });
    });

  /** A gate as a list row: the run's names on it. */
  const listRow = (run: Pick<PersistedRun, "workflowName" | "projectPath">, gate: WorkflowGateState): WorkflowGateState => {
    const row = structuredClone(gate);
    row.workflowName = run.workflowName;
    if (run.projectPath !== undefined) row.projectPath = run.projectPath;
    return row;
  };

  const host: GateHost = {
    get(runId, gateId) {
      const a = deps.access(runId);
      const gate = a ? settledRecord(a, gateId) : undefined;
      return gate ? structuredClone(gate) : undefined;
    },

    put(runId, gate) {
      const a = deps.access(runId);
      // A stopping engine's last saves must not write a record whose wait can no longer be recorded.
      if (!a || !a.alive() || deps.stopped()) return;
      a.run.gates ??= Object.create(null) as Record<string, WorkflowGateState>;
      const kept = a.redact(structuredClone(gate));
      const pending = unsaved.get(key(runId, gate.gateId));
      if (pending) {
        // `gate` was read without the change being written: it is what an undo returns to.
        pending.before = kept;
        return;
      }
      a.run.gates[gate.gateId] = kept;
      // Memory only: the caller's next save writes it (a Gate block's WaitingOn, a person gate's
      // own save) — a record never reaches disk before the wait that names it.
      changed(a, kept, false);
    },

    nextChange,
    escalate,
    decide,
    expire,
    cancel,
    notifyPerson,

    startedBy(runId): WorkflowRunStartedBy | undefined {
      const a = deps.access(runId);
      if (!a) return undefined;
      const by = rootOf(a).run.startedBy ?? a.run.startedBy;
      return by ? structuredClone(by) : undefined;
    },

    rootRunId(runId) {
      const a = deps.access(runId);
      return a ? rootOf(a).run.id : runId;
    },

    isTest(runId) {
      return deps.access(runId)?.run.test === true;
    },

    rootWorkflowName(runId) {
      const a = deps.access(runId);
      return a ? rootOf(a).run.workflowName : undefined;
    },

    async decideRequest(runId, gateId, request, principal) {
      while (unsaved.has(key(runId, gateId))) await unsaved.get(key(runId, gateId))!.saved;
      const a = deps.access(runId);
      if (!a) {
        // Not held by this engine: a finished run — its decision stands, or nothing was decided.
        const run = await deps.loadRun(runId);
        if (!run) throw new GateRefusal(404, "GATE_NOT_FOUND", `No run with id "${runId}".`);
        const gate = run.gates !== undefined && Object.hasOwn(run.gates, gateId) ? run.gates[gateId] : undefined;
        if (!gate) throw new GateRefusal(404, "GATE_NOT_FOUND", `No gate "${gateId}" in run "${runId}".`);
        if (principal.kind === "agent") actorFor(gate, principal);
        if (gate.decision !== undefined) return { alreadyDecided: true, decision: structuredClone(gate.decision), gate: structuredClone(gate) };
        throw new GateRefusal(409, "RUN_NOT_ACTIVE", "The run has ended; this gate was not decided.");
      }
      const gate = record(a, gateId);
      if (!gate) throw new GateRefusal(404, "GATE_NOT_FOUND", `No gate "${gateId}" in run "${runId}".`);
      const actor = actorFor(gate, principal);
      if (!a.alive() && gate.decision === undefined) {
        throw deps.stopped()
          ? new GateRefusal(503, "ENGINE_UNAVAILABLE", "The workflow engine is stopping; decide again once it is back.")
          : new GateRefusal(409, "RUN_NOT_ACTIVE", "The run is ending; this gate can no longer be decided.");
      }
      if (gate.decision !== undefined) return { alreadyDecided: true, decision: structuredClone(gate.decision), gate: structuredClone(gate) };
      if (!isGateWaiting(gate)) throw new GateRefusal(409, "RUN_NOT_ACTIVE", gate.expired ? "The gate expired before a decision." : "The gate was cancelled with its run.");
      if (request.escalate === true) {
        if (actor.kind !== "decider") throw new GateRefusal(400, "INVALID_REQUEST", "escalate is for an agent decider handing the gate to the person; the person decides with a choice.");
        const comment = normalizeComment(request.comment);
        if (comment === undefined) throw new GateRefusal(400, "INVALID_REQUEST", "Say why you escalate: pass comment.");
        if (deps.stopped()) throw new GateRefusal(503, "ENGINE_UNAVAILABLE", "The workflow engine is stopping; try again once it is back.");
        const after = await requested("escalation", escalate(runId, gateId, `${gate.decider.label} escalated: ${comment}`, { byDecider: true }));
        return { alreadyDecided: false, gate: after ?? structuredClone(record(a, gateId) ?? gate) };
      }
      const decision = decisionFrom(gate, request, actor, clock.now());
      const result = await requested("decision", decide(runId, gateId, decision, { byDecider: actor.kind === "decider" }));
      return { alreadyDecided: result.alreadyDecided, decision: result.decision, gate: structuredClone(record(a, gateId) ?? gate) };
    },

    async list(query) {
      const rows: WorkflowGateState[] = [];
      const seen = new Set<string>();
      const wanted = query.projectPath !== undefined ? resolve(query.projectPath) : undefined;
      const matches = (run: Pick<PersistedRun, "projectPath">): boolean => wanted === undefined || (run.projectPath !== undefined && resolve(run.projectPath) === wanted);
      for (const a of deps.activeRuns()) {
        seen.add(a.run.id);
        if (!matches(a.run)) continue;
        for (const gate of Object.values(a.run.gates ?? {})) {
          if (query.includeDecided === true || isGateWaiting(gate)) rows.push(listRow(a.run, gate));
        }
      }
      if (query.includeDecided === true) {
        for (const run of await deps.retainedRuns()) {
          if (seen.has(run.id) || !matches(run)) continue;
          seen.add(run.id);
          for (const gate of Object.values(run.gates ?? {})) rows.push(listRow(run, gate));
        }
      }
      rows.sort((x, y) => (x.openedAt < y.openedAt ? -1 : x.openedAt > y.openedAt ? 1 : x.gateId < y.gateId ? -1 : 1));
      return { gates: rows };
    },

    cancelAll(runId) {
      const a = deps.access(runId);
      if (!a) return;
      for (const gate of Object.values(a.run.gates ?? {})) {
        if (!isGateWaiting(gate)) continue;
        gate.cancelled = true;
        a.touched(gate.gateId);
        emit(runId, gate.gateId, { kind: "cancelled", byDecider: false });
      }
      refreshCounts(a);
    },

    waitingGateOf(runId) {
      const a = deps.access(runId);
      if (!a) return undefined;
      const visit = (run: GateRunAccess, seen: Set<string>): WorkflowGateState | undefined => {
        if (seen.has(run.run.id)) return undefined;
        seen.add(run.run.id);
        const own = Object.values(run.run.gates ?? {}).find(isGateWaiting);
        if (own) return structuredClone(own);
        for (const child of run.children()) {
          const found = visit(child, seen);
          if (found) return found;
        }
        return undefined;
      };
      return visit(a, new Set());
    },

    async openPersonGate(runId, spec) {
      const a = deps.access(runId);
      if (!a || !a.alive()) throw new GateRefusal(409, "RUN_NOT_ACTIVE", "The run is no longer active.");
      const now = clock.now();
      const node = a.workflow.nodes.find((candidate) => candidate.id === spec.nodeId);
      // Opened already (the same id asked again after a restart): that one, never a second.
      if (spec.gateId !== undefined && record(a, spec.gateId) !== undefined) return structuredClone(record(a, spec.gateId)!);
      const gate: WorkflowGateState = {
        gateId: spec.gateId ?? deps.mintId(),
        runId,
        workflowId: a.run.workflowId,
        nodeId: spec.nodeId,
        nodeName: node?.name ?? spec.nodeId,
        ...(spec.pass !== undefined ? { pass: spec.pass } : {}),
        source: spec.source,
        ...(spec.edgeId !== undefined ? { edgeId: spec.edgeId } : {}),
        question: spec.question,
        ...(spec.details !== undefined ? { details: spec.details } : {}),
        choices: structuredClone(spec.choices),
        decider: { kind: "human", label: PERSON_LABEL },
        phase: "person",
        openedAt: now.toISOString(),
        phaseStartedAt: now.toISOString(),
        phaseDeadlineAt: personDeadline(now, undefined).toISOString(),
        escalated: false,
        ...(a.run.test ? { test: true } : {})
      };
      const root = rootOf(a);
      if (root.run.id !== runId) gate.rootRunId = root.run.id;
      host.put(runId, gate);
      const failed = await a.save();
      if (failed !== null) throw new WaitNotSavedError(failed);
      await notifyPerson(runId, gate.gateId);
      return host.get(runId, gate.gateId) ?? gate;
    },

    async awaitGate(runId, gateId, signal) {
      for (;;) {
        const a = deps.access(runId);
        const gate = a ? settledRecord(a, gateId) : undefined;
        if (!a || !gate || gate.cancelled === true || !a.alive()) return { kind: "cancelled" };
        if (gate.decision !== undefined) return { kind: "decided", decision: structuredClone(gate.decision), gate: structuredClone(gate) };
        if (gate.expired === true) return { kind: "expired", gate: structuredClone(gate) };
        if (signal.aborted) return { kind: "cancelled" };
        const round = new AbortController();
        const onAbort = (): void => round.abort();
        signal.addEventListener("abort", onAbort, { once: true });
        try {
          // Listen before the push's save: a decision made meanwhile is never missed.
          const changedNext = nextChange(runId, gateId, round.signal).then(() => "changed" as const);
          if (gate.phase === "person") await notifyPerson(runId, gateId);
          if (!isGateWaiting(settledRecord(a, gateId) ?? gate)) continue;
          const deadline = new Date(gate.phaseDeadlineAt ?? personDeadline(new Date(gate.phaseStartedAt ?? gate.openedAt), undefined).toISOString());
          const outcome = await Promise.race([
            changedNext,
            sleepUntil(clock, deadline, round.signal).then((reached) => (reached ? ("deadline" as const) : ("aborted" as const)))
          ]);
          if (outcome === "deadline" && gate.phase === "person") await expire(runId, gateId, { kind: "fail" });
        } finally {
          signal.removeEventListener("abort", onAbort);
          round.abort();
        }
      }
    }
  };
  return host;
}
