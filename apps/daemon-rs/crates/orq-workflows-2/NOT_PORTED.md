Every test is here but these, and `scripts/parity.mjs` counts 52 `test()` calls for 51 Rust tests (49 of them ported; two more in
`run_store_test.rs` say "Not in the TS suite"):

- `reference-index.test.ts`: its three "index …" tests use the index alone and are beside it, in `orq-workflows-1`
  (`src/workflows/reference_index_test.rs`).

Two tests carry a part another way, for want of the JavaScript they use:

- `reference-index.test.ts`, "a load that fails part-way never leaves a known index": TS makes the load fail with a logger that throws.
  `rt::console::Logger` cannot fail, so `load()` has no such ending and no "could not be loaded" reason. `part_way_load_never_shows_a_known_index`
  asks the index from inside that same warning, and after a load dropped part-way: unknown both times.
- `secrets.test.ts`, "names and values are validated": the value `42`. `set` takes a `&str`; the route refuses a body whose value is not one.

`storage-fixes.test.ts` replaces `fs.rename` to hold one save back; the Rust test holds that save's task instead.
