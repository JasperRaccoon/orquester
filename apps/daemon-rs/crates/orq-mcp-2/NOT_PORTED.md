Every test is ported. `scripts/parity.mjs` counts 7 `test()` calls for 6 Rust tests: it takes the `/inside project acme\/api/.test(…)`
of `addressing.test.ts` for a test.

`attachments.test.ts` belongs to the crate of `mcp/testing.ts` (its `FakeDaemonApi`), as `plan/units.json` lists it.
