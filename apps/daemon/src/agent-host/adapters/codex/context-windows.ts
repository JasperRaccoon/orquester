/**
 * Codex adapter — how much context each model can be given.
 *
 * `model/list` says nothing about context windows; the CLI's own catalogue does, and `codex debug
 * models` prints it (no session, no request). A thread may ask for a window with
 * `config.model_context_window`, which the CLI holds to the model's `max_context_window`; of that
 * raw window it hands out `effective_context_window_percent`, the figure `thread/tokenUsage`
 * reports and the one users see. Limits here are always the effective figure.
 */

import type { ProviderModel } from "@orquester/api/agent-chat";

import { AGENT_HOST_DEADLINES, withDeadline } from "../../support/deadline.ts";
import { spawnProviderChild } from "../../support/spawn.ts";

export interface CodexContextWindow {
  /** The model's default raw window. */
  defaultRaw: number;
  /** The largest raw window the CLI accepts for it. */
  maxRaw: number;
  /** How much of a raw window the CLI hands out, in percent. */
  effectivePercent: number;
}

/** The CLI's own figure for every model so far; used when the catalogue could not be read. */
const DEFAULT_EFFECTIVE_PERCENT = 95;
/** The catalogue carries each model's base instructions: hundreds of kilobytes. */
const MAX_OUTPUT_BYTES = 16 * 1024 * 1024;

function positive(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : undefined;
}

/** `codex debug models`' JSON as windows by model slug. Rows without a window are left out. */
export function parseCodexContextWindows(stdout: string): Map<string, CodexContextWindow> {
  const out = new Map<string, CodexContextWindow>();
  const parsed = JSON.parse(stdout) as { models?: unknown } | null;
  for (const row of Array.isArray(parsed?.models) ? (parsed.models as unknown[]) : []) {
    if (typeof row !== "object" || row === null) continue;
    const { slug, context_window, max_context_window, effective_context_window_percent } = row as Record<string, unknown>;
    const maxRaw = positive(max_context_window) ?? positive(context_window);
    if (typeof slug !== "string" || maxRaw === undefined) continue;
    const percent = positive(effective_context_window_percent);
    out.set(slug, {
      defaultRaw: positive(context_window) ?? maxRaw,
      maxRaw,
      effectivePercent: percent !== undefined && percent <= 100 ? percent : DEFAULT_EFFECTIVE_PERCENT
    });
  }
  return out;
}

/** Run `codex debug models`. Rejects when it fails or the CLI has no such command. */
export async function readCodexContextWindows(input: {
  bin: string;
  env: Record<string, string>;
  cwd: string;
  signal?: AbortSignal;
}): Promise<Map<string, CodexContextWindow>> {
  const child = spawnProviderChild({ command: input.bin, args: ["debug", "models"], env: input.env, cwd: input.cwd });
  const chunks: Buffer[] = [];
  let bytes = 0;
  child.stdout.on("data", (chunk: Buffer) => {
    bytes += chunk.length;
    if (bytes <= MAX_OUTPUT_BYTES) chunks.push(chunk);
  });
  child.stderr.resume();
  try {
    const reason = await withDeadline(child.exited, {
      label: "codex debug models",
      timeoutMs: AGENT_HOST_DEADLINES.probeMs,
      ...(input.signal !== undefined ? { signal: input.signal } : {})
    });
    if (reason.kind !== "exit" || reason.code !== 0) {
      throw new Error(`codex debug models ended with ${reason.kind === "exit" ? `code ${reason.code}` : reason.kind}`);
    }
  } finally {
    await child.kill();
  }
  return parseCodexContextWindows(Buffer.concat(chunks).toString("utf8"));
}

/** `models` with what each one's autocompact limit can be, where the catalogue knows the model. */
export function withCodexAutoCompact(
  models: readonly ProviderModel[],
  windows: ReadonlyMap<string, CodexContextWindow>
): ProviderModel[] {
  return models.map((model) => {
    const window = windows.get(model.slug);
    if (window === undefined) return model;
    const effective = (raw: number): number => Math.floor((raw * window.effectivePercent) / 100);
    return {
      ...model,
      autoCompact: { key: model.slug, maxTokens: effective(window.maxRaw), defaultTokens: effective(window.defaultRaw) }
    };
  });
}

/**
 * The thread config that gives a model `tokens` of effective context. The CLI compacts at 90% of
 * the raw window; saying so keeps a `model_auto_compact_token_limit` in the user's `config.toml`
 * from compacting earlier than the limit chosen here.
 */
export function codexAutoCompactConfig(
  tokens: number,
  window: CodexContextWindow | undefined
): { model_context_window: number; model_auto_compact_token_limit: number } {
  const raw = Math.ceil((tokens * 100) / (window?.effectivePercent ?? DEFAULT_EFFECTIVE_PERCENT));
  return { model_context_window: raw, model_auto_compact_token_limit: Math.floor(raw * 0.9) };
}
