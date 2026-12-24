/**
 * The autocompact limits a user can set per model (Settings → Agent chat): what the catalogue
 * offers, and the field's text as tokens and back.
 */

import { agentAdapterLabel, type ProviderModel, type ProviderSnapshot } from "@orquester/api/agent-chat";
import { AUTO_COMPACT_MIN_TOKENS } from "@orquester/config";

/** Where the catalogue does not say how much a model has; its CLI still holds it to that. */
const UNKNOWN_MAX_TOKENS = 2_000_000;

export interface AutoCompactModel {
  /** What the limit is stored under. */
  key: string;
  name: string;
  /** Tells apart models of one name: the provider that serves it, or its full id. */
  detail?: string;
  maxTokens?: number;
  defaultTokens?: number;
}

export interface AutoCompactAgent {
  adapter: string;
  label: string;
  models: AutoCompactModel[];
}

const tokens = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.floor(value) : undefined;

/** The model's limit, or null when none can be set. Read by field: an agent host may be older than this client. */
export function autoCompactOf(model: ProviderModel | null | undefined): Pick<AutoCompactModel, "key" | "maxTokens" | "defaultTokens"> | null {
  const raw = model?.autoCompact as { key?: unknown; maxTokens?: unknown; defaultTokens?: unknown } | null | undefined;
  if (typeof raw?.key !== "string" || raw.key.length === 0) return null;
  const maxTokens = tokens(raw.maxTokens);
  if (maxTokens !== undefined && maxTokens < AUTO_COMPACT_MIN_TOKENS) return null;
  const defaultTokens = tokens(raw.defaultTokens);
  return {
    key: raw.key,
    ...(maxTokens !== undefined ? { maxTokens } : {}),
    ...(defaultTokens !== undefined ? { defaultTokens } : {})
  };
}

/**
 * The agents with a model whose limit can be set, one row per limit: an alias of a model ("Default")
 * gives way to the model's own name. A limit whose model is no longer listed keeps a row, so it can
 * still be taken away.
 */
export function autoCompactAgents(
  providers: readonly ProviderSnapshot[],
  limits: Readonly<Record<string, Readonly<Record<string, number>>>>
): AutoCompactAgent[] {
  const agents: AutoCompactAgent[] = [];
  for (const provider of providers) {
    const rows = new Map<string, AutoCompactModel>();
    const aliases = new Set<string>();
    for (const model of provider.models) {
      const limit = autoCompactOf(model);
      if (limit === null || (rows.has(limit.key) && !aliases.has(limit.key))) continue;
      if (model.slug === "default") aliases.add(limit.key);
      else aliases.delete(limit.key);
      rows.set(limit.key, { ...limit, name: model.name, ...(model.subProvider !== undefined ? { detail: model.subProvider } : {}) });
    }
    for (const key of Object.keys(Object.hasOwn(limits, provider.id) ? limits[provider.id]! : {})) {
      if (!rows.has(key)) rows.set(key, { key, name: key });
    }
    if (rows.size > 0) agents.push({ adapter: provider.id, label: agentAdapterLabel(provider.id), models: [...rows.values()] });
  }
  return agents;
}

/** Tokens as the field shows them: thousands. */
export function autoCompactText(value: number | undefined): string {
  return value === undefined ? "" : String(value / 1000);
}

/**
 * The field's text as a limit inside what the model takes: `null` for an empty field (automatic),
 * `undefined` for text that is no number. Thousands, as the field says; "1m" and a count written
 * out whole ("800000") are understood too.
 */
export function parseAutoCompactText(text: string, maxTokens: number | undefined): number | null | undefined {
  const clean = text.replace(/[\s,_]/g, "").toLowerCase();
  if (clean === "") return null;
  const match = /^(\d+(?:\.\d+)?)([km]?)$/.exec(clean);
  if (match === null) return undefined;
  const amount = Number(match[1]);
  const unit = match[2] === "m" ? 1_000_000 : match[2] === "" && amount >= 10_000 ? 1 : 1000;
  const max = maxTokens ?? UNKNOWN_MAX_TOKENS;
  return Math.min(max, Math.max(AUTO_COMPACT_MIN_TOKENS, Math.round(amount * unit)));
}

/** `limits` with one model's set, or taken away with `null`. */
export function withAutoCompactLimit(
  limits: Readonly<Record<string, Readonly<Record<string, number>>>>,
  adapter: string,
  key: string,
  value: number | null
): Record<string, Record<string, number>> {
  const models = { ...(Object.hasOwn(limits, adapter) ? limits[adapter] : {}) };
  if (value === null) delete models[key];
  else models[key] = value;
  const next: Record<string, Record<string, number>> = { ...limits, [adapter]: models };
  if (Object.keys(models).length === 0) delete next[adapter];
  return next;
}
