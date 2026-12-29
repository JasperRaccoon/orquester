/**
 * Checkpoints — the {@link CheckpointService} implementation.
 *
 * What this service does NOT do is as load-bearing as what it does: there is
 * no restore path at all. A rewind reverts the conversation only, so nothing
 * here ever writes the working tree, the index, HEAD, a branch or the stash.
 * The one write is `update-ref` under `refs/orquester/checkpoints/**`, plus
 * the loose objects a capture's tree needs.
 *
 * Ported from T3 Code (MIT): apps/server/src/orchestration/Layers/CheckpointReactor.ts,
 * apps/server/src/checkpointing/CheckpointDiffQuery.ts
 */

import type { AgentAdapterId, Checkpoint, CheckpointFile } from "@orquester/api/agent-chat";

import { systemClock } from "../orchestration/runtime-seams.ts";
import type { CaptureResult, CheckpointService, Clock, TurnDiffSummary } from "../services.ts";
import {
  captureCheckpoint,
  isInsideWorkTree,
  resolveCheckpointCommit
} from "./capture.ts";
import { redactStderr } from "../support/stderr.ts";
import { createGitRunner, type GitRunner, type GitRunnerOptions } from "./git.ts";
import { parseTurnDiffFilesFromNumstat } from "./numstat.ts";
import {
  checkpointRefForThreadTurn,
  checkpointRefNamespace,
  turnCountFromCheckpointRef
} from "./refs.ts";

/** At most this many checkpoint refs per thread; older ones prune oldest-first. */
const CHECKPOINT_REF_LIMIT = 200;

/** Diff output is capped at 10 MB. */
const CHECKPOINT_DIFF_MAX_OUTPUT_BYTES = 10_000_000;

/** Derived state, dropped freely. Entry bound; the byte bound below is the real one. */
const CHECKPOINT_DIFF_CACHE_LIMIT = 32;

/**
 * The cache's total footprint. A patch may be up to
 * {@link CHECKPOINT_DIFF_MAX_OUTPUT_BYTES}, so entries alone bound nothing: 32
 * of them would be ~320 MB of retained V8 strings on a 2 GB VPS.
 */
const CHECKPOINT_DIFF_CACHE_MAX_BYTES = 32 * 1024 * 1024;

/** A revert asked of an adapter that cannot roll its conversation back. */
export class CheckpointRollbackUnsupportedError extends Error {
  readonly adapter: AgentAdapterId;

  constructor(adapter: AgentAdapterId) {
    super(
      `${adapter} cannot rewind a conversation: the provider has no rollback. ` +
        "Start a new thread instead."
    );
    this.name = "CheckpointRollbackUnsupportedError";
    this.adapter = adapter;
  }
}

/** A turn above the thread's highest checkpoint — the route answers 404. */
export class CheckpointTurnRangeError extends Error {
  readonly requestedTurnCount: number;
  readonly availableTurnCount: number;

  constructor(requestedTurnCount: number, availableTurnCount: number) {
    super(
      `checkpoint turn ${requestedTurnCount} is above this thread's highest checkpoint ` +
        `(${availableTurnCount})`
    );
    this.name = "CheckpointTurnRangeError";
    this.requestedTurnCount = requestedTurnCount;
    this.availableTurnCount = availableTurnCount;
  }
}

/** A turn inside the range whose ref is gone (pruned, or never captured). */
export class CheckpointRefUnavailableError extends Error {
  readonly turnCount: number;

  constructor(turnCount: number) {
    super(`checkpoint ref for turn ${turnCount} is unavailable`);
    this.name = "CheckpointRefUnavailableError";
    this.turnCount = turnCount;
  }
}

/**
 * Refs that are still on disk after both delete attempts. Raised rather than
 * swallowed: a revert that leaves `turn/<target+1…N>` behind would report
 * success and then anchor the next turn on the branch the user discarded.
 */
export class CheckpointRefDeleteError extends Error {
  readonly refs: readonly string[];

