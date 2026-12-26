//! Port of apps/daemon/src/mcp/server.ts
use fastify::Fastify;
use orq_contracts_1::mcp::daemon_api_contract::DaemonApi;
use std::rc::Rc;

pub use orq_mcp_1::mcp::result::argument_problems;

/// 16 MiB: room for inline base64 attachments (spec §8.2).
const MCP_BODY_LIMIT: i64 = 16 * 1024 * 1024;

/// What [`register_mcp`] needs. Both functions are given the request's `Authorization` header.
#[derive(Clone)]
pub struct McpDeps {
    /// Built per request with the caller's own `Authorization` header, so every daemon call is authorised as the caller (spec §4.2).
    pub create_api: Rc<dyn Fn(Option<&str>) -> Rc<dyn DaemonApi>>,
    /// The external principal's `credentialId` for an authenticated request (`principal.rs` `external_credential_id`): every daemon call
    /// a tool makes acts as `{kind: "external", credentialId}`. Absent: `{kind: "external"}` without one.
    pub credential_id: Option<Rc<dyn Fn(Option<&str>) -> Option<String>>>,
}

impl McpDeps {
    /// `{ createApi }` alone.
    pub fn new(create_api: impl Fn(Option<&str>) -> Rc<dyn DaemonApi> + 'static) -> Self {
        Self { create_api: Rc::new(create_api), credential_id: None }
    }
}

/// 3.0.0: the unified catalog (design 2026-10-15 §11): 41 tools, renamed and merged from the 72-tool 2.x surface.
pub const SERVER_VERSION: &str = "3.0.0";

/// ≤ 2 KB: Claude Code truncates server instructions around there (and surfaces them only with tool search on), so every load-bearing rule
/// is also in the description of the tool it governs. Every tool it names is an external catalog tool.
pub const SERVER_INSTRUCTIONS: &str = r#"Orquester MCP drives Orquester's agent chats (Claude Code, Codex, OpenCode, Grok) like its GUI. A session is a tab: an agent chat, or a terminal (listed and closable only). Address sessions by sessionId (list_sessions) and projects by absolute path or "workspace/project" (list_projects). list_agents gives the valid agents, models, options, permission modes and accounts for create_session and update_session.
create_session opens a chat (or resumes one from list_conversations), optionally with a first prompt. send_message talks to a chat: reply "wait" (default) returns the reply of the turn it causes, queued behind a working chat; reply "none" returns at once, steering a working chat. get_session shows status, pending requests, plan, lineage and context; read_transcript what was said and done; read_tool_output a tool row's whole output; get_turn_diff a turn's diff; search_sessions searches chats. respond_to_request answers (or dismisses) a question or decides a tool approval. control_session interrupts, stops, compacts, rewinds or closes. fork_session branches a chat; merge_back_session sends a fork's result back. wait_for_session blocks until a session needs you: pass its cursor back as `after`; never poll. Attachments are inline ({path} in the sandbox or {name, base64}).
Read only: read_file, get_git_state, get_usage (percentages are % used). Notes: list_todos, update_todos, list_saved_prompts, update_saved_prompts. notify_user pushes to the user's devices.
Workflows: list_workflow_block_types first, then create_workflow (dryRun validates); edit with update_workflow ops (revision from get_workflow); preview_expression checks a {{ }} template; run_workflow takes the revision; get_workflow_runs shows runs. Agent profiles (each CLI's MCP servers, skills, plugins, hooks, commands, instructions): get_agent_profile, then edit_agent_profile; secret values are write-only. Desktops: get_desktops, control_desktop.
Errors carry a code (SESSION_BUSY, PENDING_REQUEST, INVALID_ARGUMENT…) and a message naming the fix."#;

/// Mount `POST /mcp` (Streamable HTTP, stateless, JSON responses); GET and DELETE answer 405. The caller registers this ONLY on the HTTP
/// transport, behind the global bearer hook: the unix socket is unauthenticated.
pub fn register_mcp(app: &Fastify, deps: McpDeps) {
    todo!()
}
