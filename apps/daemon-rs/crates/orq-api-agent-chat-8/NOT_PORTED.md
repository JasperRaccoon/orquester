The part of `mcp-app.ts` that only the client's frame uses is not here: `MCP_APP_PROTOCOL_VERSION`, `MCP_APP_DEFAULT_HEIGHT`,
`MCP_APP_MAX_HEIGHT`, `MCP_APP_MAX_MESSAGE_BYTES`, `McpAppToolCall`, `mcpAppToolCallOfActivityPayload`,
`mcpAppCspReachesOrigin`, `mcpAppReferencesEqual`, `isMcpAppUnloadNotice`, `mcpAppAllowAttribute`, `clampMcpAppHeight`, and
their tests in `mcp-app.test.ts`:

- "the original call is read in each provider's layout"
- "the allow attribute names only declared permissions, and heights clamp"
- "an app whose domains reach Orquester's own origin is recognised"

Every other test is ported. Of `session-tools.test.ts` only the test that goes through `slimActivityPayload` is here
(`src/api_pkg/agent_chat/session_tools_test.rs`); the other 14 need `session_tools.rs` alone and are beside it, in
`orq-api-1` (`src/api_pkg/agent_chat/session_tools_test.rs`). `scripts/parity.mjs` counts all 15 for this crate, and takes a
`/…/.test(detail)` call in `slim.test.ts` for one more.