  constructor(refs: readonly string[], detail: string) {
    super(`could not delete ${refs.length} checkpoint ref(s): ${detail}`);
    this.name = "CheckpointRefDeleteError";
    this.refs = refs;
  }
}

interface CheckpointServiceOptions extends GitRunnerOptions {
  /**
   * boxes: the git runner for a repository that is not on this machine (a box project's), by the
   * command's `cwd`; null (or absent) runs git here. Rejects when the box cannot be reached,
   * which reports as any capture failure does.
   */
  runnerFor?: (cwd: string) => Promise<GitRunner | null>;
  /**
   * boxes: true when the repository at `cwd` is gone for good (its box was destroyed): a deleted
   * thread then has no refs left to delete.
   */
  repositoryGone?: (cwd: string) => Promise<boolean>;
  clock?: Clock;
  /** Best-effort diagnostics; never throws into a turn. */
  log?: (message: string, detail?: Record<string, unknown>) => void;
}

/** How many completed turn ids are remembered per thread, for replay refusal. */
const COMPLETED_TURN_MEMORY = 64;

/**
 * The turn count a caller named, when a ref can carry it (`turn/<n>` takes a
 * non-negative safe integer). Anything else counts as not named: the derived
 * counter still produces a checkpoint, because a bad number from a caller must
 * never cost the turn its checkpoint — nor throw into it.
 */
function namedTurnCount(value: number | undefined, minimum: number): number | undefined {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= minimum
    ? value
    : undefined;
}

