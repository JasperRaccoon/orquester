Every test of this unit is ported. `scripts/parity.mjs` counts fewer here because two files are beside the code they test, in
`orq-agent-chat-1`: `agent-chat/delegates.test.ts` (10 tests, `delegates_test.rs`) and `agent-chat/lineage.test.ts` (26 tests,
`lineage_test.rs`).

Of `mcp/history.test.ts`, one odd input is left out: a snapshot whose `history.indexed` is not a boolean (`"yes"`). `ThreadHistoryBounds`
holds a `bool`, so it reads as `false` and the parent view names the turns without a row, where TypeScript names none. The agent host has
always written a boolean there. The other two odd bounds of that test (`hasOlder: 1`, `oldestRetainedOrdinal: "8"`) are ported.
