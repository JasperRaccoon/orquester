/**
 * Knowledge Graph linking — one graph does LLM work at a time (spec
 * docs/superpowers/specs/2026-12-03-knowledge-multiple-graphs-design.md, "Linking across graphs").
 *
 * Every graph has its own linking service; they share one turn, so the "worker sessions at once"
 * setting still bounds the total. A linking run and an idle round (pair checks, concept merge
 * checks, cluster names, summaries) both need the turn.
 *
 * - **Runs go before rounds, across graphs too.** A run that wants the turn while another graph's
 *   round holds it asks that round to end (its chats finish their task), as a run ends its own
 *   graph's round. A round takes the turn only while no graph's run waits for it.
 * - Runs wait for each other in the order they asked.
 * - The holder keeps the turn until it releases it: a run from its start to its end, pauses for a
 *   usage limit or a missing account included (every graph uses the same accounts).
 *
 * Taking the turn is synchronous, and a release wakes the waiting runs first, in order, then the
 * waiting rounds: a member's `turnFree` takes the turn before it returns when it still wants it.
 */

export type KnowledgeLinkingTurnKind = "run" | "round";

/** One graph's linking service, as the turn sees it. */
export interface KnowledgeLinkingTurnMember {
  readonly graphId: string;
  /** The graph's name now (a waiting graph's status names the holder). */
  graphName(): string;
  /** Another graph's run wants the turn: end the idle round in progress (or being put together). */
  yieldRound(): void;
  /** The turn is free: take it now if `kind` of work is still wanted. */
  turnFree(kind: KnowledgeLinkingTurnKind): void;
}

export class KnowledgeLinkingTurn {
  private holder: { member: KnowledgeLinkingTurnMember; kind: KnowledgeLinkingTurnKind } | null = null;
  private readonly runWaiters: KnowledgeLinkingTurnMember[] = [];
  private readonly roundWaiters: KnowledgeLinkingTurnMember[] = [];
  private closed = false;

  /**
   * True when `member` holds the turn now (it took it, or already had it); else it waits and is
   * told when it is free. Nobody waits while the turn is free (a release asks every waiter), so a
   * free turn is simply taken.
   */
  take(member: KnowledgeLinkingTurnMember, kind: KnowledgeLinkingTurnKind): boolean {
    if (this.closed) return false;
    const holder = this.holder;
    if (holder === null || holder.member === member) {
      this.forget(member);
      if (holder === null) this.holder = { member, kind };
      else if (kind === "run") holder.kind = "run";
      return true;
    }
    const waiters = kind === "run" ? this.runWaiters : this.roundWaiters;
    if (!waiters.includes(member)) waiters.push(member);
    if (kind === "run" && holder.kind === "round") holder.member.yieldRound();
    return false;
  }

  /** `member` is done (or has nothing to do after all): the waiting runs are told first, in order, then the rounds. */
  release(member: KnowledgeLinkingTurnMember): void {
    if (this.holder?.member !== member) return;
    this.holder = null;
    this.wake();
  }

  /** `member` is gone (its graph was closed or deleted): it neither holds nor waits. */
  leave(member: KnowledgeLinkingTurnMember): void {
    this.forget(member);
    if (this.holder?.member === member) {
      this.holder = null;
      this.wake();
    }
  }

  /**
   * The daemon is stopping: nobody takes the turn any more, and nobody is told it is free — a
   * graph whose linking stops must not start another graph's run on its way out.
   */
  close(): void {
    this.closed = true;
    this.holder = null;
    this.runWaiters.length = 0;
    this.roundWaiters.length = 0;
  }

  /** The graph `member`'s run waits behind, or null when it does not wait for a run. */
  runWaitsBehind(member: KnowledgeLinkingTurnMember): { graphId: string; name: string } | null {
    const holder = this.holder;
    if (!this.runWaiters.includes(member) || holder === null || holder.member === member) return null;
    return { graphId: holder.member.graphId, name: holder.member.graphName() };
  }

  private heldBy(member: KnowledgeLinkingTurnMember): boolean {
    return this.holder?.member === member;
  }

  private forget(member: KnowledgeLinkingTurnMember): void {
    for (const waiters of [this.runWaiters, this.roundWaiters]) {
      const at = waiters.indexOf(member);
      if (at >= 0) waiters.splice(at, 1);
    }
  }

  private wake(): void {
    if (this.closed) return;
    // Each waiter is asked once per release, runs before rounds, in the order they asked. One that
    // takes the turn ends the asking; one that does not take it no longer wants it.
    for (const kind of ["run", "round"] as const) {
      const waiters = kind === "run" ? this.runWaiters : this.roundWaiters;
      for (const member of [...waiters]) {
        if (this.holder !== null) return;
        if (!waiters.includes(member)) continue;
        try {
          member.turnFree(kind);
        } catch {
          // A member that fails to look again simply does not take the turn.
        }
        if (this.heldBy(member)) return;
        const at = waiters.indexOf(member);
        if (at >= 0) waiters.splice(at, 1);
      }
    }
  }
}
