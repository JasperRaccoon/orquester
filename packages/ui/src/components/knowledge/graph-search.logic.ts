/**
 * The Graph view's search dropdown rules: the request it sends for the shared
 * Knowledge query, the keyboard highlight, the match bands' short names and
 * its "Show all" line. Pure — no React, no store.
 */

import type { KnowledgeMatchBand, KnowledgeSearchRequest, KnowledgeSearchResponse } from "@orquester/api";

import { searchRequestOf } from "./knowledge.logic";
import { hasFilters, type KnowledgeQuery } from "./query-state";

/**
 * The search the dropdown runs for `query`, or null when nothing is typed (a
 * "More like this" query without words is the List view's). The query's
 * filters, examples and sort go with it, so "Show all N results" opens the
 * List view on the same results.
 */
export function graphSearchRequest(query: KnowledgeQuery, collections: readonly string[], limit: number): KnowledgeSearchRequest | null {
  if (!query.text.trim()) return null;
  const request = searchRequestOf(query, "all", { limit });
  if (collections.length > 0) request.collections = [...collections];
  return request;
}

/** Whether the dropdown's results are narrowed by more than the words (filters or examples set in the List view). */
export function searchIsNarrowed(query: KnowledgeQuery): boolean {
  return hasFilters(query) || query.similarTo.length > 0;
}

// ---------------------------------------------------------------------------
// Keyboard highlight
// ---------------------------------------------------------------------------

interface SearchNavState {
  /** Options in the list. */
  count: number;
  /** The highlighted option; -1 with none. */
  index: number;
}

type SearchNavAction =
  /** New results: the first is highlighted (Enter opens it). */
  | { type: "results"; count: number }
  | { type: "down" }
  | { type: "up" }
  /** The pointer moved over an option. */
  | { type: "point"; index: number };

export const SEARCH_NAV_EMPTY: SearchNavState = { count: 0, index: -1 };

/** ↑/↓ move the highlight round the list (wrapping). */
export function searchNavReducer(state: SearchNavState, action: SearchNavAction): SearchNavState {
  if (action.type === "results") {
    const count = Math.max(0, Math.floor(action.count));
    return { count, index: count > 0 ? 0 : -1 };
  }
  const { count, index } = state;
  if (count === 0) return state.index === -1 ? state : { count, index: -1 };
  switch (action.type) {
    case "down":
      return { count, index: index < 0 ? 0 : (index + 1) % count };
    case "up":
      return { count, index: index < 0 ? count - 1 : (index - 1 + count) % count };
    case "point":
      return action.index >= 0 && action.index < count && action.index !== index ? { count, index: action.index } : state;
  }
}

/** The band as the dropdown says it, shorter than the List view's. */
export const BAND_LABEL: Record<KnowledgeMatchBand, string> = { strong: "Strong", good: "Good", weak: "Weak" };

/**
 * The dropdown's last line: "Show all 31 results" (the response's total when the daemon sends one).
 * The List view narrows to one collection at most, so with two or more collection chips on (`filter`)
 * it opens on every collection: no count is promised then.
 */
export function showAllLabel(answer: Pick<KnowledgeSearchResponse, "total" | "hits">, filter: readonly string[] = []): string {
  if (filter.length > 1) return "Show in List (all collections)";
  const total = typeof answer.total === "number" && Number.isFinite(answer.total) ? Math.max(0, Math.floor(answer.total)) : null;
  if (total === null) return "Show all results";
  return `Show all ${total.toLocaleString("en-US")} ${total === 1 ? "result" : "results"}`;
}
