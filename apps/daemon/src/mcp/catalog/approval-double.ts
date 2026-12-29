/**
 * A test double of the `ApprovalPort` (the real one: `agent-tools/approval-port.ts`):
 * records every card and grant query, answers cards with a scripted outcome, and honours grants by
 * `@orquester/config`'s real `findGrant` rules over an in-memory `agent-tools.json`.
 */

import { createDefaultAgentToolsFile, findGrant, type AgentToolsFile } from "@orquester/config";

import type { ApprovalOutcome, ApprovalPort, ApprovalRequest, CallContext, Grant, GrantQuery, ThreadCaller } from "./contract.ts";

export type CardAnswer = ApprovalOutcome | ((card: ApprovalRequest, signal: AbortSignal) => ApprovalOutcome | Promise<ApprovalOutcome>);

export class FakeApprovalPort implements ApprovalPort {
  /** Every card opened, in order. */
  readonly cards: ApprovalRequest[] = [];
  /** Every grant query, in order. */
  readonly grantQueries: GrantQuery[] = [];
  /** Every `recordWorkflowInGrant` call. */
  readonly recorded: { threadId: string; callerProjectPath: string; workflowId: string; grantId: string }[] = [];
  /** The grants `findGrant` honours (config's rules). */
  file: AgentToolsFile = createDefaultAgentToolsFile();
  private answer: CardAnswer;
  private nextId = 0;

  constructor(answer: CardAnswer = { outcome: "approved", approvalId: "" }) {
    this.answer = answer;
  }

  /** Answer every later card with `answer`. */
  answerWith(answer: CardAnswer): this {
    this.answer = answer;
    return this;
  }

  /** Add a grant record (config shape) the port will honour where the rules allow. */
  grant(grant: Partial<Grant> & Pick<Grant, "family" | "scope" | "projectPath">): this {
    this.file = { ...this.file, grants: [...this.file.grants, { id: `g_${this.file.grants.length + 1}`, createdAt: "2026-10-15T00:00:00.000Z", ...grant } as Grant] };
    return this;
  }

  async findGrant(query: GrantQuery): Promise<Grant | null> {
    this.grantQueries.push(structuredClone(query));
    return findGrant(this.file, query);
  }

  async request(card: ApprovalRequest, signal: AbortSignal): Promise<ApprovalOutcome> {
    this.cards.push(card);
    const approvalId = `a_${(this.nextId += 1)}`;
    if (signal.aborted) return { outcome: "cancelled", approvalId };
    const outcome = typeof this.answer === "function" ? await this.answer(card, signal) : this.answer;
    return { ...outcome, approvalId: outcome.approvalId || approvalId } as ApprovalOutcome;
  }

  async recordWorkflowInGrant(input: { threadId: string; callerProjectPath: string; workflowId: string; grantId: string }): Promise<void> {
    this.recorded.push(input);
  }
}

/** The chat `me` of the tool tests: Claude on the host in full access, in no project, its call neither planned, workflow-owned nor caused by an exchange. */
export function testCaller(over: Partial<ThreadCaller> = {}): ThreadCaller {
  return {
    kind: "thread", threadId: "me", title: "Me", projectPath: "", workspace: "", cwd: "/", agentId: "claude", callId: "call-1",
    runtimeMode: "full-access", planning: false, workflowOwned: false, exchange: null, ...over
  };
}

/** What a tool test hands a tool of its own: the daemon API, and the call's signal and clock where it reads them. */
export type ToolContext = Pick<CallContext, "api"> & Partial<Pick<CallContext, "signal" | "now">>;

/** An external caller's context (full trust), as the executor builds it for `/mcp`. */
export function externalContext(ctx: ToolContext): CallContext {
  return { signal: new AbortController().signal, now: () => 0, ...ctx, caller: { kind: "external" }, turn: { interactionMode: "default", provenance: (_origin, text) => text } };
}
