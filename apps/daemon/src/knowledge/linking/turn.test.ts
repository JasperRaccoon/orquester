/**
 * Knowledge Graph linking — the turn the graphs share (multiple graphs spec, "Linking across
 * graphs"): one graph does LLM work at a time, runs go before rounds across graphs, and runs wait
 * for each other in the order they asked.
 */

import assert from "node:assert/strict";
import { test } from "node:test";

import { KnowledgeLinkingTurn, type KnowledgeLinkingTurnKind, type KnowledgeLinkingTurnMember } from "./turn.ts";

/** A graph's linking, as the turn sees it: what it wants when told the turn is free, and what it was told. */
function member(turn: KnowledgeLinkingTurn, graphId: string, log: string[]) {
  const self = {
    graphId,
    /** What it still wants when the turn comes free (null: nothing any more). */
    wants: null as KnowledgeLinkingTurnKind | null,
    graphName: () => graphId.toUpperCase(),
    yieldRound: () => {
      log.push(`${graphId}: yield`);
    },
    turnFree: (kind: KnowledgeLinkingTurnKind) => {
      log.push(`${graphId}: free for a ${kind}`);
      if (self.wants === kind) turn.take(self, kind);
    }
  };
  return self satisfies KnowledgeLinkingTurnMember & { wants: KnowledgeLinkingTurnKind | null };
}

test("one graph at a time: a second graph's run waits, is told whom it waits behind, and starts when the turn is free", () => {
  const turn = new KnowledgeLinkingTurn();
  const log: string[] = [];
  const main = member(turn, "main", log);
  const legal = member(turn, "legal", log);

  assert.equal(turn.take(main, "run"), true);
  assert.equal(turn.take(main, "run"), true, "the holder already has it");
  assert.equal(turn.take(legal, "run"), false);
  assert.deepEqual(turn.runWaitsBehind(legal), { graphId: "main", name: "MAIN" });
  assert.equal(turn.runWaitsBehind(main), null);
  assert.deepEqual(log, [], "a run is not asked to yield to another run");

  legal.wants = "run";
  turn.release(main);
  assert.deepEqual(log, ["legal: free for a run"]);
  assert.equal(turn.take(main, "run"), false, "the turn is Legal's now");
  assert.deepEqual(turn.runWaitsBehind(main), { graphId: "legal", name: "LEGAL" });
});

test("runs go before rounds, across graphs: a run asks another graph's round to end, and a waiting round starts only after the waiting runs", () => {
  const turn = new KnowledgeLinkingTurn();
  const log: string[] = [];
  const main = member(turn, "main", log);
  const legal = member(turn, "legal", log);
  const notes = member(turn, "notes", log);

  assert.equal(turn.take(main, "round"), true);
  assert.equal(turn.take(notes, "round"), false);
  assert.equal(turn.take(legal, "run"), false);
  assert.deepEqual(log, ["main: yield"], "the round in progress is asked to end; the waiting round is not a holder");

  // Main's round ended: Legal's run goes first, though the other round asked before it.
  legal.wants = "run";
  notes.wants = "round";
  turn.release(main);
  assert.deepEqual(log, ["main: yield", "legal: free for a run"]);
  // Legal's run is over: now the round.
  turn.release(legal);
  assert.deepEqual(log, ["main: yield", "legal: free for a run", "notes: free for a round"]);
  assert.equal(turn.take(main, "run"), false);
  assert.deepEqual(log.at(-1), "notes: yield");
});

test("runs wait in the order they asked; a waiter that no longer wants the turn is passed over; a graph that is gone neither holds nor waits", () => {
  const turn = new KnowledgeLinkingTurn();
  const log: string[] = [];
  const a = member(turn, "a", log);
  const b = member(turn, "b", log);
  const c = member(turn, "c", log);
  const d = member(turn, "d", log);

  assert.equal(turn.take(a, "run"), true);
  for (const waiter of [b, c, d]) assert.equal(turn.take(waiter, "run"), false);
  // B has nothing to link any more; C was deleted; D still wants its run.
  turn.leave(c);
  d.wants = "run";
  turn.release(a);
  assert.deepEqual(log, ["b: free for a run", "d: free for a run"]);
  assert.equal(turn.take(a, "run"), false, "D holds the turn");

  // The holder's graph is deleted: the turn is free again.
  turn.leave(d);
  assert.equal(turn.take(b, "run"), true);
});

test("a daemon that is stopping gives the turn to nobody: a graph whose linking stops does not start another graph's run", () => {
  const turn = new KnowledgeLinkingTurn();
  const log: string[] = [];
  const main = member(turn, "main", log);
  const legal = member(turn, "legal", log);
  assert.equal(turn.take(main, "run"), true);
  assert.equal(turn.take(legal, "run"), false);
  legal.wants = "run";

  turn.close();
  turn.leave(main);
  assert.deepEqual(log, [], "the waiting graph is not told the turn is free");
  assert.equal(turn.take(legal, "run"), false);
});
