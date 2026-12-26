# Parts of this unit's tests that are not in this crate

- `mcp/tools/conversation.chat.test.ts`, "create_session card: the permission mode shown is the one the chat will get": its first call, by a chat whose
  own mode is `"bypass-everything"` (cast `as never`), cannot be made. `RuntimeMode` is a closed enum in `orq-api-agent-chat-3`, so no `ThreadCaller`
  has a mode this build does not know. The rule it checks ("an unknown caller mode opens the narrowest") is a function of the mode's text and is tested
  in `orq-mcp-gate-1` (`turn_policy_test.rs`). Behaviour difference: the TS daemon runs such a chat's calls as the narrowest mode; here
  `build_thread_caller` fails to read the head and every session-tool call of that chat is refused. The ported test pins that refusal.