export function createCheckpointService(options: CheckpointServiceOptions): CheckpointService {
  const clock = options.clock ?? systemClock;
  const log = options.log ?? (() => {});
  const localRunner = createGitRunner({
    gitEnv: options.gitEnv
  });
  // boxes: a box project's git runs in its box, and its refs live in the
  // box's repository. Picked per command by its `cwd`, so every step below is unchanged.
  const runnerFor = async (cwd: string): Promise<GitRunner> =>
    (await options.runnerFor?.(cwd)) ?? localRunner;
  const runner: GitRunner = {
    run: async (input) => (await runnerFor(input.cwd)).run(input),
    filesFor: async (cwd) => {
      const picked = await runnerFor(cwd);
      return picked === localRunner ? null : ((await picked.filesFor?.(cwd)) ?? null);
    }
  };

  /**
   * Collapsed to `~` in any detail that reaches a timeline row. The git env is
   * the only home this service knows, and it is the one git's own messages
   * name.
   */
  const homeDirs = [options.gitEnv.HOME, options.gitEnv.USERPROFILE].filter(
    (dir): dir is string => typeof dir === "string" && dir.length > 1
  );
  // Git errors reach timeline rows, so redact their paths and credentials.
  const describeError = (error: unknown): string =>
    redactStderr(error instanceof Error ? error.message : String(error), { homeDirs });

  const diffCache = new Map<string, string>();
  let diffCacheBytes = 0;
  /** Per thread: the turn `captureBaseline` was last called for. */
  const startedTurns = new Map<string, string>();
  /** Per thread: the turns that already produced a completion checkpoint. */
  const completedTurns = new Map<string, Set<string>>();
  /** Per thread: turns a revert truncated, whose late capture must be dropped. */
  const truncatedTurns = new Map<string, Set<string>>();
  /** Per thread: what a revert has yet to delete ({@link settleOwedPrune}). */
  const owedPrunes = new Map<string, { targetTurnCount: number; droppedTurnCounts: ReadonlySet<number> }>();

  const remember = (store: Map<string, Set<string>>, threadId: string, turnId: string): void => {
    let seen = store.get(threadId);
    if (seen === undefined) {
      seen = new Set<string>();
      store.set(threadId, seen);
    }
    seen.add(turnId);
    // Insertion-ordered: drop the oldest ids once the window is full.
    while (seen.size > COMPLETED_TURN_MEMORY) {
      const oldest = seen.values().next();
      if (oldest.done) {
        break;
      }
      seen.delete(oldest.value);
    }
  };

  const dropCache = (threadId: string): void => {
    const prefix = `${threadId}\u0000`;
    for (const [key, value] of diffCache) {
      if (key.startsWith(prefix)) {
        diffCache.delete(key);
        diffCacheBytes -= Buffer.byteLength(value, "utf8");
      }
    }
  };

  /** Insertion-ordered eviction against both cache bounds. */
  const cacheDiff = (key: string, diff: string): void => {
    const size = Buffer.byteLength(diff, "utf8");
    if (size > CHECKPOINT_DIFF_CACHE_MAX_BYTES) {
      return;
    }
    const existing = diffCache.get(key);
    if (existing !== undefined) {
      diffCache.delete(key);
      diffCacheBytes -= Buffer.byteLength(existing, "utf8");
    }
    while (
      diffCache.size >= CHECKPOINT_DIFF_CACHE_LIMIT ||
      diffCacheBytes + size > CHECKPOINT_DIFF_CACHE_MAX_BYTES
    ) {
      const oldest = diffCache.keys().next();
      if (oldest.done) {
        break;
      }
      const evicted = diffCache.get(oldest.value);
      diffCache.delete(oldest.value);
      diffCacheBytes -= Buffer.byteLength(evicted ?? "", "utf8");
    }
    diffCache.set(key, diff);
    diffCacheBytes += size;
  };

  /** Every ref under the thread's prefix, whatever its shape. */
  const listRefNames = async (threadId: string, cwd: string): Promise<string[]> => {
    const result = await runner.run({
      operation: "checkpoints.listRefs",
      cwd,
      args: ["for-each-ref", "--format=%(refname)", checkpointRefNamespace(threadId)],
      maxOutputBytes: 1_000_000,
      // A truncated listing would silently leave refs behind during pruning.
      outputMode: "error"
    });
    return result.stdout
      .split("\n")
      .map((line) => line.trim())
      .filter((line) => line.length > 0);
  };

  /** Every turn count this thread has a ref for, ascending. */
  const listRefTurnCounts = async (threadId: string, cwd: string): Promise<number[]> => {
    const refs = await listRefNames(threadId, cwd);
    return refs
      .map((ref) => turnCountFromCheckpointRef(threadId, ref))
      .filter((count): count is number => count !== null)
      .sort((left, right) => left - right);
  };

  /**
   * Delete refs and **prove it**. A swallowed failure here is not cosmetic:
   * the rewind would report a completed revert while `turn/<target+1…N>` still
   * exist, and the next `captureTurnEnd` would then derive its turn count — and
   * its baseline — from the branch the user just discarded.
   *
   * Ref deletion is also the operation most exposed to `packed-refs.lock`
   * contention with a user's own git, which is exactly what the runner's
   * transient retry exists for.
   */
  const deleteRefs = async (
    threadId: string,
    cwd: string,
    refs: readonly string[]
  ): Promise<void> => {
    if (refs.length === 0) {
      return;
    }
    const stdin = refs.map((ref) => `delete ${ref}\0\0`).join("");
    let batchError: unknown;
    try {
      await runner.run({
        operation: "checkpoints.deleteRefs",
        cwd,
        args: ["update-ref", "-z", "--stdin"],
        stdin,
        retryTransient: true
      });
    } catch (error) {
      batchError = error;
      log("checkpoint batch ref delete failed; falling back to one at a time", {
        detail: describeError(error)
      });
      for (const ref of refs) {
        await runner
          .run({
            operation: "checkpoints.deleteRefs",
            cwd,
            args: ["update-ref", "-d", ref],
            allowNonZeroExit: true,
            retryTransient: true
          })
          .catch(() => undefined);
      }
    }
    if (batchError === undefined) {
      return;
    }
    // Only the fallback path pays for a re-listing: it is the only one whose
    // per-ref failures were deliberately tolerated.
    const remaining = new Set(await listRefNames(threadId, cwd));
    const survivors = refs.filter((ref) => remaining.has(ref));
    if (survivors.length > 0) {
      throw new CheckpointRefDeleteError(survivors, describeError(batchError));
    }
  };

  /**
   * The highest turn count the thread has, counting both the refs on disk and
   * the fold's rows (a placeholder has a turn count but no ref yet). Derived,
   * never stored — a lost `meta.json` cannot desynchronise it.
   *
   * Only the fallback now: the host numbers checkpoints by turn ORDER and
   * says so through `turnCount`. This is what a caller that cannot name
   * the turn gets.
   */
  const resolveCurrentTurnCount = (
    refTurnCounts: readonly number[],
    checkpoints: readonly Checkpoint[] | undefined
  ): number =>
    Math.max(0, ...refTurnCounts, ...(checkpoints ?? []).map((row) => row.checkpointTurnCount));

  /** Keep the newest {@link CHECKPOINT_REF_LIMIT} refs; prune oldest-first. */
  const pruneToCap = async (threadId: string, cwd: string): Promise<void> => {
    const turnCounts = await listRefTurnCounts(threadId, cwd);
    if (turnCounts.length <= CHECKPOINT_REF_LIMIT) {
      return;
    }
    const doomed = turnCounts
      .slice(0, turnCounts.length - CHECKPOINT_REF_LIMIT)
      .map((turnCount) => checkpointRefForThreadTurn(threadId, turnCount));
    await deleteRefs(threadId, cwd, doomed);
    dropCache(threadId);
  };

  /**
   * Delete the refs a revert drops; owed until it succeeds. Nothing is captured
   * for the thread before that: a dropped turn's ref would pass for the new
   * turn's baseline, and a new ref would be deleted with the dropped ones.
   */
  const settleOwedPrune = async (threadId: string, cwd: string): Promise<void> => {
    const owed = owedPrunes.get(threadId);
    if (owed === undefined) {
      return;
    }
    const turnCounts = await listRefTurnCounts(threadId, cwd);
    // Above the target, plus the dropped turns' own counts: a thread written
    // before checkpoints were numbered by turn order carries dense counts, so
    // the 28th turn of a resumed thread can own `turn/2` — well below any
    // target that drops it.
    const doomed = turnCounts
      .filter((turnCount) => turnCount > owed.targetTurnCount || owed.droppedTurnCounts.has(turnCount))
      .map((turnCount) => checkpointRefForThreadTurn(threadId, turnCount));
    await deleteRefs(threadId, cwd, doomed);
    dropCache(threadId);
    if (owedPrunes.get(threadId) === owed) {
      owedPrunes.delete(threadId);
    }
  };

  const captureBaseline: CheckpointService["captureBaseline"] = async (input) => {
    // Recorded before the early returns: knowing which turn started is useful
    // even when the ref is already there (the second, idempotent call).
    if (typeof input.turnId === "string" && input.turnId.length > 0) {
      startedTurns.set(input.threadId, input.turnId);
    }
    const turnCountAbove = (refTurnCounts: readonly number[]): number =>
      namedTurnCount(input.turnCount, 0) ??
      resolveCurrentTurnCount(refTurnCounts, input.checkpoints);
    const failed = (turnCount: number, error: unknown): CaptureResult => {
      const detail = describeError(error);
      log("checkpoint baseline capture failed", { threadId: input.threadId, turnCount, detail });
      return { turnCount, ref: checkpointRefForThreadTurn(input.threadId, turnCount), status: "error", detail };
    };
    let refTurnCounts: number[];
    try {
      if (!(await isInsideWorkTree(runner, input.cwd))) {
        return null;
      }
      await settleOwedPrune(input.threadId, input.cwd);
      refTurnCounts = await listRefTurnCounts(input.threadId, input.cwd);
    } catch (error) {
      return failed(turnCountAbove([]), error);
    }
    const turnCount = turnCountAbove(refTurnCounts);
    const ref = checkpointRefForThreadTurn(input.threadId, turnCount);
    if (refTurnCounts.includes(turnCount)) {
      // Idempotent: the baseline for this turn is already published. This
      // answers `ready`, NOT `null` — `null` means "this project has no
      // checkpoints at all", and a caller that conflates the two would mark
      // every thread checkpoint-less from its second turn onwards, when the
      // baseline is always already there.
      return { turnCount, ref, status: "ready" };
    }
    try {
      await captureCheckpoint(runner, { cwd: input.cwd, ref });
    } catch (error) {
      return failed(turnCount, error);
    }
    dropCache(input.threadId);
    await pruneToCap(input.threadId, input.cwd).catch(() => undefined);
    return { turnCount, ref, status: "ready" };
  };

  const captureTurnEnd: CheckpointService["captureTurnEnd"] = async (input) => {
    const { threadId, cwd, turnId } = input;
    // When a primary turn is active, only that turn may produce a completion
    // checkpoint.
    if (
      input.activeTurnId !== undefined &&
      input.activeTurnId !== null &&
      turnId !== null &&
      input.activeTurnId !== turnId
    ) {
      return null;
    }
    // A late or replayed `turn.completed`/`turn.aborted` for a turn this
    // service already captured must not mint a second checkpoint: it would
    // consume a slot in the 200-ref cap and shift every later turn count. The
    // fold's rows below say the same thing when the caller passes them; this
    // memory holds even when it does not.
    if (turnId !== null && completedTurns.get(threadId)?.has(turnId) === true) {
      return null;
    }
    // A turn a revert truncated no longer exists; its late capture would land
    // a checkpoint above the revert target and undo the rewind.
    if (turnId !== null && truncatedTurns.get(threadId)?.has(turnId) === true) {
      return null;
    }
    // A turn the host never recorded as started is not the session's turn
    // either (T3: `CheckpointReactor.ts:981-987`). Only positive knowledge
    // skips — with no record at all the capture proceeds, as before.
    const startedTurnId = startedTurns.get(threadId);
    if (
      turnId !== null &&
      startedTurnId !== undefined &&
      startedTurnId !== turnId &&
      input.activeTurnId !== turnId
    ) {
      return null;
    }
    const checkpoints = input.checkpoints ?? [];
    // Only skip for a real (non-placeholder) checkpoint: ingestion may insert
    // a `missing` placeholder before this runs, and that must not prevent the
    // real git capture.
    if (
      turnId !== null &&
      checkpoints.some(
        (checkpoint) => checkpoint.turnId === turnId && checkpoint.status !== "missing"
      )
    ) {
      return null;
    }

    const placeholder =
      turnId === null
        ? undefined
        : checkpoints.find(
            (checkpoint) => checkpoint.turnId === turnId && checkpoint.status === "missing"
          );
    // The turn's own ordinal when the host names it: the numbers are
    // the turns', not a counter over whatever happened to be captured. Else a
    // placeholder is reused at its own turn count rather than incremented
    // past, or the turn the user sees would point at a ref nothing captured.
    const turnCountAbove = (refTurnCounts: readonly number[]): number =>
      namedTurnCount(input.turnCount, 1) ??
      (placeholder
        ? placeholder.checkpointTurnCount
        : resolveCurrentTurnCount(refTurnCounts, checkpoints) + 1);
    const assistantMessageId =
      input.assistantMessageId ?? placeholder?.assistantMessageId ?? null;

    // Stamped when the turn end was OBSERVED, deliberately not when the diff
    // finished: the rule is that a late diff never extends the turn's
    // recorded duration. (The turn itself is settled by the fold from session
    // status; this event carries no turn timing at all.)
    const completedAt = clock.nowIso();

    const failed = (turnCount: number, error: unknown): TurnDiffSummary => {
      const detail = describeError(error);
      log("checkpoint capture failed", { threadId, turnCount, detail });
      return {
        turnCount,
        ref: checkpointRefForThreadTurn(threadId, turnCount),
        status: "error",
        turnId,
        files: [],
        assistantMessageId,
        completedAt,
        detail
      };
    };

    let refTurnCounts: number[];
    try {
      if (!(await isInsideWorkTree(runner, cwd))) {
        return null;
      }
      await settleOwedPrune(threadId, cwd);
      refTurnCounts = await listRefTurnCounts(threadId, cwd);
    } catch (error) {
      return failed(turnCountAbove([]), error);
    }
    const turnCount = turnCountAbove(refTurnCounts);
    const ref = checkpointRefForThreadTurn(threadId, turnCount);

    const fromTurnCount = Math.max(0, turnCount - 1);
    const fromRef = checkpointRefForThreadTurn(threadId, fromTurnCount);
    // Git may have been initialised during this turn, leaving no baseline.
    const baselineCommit = await resolveCheckpointCommit(runner, cwd, fromRef).catch(() => null);

    try {
      await captureCheckpoint(runner, { cwd, ref });
    } catch (error) {
      return failed(turnCount, error);
    }
    dropCache(threadId);
    if (turnId !== null) {
      remember(completedTurns, threadId, turnId);
    }

    let files: CheckpointFile[] = [];
    let detail: string | undefined;
    if (baselineCommit !== null) {
      try {
        const numstat = await runner.run({
          operation: "checkpoints.numstat",
          cwd,
          args: [
            "diff",
            "--numstat",
            "-z",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            `${fromRef}^{commit}`,
            `${ref}^{commit}`
          ],
          maxOutputBytes: CHECKPOINT_DIFF_MAX_OUTPUT_BYTES,
          // A half-read numstat would under-report the turn's changed files,
          // which is worse than reporting none.
          outputMode: "error"
        });
        files = parseTurnDiffFilesFromNumstat(numstat.stdout);
      } catch (error) {
        detail = `Checkpoint captured, but the turn diff summary is unavailable: ${describeError(error)}`;
        log("checkpoint diff summary failed", { threadId, turnCount, detail });
      }
    } else {
      // Keep the completion checkpoint for future turns, but do not invent a
      // baseline or diff against a ref that does not exist.
      log("checkpoint capture has no pre-turn baseline", { threadId, fromTurnCount });
    }

    await pruneToCap(threadId, cwd).catch(() => undefined);

    return {
      turnCount,
      ref,
      status: "ready",
      turnId,
      files,
      assistantMessageId,
      completedAt,
      ...(detail === undefined ? {} : { detail })
    };
  };

  /**
   * What a diff uses when the `from` checkpoint has no ref: the current HEAD
   * commit, or the empty tree when the repository has no commit at all (the
   * oid is computed, never hard-coded — it differs between sha1 and sha256
   * repositories, and `hash-object` without `-w` writes nothing).
   */
  const baselineFallbackRevision = async (cwd: string): Promise<string> => {
    const head = await runner.run({
      operation: "checkpoints.resolveHeadCommit",
      cwd,
      args: ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
      allowNonZeroExit: true,
      maxOutputBytes: 4_096
    });
    const commit = head.stdout.trim();
    if (head.exitCode === 0 && commit.length > 0) {
      return commit;
    }
    const emptyTree = await runner.run({
      operation: "checkpoints.emptyTree",
      cwd,
      args: ["hash-object", "-t", "tree", "/dev/null"],
      maxOutputBytes: 4_096
    });
    return emptyTree.stdout.trim();
  };

  const readTurnDiff: CheckpointService["readTurnDiff"] = async (input) => {
    const ignoreWhitespace = input.ignoreWhitespace ?? false;
    // `from === to` short-circuits without touching git.
    if (input.fromTurnCount === input.toTurnCount) {
      return "";
    }
    const cacheKey = `${input.threadId}\u0000${input.fromTurnCount}\u0000${input.toTurnCount}\u0000${ignoreWhitespace ? "1" : "0"}`;
    const cached = diffCache.get(cacheKey);
    if (cached !== undefined) {
      return cached;
    }

    const inRepo = await isInsideWorkTree(runner, input.cwd);
    const refTurnCounts = inRepo ? await listRefTurnCounts(input.threadId, input.cwd) : [];
    const availableTurnCount = refTurnCounts.reduce((max, turnCount) => Math.max(max, turnCount), 0);
    // A turn above the thread's highest checkpoint is a 404, not an empty diff.
    if (input.toTurnCount > availableTurnCount) {
      throw new CheckpointTurnRangeError(input.toTurnCount, availableTurnCount);
    }
    if (!refTurnCounts.includes(input.toTurnCount)) {
      throw new CheckpointRefUnavailableError(input.toTurnCount);
    }

    const toRef = checkpointRefForThreadTurn(input.threadId, input.toTurnCount);
    // 404 is reserved for a turn ABOVE the highest checkpoint. A turn at or
    // below it whose baseline is simply gone — git was initialised during the
    // turn, or the 200-ref cap pruned it — still has a real answer: diff it
    // against HEAD, and against the empty tree when there is not even a HEAD.
    // (T3 does the same through `diffCheckpoints({fallbackFromToHead})`.)
    const fromRevision = refTurnCounts.includes(input.fromTurnCount)
      ? `${checkpointRefForThreadTurn(input.threadId, input.fromTurnCount)}^{commit}`
      : await baselineFallbackRevision(input.cwd);
    const result = await runner.run({
      operation: "checkpoints.diff",
      cwd: input.cwd,
      args: [
        "diff",
        "--patch",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        ...(ignoreWhitespace ? ["--ignore-all-space"] : []),
        fromRevision,
        `${toRef}^{commit}`
      ],
      maxOutputBytes: CHECKPOINT_DIFF_MAX_OUTPUT_BYTES,
      outputMode: "truncate",
      appendTruncationMarker: true
    });

    cacheDiff(cacheKey, result.stdout);
    return result.stdout;
  };

  const pruneAbove: CheckpointService["pruneAbove"] = async (input) => {
    // A revert truncates the conversation, and a turn that was in flight when
    // it happened is now a turn that no longer exists (its late
    // capture otherwise lands a `thread.turn-diff-completed` above the revert
    // target and visibly undoes the rewind in the head). Remember exactly
    // those ids — ids we positively know were started before the revert — and
    // refuse their completion checkpoints. An id we never saw start is left
    // alone, so no legitimate capture is lost.
    const started = startedTurns.get(input.threadId);
    if (started !== undefined) {
      remember(truncatedTurns, input.threadId, started);
      startedTurns.delete(input.threadId);
    }
    const before = owedPrunes.get(input.threadId);
    owedPrunes.set(input.threadId, {
      targetTurnCount: Math.min(input.targetTurnCount, before?.targetTurnCount ?? input.targetTurnCount),
      droppedTurnCounts: new Set([...(before?.droppedTurnCounts ?? []), ...(input.droppedTurnCounts ?? [])])
    });
    if (!(await isInsideWorkTree(runner, input.cwd))) {
      owedPrunes.delete(input.threadId);
      return;
    }
    await settleOwedPrune(input.threadId, input.cwd);
  };

  const deleteThreadRefs: CheckpointService["deleteThreadRefs"] = async (input) => {
    // Per-thread memory goes whatever git says: the thread is being deleted,
    // so nothing may keep growing on its behalf.
    startedTurns.delete(input.threadId);
    completedTurns.delete(input.threadId);
    truncatedTurns.delete(input.threadId);
    owedPrunes.delete(input.threadId);
    dropCache(input.threadId);
    if ((await options.repositoryGone?.(input.cwd)) === true) {
      return;
    }
    if (!(await isInsideWorkTree(runner, input.cwd))) {
      return;
    }
    const refs = await listRefNames(input.threadId, input.cwd);
    await deleteRefs(input.threadId, input.cwd, refs);
  };

  const assertRollbackSupported: CheckpointService["assertRollbackSupported"] = (adapter) => {
    if (adapter === "grok" || adapter === "antigravity") {
      throw new CheckpointRollbackUnsupportedError(adapter);
    }
  };

  return {
    captureBaseline,
    captureTurnEnd,
    readTurnDiff,
    pruneAbove,
    deleteThreadRefs,
    assertRollbackSupported
  };
}
