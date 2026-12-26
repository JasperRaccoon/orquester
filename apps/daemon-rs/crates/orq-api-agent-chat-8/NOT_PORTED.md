Every test is ported. Of `session-tools.test.ts` only the test that goes through `slimActivityPayload` is here
(`src/api_pkg/agent_chat/session_tools_test.rs`); the other 14 need `session_tools.rs` alone and are beside it, in
`orq-api-1` (`src/api_pkg/agent_chat/session_tools_test.rs`). `scripts/parity.mjs` counts all 15 for this crate, and takes a
`/…/.test(detail)` call in `slim.test.ts` for one more.
