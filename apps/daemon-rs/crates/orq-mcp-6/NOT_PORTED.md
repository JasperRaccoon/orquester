Of `mcp/history.test.ts`, one odd input is left out: a snapshot whose `history.indexed` is not a boolean (`"yes"`). `ThreadHistoryBounds`
holds a `bool`, so it reads as `false` and the parent view names the turns without a row, where TypeScript names none. The agent host has
always written a boolean there. The other two odd bounds of that test (`hasOlder: 1`, `oldestRetainedOrdinal: "8"`) are ported.
