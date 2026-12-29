# Tests of this unit that are not in this crate

- `store/binding.test.ts`, "an explicit `undefined` is also unchanged, never a clear": it tells a JS own property that holds `undefined` from an
  absent one. A Rust patch has a single `None` for both, so the case is the same as "an omitted field is UNCHANGED"
  (`omitted_field_is_unchanged` in `src/agent_host/store/binding_test.rs`).

# Cases inside ported tests that Rust types cannot hold

- `mcp/tools/output.test.ts` and the store's output windows: fractional and `NaN` offsets (the cursors are `i64`; `-1` and `2^53` stand in), and
  lone UTF-16 surrogates in a tool's output (a Rust string holds U+FFFD instead).

# TypeScript exports under another form

- `THREAD_ID_PATTERN`: the function `is_thread_id`.
