import test from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import type { AgentUsage, UsageAccount } from "@orquester/api";

import { UsageLimitsTab } from "./UsageLimitsTab";

const LEGEND = /An even pace/;
const fresh = () => new Date().toISOString();
const session = () => ({ percent: 40, windowMinutes: 300, resetsAt: new Date(Date.now() + 2 * 3_600_000).toISOString() });

const agent = (over: Partial<AgentUsage> = {}): AgentUsage => ({
  id: "codex",
  available: true,
  stale: false,
  session: session(),
  weekly: null,
  asOf: fresh(),
  ...over
});
const account = (id: string, stale: boolean): UsageAccount => ({ id, label: id, available: true, stale, session: session(), weekly: null, asOf: fresh() });
const render = (usage: AgentUsage) => renderToStaticMarkup(createElement(UsageLimitsTab, { columns: [[usage]], missing: [] }));

test("the pace mark is explained only while a reading that draws it shows", () => {
  assert.match(render(agent()), LEGEND);
  assert.doesNotMatch(render(agent({ stale: true })), LEGEND, "a stale reading draws no mark");
  assert.doesNotMatch(render(agent({ asOf: "2020-01-01T00:00:00.000Z" })), LEGEND, "nor does an old one");
  assert.doesNotMatch(render(agent({ accounts: [account("a", true)] })), LEGEND, "the pooled numbers are not on screen beside accounts");
  assert.match(render(agent({ accounts: [account("a", true)], system: account("system", false) })), LEGEND);
});
