# Assertions of this unit that are not in this crate

- `mcp/tools/sessions.chat.test.ts`, "update_session: own title yes, own settings no; children only; never a broader mode", its last
  sub-case: a caller whose `runtimeMode` is `"god-mode" as never` is allowed no mode ("allowed: none"). `ThreadCaller::runtime_mode` is
  the closed enum `RuntimeMode`, so no such caller can be built; every other assertion of that test is in
  `tests/part1/sessions_chat_test.rs`.
