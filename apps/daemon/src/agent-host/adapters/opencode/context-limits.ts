/**
 * OpenCode adapter — the user's autocompact limits, as the server takes them.
 *
 * OpenCode compacts when a model's `limit` is nearly full and has no setting of its own for when,
 * so a limit chosen here is a smaller `limit` for that model, in the server's
 * `OPENCODE_CONFIG_CONTENT`. The config replaces `limit` whole and wants `context` and `output`
 * together, so the model's real figures are read first; they are also the most a limit can be.
 */

import type { ProviderListResponse } from "./routes.ts";
import { modelContextLimits } from "./snapshot.ts";

interface OpenCodeContextLimits {
  /** What to merge into `OPENCODE_CONFIG_CONTENT`. */
  config: { provider: Record<string, { models: Record<string, { limit: Record<string, number> }> }> };
  /** The real `limit.context` of the models it changes, by `provider/model`. */
  originals: ReadonlyMap<string, number>;
}

function isTokens(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value) && value > 0;
}

/**
 * The override for `limits` (tokens by `provider/model`) over `catalogue`, or null when it changes
 * nothing: a model that is not connected, or already has no more than its limit, is left alone.
 */
export function openCodeContextLimits(
  limits: Readonly<Record<string, number>>,
  catalogue: ProviderListResponse
): OpenCodeContextLimits | null {
  const real = modelContextLimits(catalogue);
  const originals = new Map<string, number>();
  const provider: OpenCodeContextLimits["config"]["provider"] = {};
  for (const row of catalogue.all) {
    for (const [modelId, model] of Object.entries(row.models)) {
      const slug = `${row.id}/${model?.id ?? modelId}`;
      const tokens = Object.hasOwn(limits, slug) ? limits[slug] : undefined;
      const context = real.get(slug);
      const output = model?.limit?.output;
      if (tokens === undefined || context === undefined || tokens >= context || !isTokens(output)) continue;
      const input = model?.limit?.input;
      const entry = (provider[row.id] ??= { models: {} });
      entry.models[modelId] = {
        limit: { context: tokens, ...(isTokens(input) ? { input: Math.min(input, tokens) } : {}), output }
      };
      originals.set(slug, context);
    }
  }
  return originals.size > 0 ? { config: { provider }, originals } : null;
}
