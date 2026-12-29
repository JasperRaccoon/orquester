/**
 * Grok adapter — token usage and cost (`TurnTokenUsage`,
 * `thread.token-usage.updated`).
 *
 * CLI 1.0.34 emits usage in four places (fixtures observation 14):
 *
 * - **every streamed chunk** carries `_meta.totalTokens`, the running context
 *   size;
 * - the **`session/prompt` result** carries a complete per-turn block
 *   including `costUsdTicks` (USD × 1e9);
 * - `_x.ai/session_notification` `turn_completed` repeats the same `usage`
 *   object; and
 * - `response_completed` reports per-model-call usage in snake_case.
 *
 * The context window is
 * `initialize._meta.modelState.availableModels[]._meta.totalContextTokens`, so
 * `reportsContextWindow` is **true** for Grok. ACP 0.11.3 also defines
 * `Usage` / `UsageUpdate`; this CLI does not use them, preferring `_meta`.
 */

import { nonNegativeNumber, type TurnTokenUsage } from "@orquester/api/agent-chat";

import type { XaiUsage } from "./acp/_generated/xai.ts";
import { asRecord as record } from "./normalizer-state.ts";

/** The camelCase `usage` block from `session/prompt._meta` or `turn_completed`. */
export function parseXaiUsage(value: unknown): XaiUsage | undefined {
  const block = record(value);
  if (block === undefined) {
    return undefined;
  }
  const inputTokens = nonNegativeNumber(block["inputTokens"]);
  const outputTokens = nonNegativeNumber(block["outputTokens"]);
  if (inputTokens === undefined && outputTokens === undefined) {
    return undefined;
  }
  return {
    inputTokens: inputTokens ?? 0,
    outputTokens: outputTokens ?? 0,
    totalTokens: nonNegativeNumber(block["totalTokens"]) ?? (inputTokens ?? 0) + (outputTokens ?? 0),
    cachedReadTokens: nonNegativeNumber(block["cachedReadTokens"]),
    cacheCreationTokens: nonNegativeNumber(block["cacheCreationTokens"]),
    reasoningTokens: nonNegativeNumber(block["reasoningTokens"]),
    costUsdTicks: nonNegativeNumber(block["costUsdTicks"])
  };
}

/**
 * `usage` → the `TurnTokenUsage`: `complete` when there is one (the parsers
 * fill a missing side with 0), `unavailable` when the turn produced none —
 * which is what a locally handled slash command (`/compact`, `/context`)
 * reports, since those carry no `usage` block at all.
 *
 * `hasSubagents` is mandatory on the contract. Grok has no subagent usage
 * rollup on this surface, so it is `false` unless the caller knows better
 * from the background-task roster.
 */
export function turnTokenUsage(usage: XaiUsage | undefined, hasSubagents = false): TurnTokenUsage {
  if (usage === undefined) {
    return { usageScope: "main_agent", usageStatus: "unavailable", hasSubagents };
  }
  return {
    usageScope: "main_agent",
    usageStatus: "complete",
    inputTokens: usage.inputTokens,
    outputTokens: usage.outputTokens,
    hasSubagents,
    ...(usage.cachedReadTokens === undefined ? {} : { cachedInputTokens: usage.cachedReadTokens }),
    ...(usage.cacheCreationTokens === undefined ? {} : { cacheCreationTokens: usage.cacheCreationTokens }),
    ...(usage.reasoningTokens === undefined ? {} : { reasoningTokens: usage.reasoningTokens })
  };
}

/**
 * The snake_case `response_completed.usage`, which reports ONE model call
 * rather than the turn. Normalised to the same shape so the two sources can be
 * compared, but it is never used as the turn's total — `turn_completed` and
 * the RPC result are.
 */
export function parseResponseCompletedUsage(value: unknown): XaiUsage | undefined {
  const block = record(value);
  if (block === undefined) {
    return undefined;
  }
  const inputTokens = nonNegativeNumber(block["input_tokens"]);
  const outputTokens = nonNegativeNumber(block["output_tokens"]);
  if (inputTokens === undefined && outputTokens === undefined) {
    return undefined;
  }
  return {
    inputTokens: inputTokens ?? 0,
    outputTokens: outputTokens ?? 0,
    totalTokens: (inputTokens ?? 0) + (outputTokens ?? 0),
    cachedReadTokens: nonNegativeNumber(block["cache_read_input_tokens"]),
    cacheCreationTokens: nonNegativeNumber(block["cache_creation_input_tokens"]),
    reasoningTokens: nonNegativeNumber(block["reasoning_tokens"])
  };
}

/**
 * The `session/prompt` result's `_meta`, which is the **richest** of the four
 * sources: it is the only one carrying both the usage block and the resulting
 * context size, so it beats the `prompt_complete` notification that races it.
 */
interface PromptResultUsage {
  /** Context size AFTER the turn. Absent when the provider reported 0. */
  readonly contextTokens?: number;
  readonly usage?: XaiUsage;
}

export function parsePromptResultUsage(meta: unknown): PromptResultUsage {
  const block = record(meta);
  if (block === undefined) {
    return {};
  }
  const usage = parseXaiUsage(block["usage"]);
  const total = nonNegativeNumber(block["totalTokens"]);
  return {
    // 0 means "no measurement" (a locally handled slash command), not "the
    // context is empty" — reporting it would blank the meter after `/compact`.
    ...(total === undefined || total === 0 ? {} : { contextTokens: total }),
    ...(usage === undefined ? {} : { usage })
  };
}
