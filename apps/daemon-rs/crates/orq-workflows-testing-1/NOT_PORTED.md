# Tests of this unit that are in another crate

- `services.test.ts`, the four "projects" tests: `crates/orq-workflows-1/src/workflows/projects_test.rs`, beside the module they test.
- `services.test.ts`, "pushes per settings.notify, debounced per workflow and kind": `crates/orq-workflows-1/src/workflows/notifier_test.rs`.
- `testing/fakes.ts`, `createWorkflowRequest`: `request` in `crates/orq-workflows-2/src/workflows/service_test.rs` and `create_body` in `crates/orq-mcp-6/src/workflows/routes_test.rs`; the first is below this crate.

# Cases inside ported tests that Rust types cannot hold

- `engine.test.ts`, the executor that answers `{ status: "weird" }`: `NodeResult` is a closed enum.
- `engine-fixes.test.ts`, "Object.prototype untouched": a `Value` has no prototype to write to.
- `loops/state.test.ts`, "a fresh object: the stale execution is told by it": the reset writes the block in place, and has no identity to compare.
- `services.test.ts`, the sweep's chat threads (`{ thread: { items } }` alone): a thread snapshot is read whole, so the test's are whole.

# TypeScript exports under another form

- `HeldRunStore` of `testing/fakes.ts`: `Hold` with its `hold_saves`, which holds the saves of any run store.
- `restartable` of `testing/harness.ts`: the `Env` of the test files, which boots one engine after another over the same stores.
