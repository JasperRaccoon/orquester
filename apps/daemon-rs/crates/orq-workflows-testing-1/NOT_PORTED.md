# Tests of this unit that are in another crate

- `services.test.ts`, the four "projects" tests: `crates/orq-workflows-1/src/workflows/projects_test.rs`, beside the module they test.
- `services.test.ts`, "pushes per settings.notify, debounced per workflow and kind": `crates/orq-workflows-1/src/workflows/notifier_test.rs`.

# Cases inside ported tests that Rust types cannot hold

- `engine.test.ts`, the executor that answers `{ status: "weird" }`: `NodeResult` is a closed enum.
- `engine-fixes.test.ts`, "Object.prototype untouched": a `Value` has no prototype to write to.
- `engine-fixes.test.ts` ("a run whose saved state cannot be read…") and `engine-resume.test.ts` ("queued runs start after a restart…"):
  `definition: null`. `PersistedRun.definition` is required, so a block id this build refuses (`__proto__`) makes the state unreadable instead.
- `loops/state.test.ts`, "a fresh object: the stale execution is told by it": the reset writes the block in place, and has no identity to compare.
- `services.test.ts`, the sweep's chat threads (`{ thread: { items } }` alone): a thread snapshot is read whole, so the test's are whole.
