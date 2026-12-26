# Cases of this unit's tests that Rust types cannot hold

- `store/tool-output.test.ts`, "a lone high surrogate at the join's end reads as U+FFFD, and becomes the 4-byte pair when its low half
  arrives": a Rust string holds no lone UTF-16 surrogate, so a pair is never split across two deltas. `join_grows_with_its_events` keeps
  what is left of it: the join read between two events.
- `store/tool-output.test.ts`, "readToolOutputWindow pages a call's join to the byte": its surrogate pair split across two chunks is sent
  whole in one, for the same reason. The rest is ported.
- `store/tool-output.test.ts`, "toolOutputWindow windows a whole join": the `NaN` and fractional offsets and sizes, as the query's numbers
  are `i64`. `i64::MAX` stands in for `Infinity` and `1e21`.
