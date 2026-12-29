# Not ported

Two robustness tests of `ingestion/index.test.ts` feed what the Rust types cannot hold:

- "a malformed payload becomes a runtime.warning activity, not a throw": its event has `payload: null`. A `RuntimeEvent` always holds a
  payload of its type, so `ingest` never sees such a frame, nothing in the translation can throw, and the TS catch that writes the
  "Ingestion could not decode a provider event" row has no counterpart. An adapter that reads an odd frame answers for it where it builds the event.
- "a throwing liveness registry never escapes ingest": `LivenessRegistry::observe` and `clear` return nothing, so they cannot fail, and the
  "liveness.observe failed" / "liveness.clear failed" warnings have no counterpart.
  The hooks that can fail (`thread_context`, `placeholder_checkpoint`, `on_account_event`, `sink`) are caught and logged as in TS.

Every other test is ported. Tests that TS writes as a loop around `it()` are one table test each.

`eventsOfType` of `ingestion/test-harness.ts` has no counterpart: the Rust adapter tests filter the events' JSON in their own crates.

# TypeScript exports under another form

- `resolutionsOf` of `ingestion/test-harness.ts`: `resolutions_of` in `tests/part2/session_test.rs` of `orq-adapter-codex-7`, beside the tests that use it.
