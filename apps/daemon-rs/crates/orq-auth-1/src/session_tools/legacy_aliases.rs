//! Port of apps/daemon/src/session-tools/legacy-aliases.ts
//!
//! Legacy chat-tool aliases (unified MCP design 2026-10-15 §14.1, D-9): an agent host that booted before the unified catalog still advertises the 16
//! old session-tool names, and its chats call them until its drain-restart. Once the catalog no longer serves such a name, the daemon maps the call
//! onto the tool that replaced it, with the OLD semantics:
//!
//! - `thread_send` without `wait` → `send_message {reply: "none"}` (a working target is steered, as before); with `wait` → `send_message {reply:
//!   "wait"}` and `ctx.legacy_alias`, which tells `send_message` to skip the queue rule's notify conversion (a timeout just returns);
//! - `thread_create` → `create_session {reply: "none"}`; `delegate_task` → `create_session {delegate: true, reply: "none"}` (the old tool never
//!   delivered results);
//! - `task_status` → `get_session`; `thread_wait` / `task_wait` → `wait_for_session`; `thread_interrupt` / `task_cancel` → `control_session {action:
//!   "interrupt"}`;
//! - `thread_list` → `list_sessions`, `thread_read` → `read_transcript`, `thread_fork` → `fork_session`, `thread_merge_back` → `merge_back_session`,
//!   `agent_catalog` → `list_agents` (its chat view).
//!
//! A name the catalog still serves is never aliased (the catalog's own tool answers it), and an alias whose target the catalog does not serve yet is
//! no alias: the name is then unknown. The aliases' input shapes are a frozen copy of the old tools' FIELD NAMES: the target's own schema validates
//! the mapped arguments, so its refusal text is the one every caller meets.
//!
//! Daemon-only: the route (`route.rs`) resolves names through [`chat_tool_by_name`].
use orq_mcp_catalog_1::mcp::catalog::contract::AnyOrquesterTool;

/// A chat tool by name: the catalog's own, else the alias of a legacy name whose target the catalog serves (old semantics), else `None`. `lookup`
/// replaces the catalog (tests); only the catalog's aliases are cached.
pub fn chat_tool_by_name(name: &str, lookup: Option<&dyn Fn(&str) -> Option<AnyOrquesterTool>>) -> Option<AnyOrquesterTool> {
    todo!()
}
