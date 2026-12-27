# Not ported literally

- `agent-profile/adapters/codex/index.test.ts`: only "enabling an installed plugin reads its VERSION directory: provides, the pointing check,
  and a missing cache still cards" needs the profile service, its routes and an MCP call, so it alone is here (`tests/part3/index_test.rs`).
  The file's other thirty tests are in `orq-agent-profile-adapters-3`, `agent_profile/adapters/codex/mod_test.rs`. This is why this crate has
  fewer tests than its TypeScript files.
- `agent-profile/e2e-mcp.test.ts` and `agent-host/adapters/codex/child-question.test.ts`: the TypeScript also leaves what one test saw in a
  temp file and prints its path as a diagnostic. Nothing is asserted on it, so it is not written.
