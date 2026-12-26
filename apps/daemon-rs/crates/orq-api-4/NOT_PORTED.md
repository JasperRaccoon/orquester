Every test is ported. `scripts/parity.mjs` counts 106 `test()` calls for 105 Rust tests: it takes three
`/…/.test(…)` calls of `handoff.test.ts` for tests, and the two loops of `fold.retention.test.ts` make two tests each.

What a `&str` cannot hold is left out: `utf8ByteLength("\ud800")` and the "never half a surrogate pair" checks of
`handoff.test.ts`. The lone surrogates of `knowledge.test.ts` are given to `knowledge_worker_char_size` as UTF-16 units instead.
