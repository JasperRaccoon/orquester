import assert from "node:assert/strict";
import { describe, it } from "node:test";

import { KNOWLEDGE_SIMILAR_MAX_EXAMPLES } from "@orquester/api";

import { graphSearchRequest } from "./graph-search.logic.ts";
import { EMPTY_KNOWLEDGE_QUERY } from "./query-state.ts";

describe("the dropdown's request", () => {
  it("searches the words within the collection chips; nothing without words", () => {
    assert.equal(graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, text: "  " }, [], 12), null);
    assert.equal(graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, similarTo: ["ke_1"] }, [], 12), null, "examples alone are the List view's");
    assert.deepEqual(graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, text: " paywalls " }, [], 12), { query: "paywalls", limit: 12, sort: "relevance" });
    assert.deepEqual(graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, text: "paywalls" }, ["kc_seo"], 12), { query: "paywalls", limit: 12, collections: ["kc_seo"], sort: "relevance" });
  });

  it("carries the shared query's filters, examples and sort, so Show all lists the same results", () => {
    const query = { text: "ads", similarTo: ["ke_1"], unlike: ["ke_2"], filters: { kinds: ["thread"], years: [] }, sort: "recent" as const };
    assert.deepEqual(graphSearchRequest(query, [], 12), {
      query: "ads",
      limit: 12,
      filters: { kinds: ["thread"] },
      similarTo: ["ke_1"],
      unlike: ["ke_2"],
      sort: "recent"
    });
    assert.equal(graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, text: "ads", unlike: ["ke_2"] }, [], 12)!.unlike, undefined, "unlike only goes with examples");
  });

  it("caps the examples at what the daemon takes", () => {
    const unlike = Array.from({ length: KNOWLEDGE_SIMILAR_MAX_EXAMPLES + 1 }, (_, i) => `ke_u${i}`);
    const request = graphSearchRequest({ ...EMPTY_KNOWLEDGE_QUERY, text: "ads", similarTo: ["ke_1"], unlike }, [], 12);
    assert.deepEqual(request?.unlike, unlike.slice(0, KNOWLEDGE_SIMILAR_MAX_EXAMPLES));
  });
});
