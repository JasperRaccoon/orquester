# Not ported literally

- `agent-profile/adapters/codex/index.test.ts`: only "enabling an installed plugin reads its VERSION directory: provides, the pointing check,
  and a missing cache still cards" needs the profile service, its routes and an MCP call, so it alone is here (`tests/part3/index_test.rs`).
  The file's other thirty tests are in `orq-agent-profile-adapters-3`, `agent_profile/adapters/codex/mod_test.rs`. This is why this crate has
  fewer tests than its TypeScript files.
- `agent-host/adapters/codex/testing.ts`: three of its shapes are elsewhere. `codexTurn` and `agentMessageItem` are `turn` and
  `agent_message_item` in `orq-adapter-codex-4`, `agent_host/adapters/codex/test_support.rs`, beside the tests of the normaliser that use them; here
  the tests write the frame's JSON. `buildGreenGoal` is `known_goal` in `tests/part2/session_test.rs`.
