Every test is ported. `scripts/parity.mjs` counts 103 `test()` calls for the 105 Rust tests that port them: the two loops of
`fold.retention.test.ts` make two tests each.

What a `&str` cannot hold is left out: `utf8ByteLength("\ud800")` and the "never half a surrogate pair" checks of
`handoff.test.ts`. The lone surrogates of `knowledge.test.ts` are given to `knowledge_worker_char_size` as UTF-16 units instead.

Four Rust tests have no TS counterpart and say so: one in `handoff_test.rs`, three in `knowledge_test.rs`.

Exports left out:

- `packages/api/src/forge-links.ts`, `forgeLinkDescription`: only the pill in `packages/ui` shows it.
- `packages/api/src/desktops.ts`, `isDesktopActionKind`, `DesktopVncControlMessage`, `DesktopAudioServerJsonMessage` and
  `DesktopAudioClientMessage`: only `packages/ui` uses them. The daemon has `DesktopActionKind::from_name` and reads the pings as JSON.
