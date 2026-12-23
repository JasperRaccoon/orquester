import assert from "node:assert/strict";
import { test } from "node:test";
import { bestEntry, filterEntries } from "./new-tab.logic";

const entries = [
  { id: "claude", label: "Claude Code", keywords: "agent" },
  { id: "opencode", label: "OpenCode", keywords: "agent" },
  { id: "bash", label: "Bash", keywords: "terminal shell" },
  { id: "todo", label: "Revisión", keywords: "to-do list" }
];

test("a query keeps the entries that hold every word, in names or keywords and whatever the accents", () => {
  const ids = (query: string) => filterEntries(entries, query).map((entry) => entry.id);
  assert.deepEqual(ids("  "), ["claude", "opencode", "bash", "todo"]);
  assert.deepEqual(ids("code agent"), ["claude", "opencode"]);
  assert.deepEqual(ids("terminal"), ["bash"]);
  assert.deepEqual(ids("revision"), ["todo"]);
  assert.deepEqual(ids("zsh"), []);
});

test("Enter runs the name the query starts before one that only contains it", () => {
  assert.equal(bestEntry(filterEntries(entries, "open"), "open")?.id, "opencode");
  assert.equal(bestEntry(filterEntries(entries, "code"), "code")?.id, "claude");
  assert.equal(bestEntry(filterEntries(entries, "zsh"), "zsh"), null);
});
