Every test is ported (5 of `agent-catalog.test.ts`, 11 of `outcomes.test.ts`, 8 of `validate.gates.test.ts`, 61 of
`validate.test.ts`). `scripts/parity.mjs` counts 87 because it takes the two `/…/.test(json.problems[0])` calls of
`outcomes.test.ts` for `test()` cases.

One input differs: "rejects a non-object and non-JSON" uses a cyclic object, which a `Value` cannot hold; the Rust test reaches
the same `not_json` answer with nesting deeper than JSON is written to.
