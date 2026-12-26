//! Port of apps/daemon/src/agent-host/adapters/codex/session-tools.ts
//!
//! Codex adapter: the `orquester` session-tool server (design 2026-10-14 §1.2–§1.4).
//!
//! - **Transport.** Thread config over app-server JSON-RPC, on `thread/start` AND `thread/resume` (both carry `config`):
//!   `mcp_servers.orquester` = the host's loopback endpoint with `bearer_token_env_var`. The credential itself is only in the
//!   `codex app-server` child's env (one child per thread), never in argv or in a frame, so `raw.ndjson` never sees it either. The key is the
//!   dotted path, so the override sets that one server and leaves the user's own `mcp_servers` table alone.
//! - **Approvals.** `default_tools_approval_mode = "approve"`: Codex never raises an elicitation for these tools.
//! - **Instructions.** `turn/start`'s `additionalContext` with kind `application`: an additive context fragment that replaces nothing.
//!   `developer_instructions` stays null (`modes.rs`), and the user's input items are untouched.
//! - **The list** is the thread's manifest (unified MCP §9.4), served per request by the endpoint. Codex 0.159.0 ignores
//!   `notifications/tools/list_changed` and a reload does not reconnect the thread's server: a changed list reaches it through a session
//!   restart.
//! - **Denials (§12.1).** Each MCP server the manifest denies is switched off for this thread: `mcp_servers.<name>.enabled = false` in the
//!   same thread config (probed on 0.159.0: the user's server is never contacted). Our own `orquester` entry replaces a user's same-named
//!   one outright, so that name is never denied here.
//! - **Any server name** (probed on 0.159.0): Codex splits an override key on every `.` with no quoting (`mcp_servers."a.b".enabled`
//!   addresses a server `"a` and fails the thread, "invalid transport"), but any other character is fine in a dotted key. An override VALUE
//!   that is a table is merged into the config (a server keeps its transport and only `enabled` changes), while a key `mcp_servers` beside
//!   `mcp_servers.orquester` replaces the latter. So a name containing `.` is denied by sending the whole override as ONE `mcp_servers`
//!   table (ours and every denial in it); otherwise the dotted keys are kept.
//! - **Denying a server the thread's config does not define** (probed on 0.159.0): `enabled = false` alone fails `thread/start` ("invalid
//!   transport"); a COMPLETE disabled entry does not, but only with the defined server's own transport ("url is not supported for stdio"),
//!   and no single stub fits both. So the session reads the thread's effective config (`config/read` with its cwd) and sends
//!   `enabled = false` for a defined server and a disabled `url` stub ([`CODEX_DENIED_STUB_URL`]) for an undefined one. Without that read,
//!   `enabled = false` is sent, and a refusal names the server.
//! - **A user's own `orquester`** (probed on 0.159.0): the override is MERGED into a same-named server of the thread's config, so a user's
//!   stdio `orquester` plus our `url` fails `thread/start`, and an HTTP one would lend ours its headers. Where `orquester` is taken, ours is
//!   registered as `orquester_session` (`_2`, … while taken; [`codex_session_tools_server_name`]). The user's server is then denied by name
//!   only when it points at this daemon (the manifest says so); otherwise it is left alone. Rows name which server is ours
//!   (`data.sessionToolsServer`), and the instruction block says the chat's name for it.
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::AdditionalContextEntry;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgeArgv, McpServerSpec, McpServerTransport};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CODEX_SESSION_TOOLS_ALTERNATE_NAME, SESSION_TOOLS_SERVER_NAME};
use serde_json::Value;

/// The child env var the credential rides in. Its `_TOKEN` suffix also gets it masked in stderr.
pub const CODEX_SESSION_TOOLS_TOKEN_ENV: &str = "ORQUESTER_SESSION_TOOLS_TOKEN";

/// The `additionalContext` key the instruction block is filed under.
pub const CODEX_SESSION_TOOLS_CONTEXT_KEY: &str = "orquester";
/// The key a turn's own Orquester hint is filed under ([`codex_turn_hint_context`]).
pub const CODEX_TURN_HINT_CONTEXT_KEY: &str = "orquester-turn";

/// What a Codex session is given when session tools are on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodexSessionToolsLaunch {
    /// The loopback endpoint.
    pub url: String,
    /// The "Orquester" instruction block; "" for none.
    pub instructions: String,
    /// MCP servers to switch off in this thread (§12.1), by their config names.
    pub deny: Option<Vec<String>>,
    /// The tools advertised at launch (a Codex thread takes a new list only on restart).
    pub names: Option<IndexSet<String>>,
    /// The name ours is registered under in this thread (default `orquester`).
    pub server_name: Option<String>,
    /// The servers the thread's effective config defines (`config/read`), when read.
    pub configured: Option<IndexSet<String>>,
    /// boxes (spec 2026-10-19 §8.4): the CLI runs in a box, so ours is a stdio server there (`orq-agent mcp-bridge <serverId>`, whose host
    /// side holds the endpoint and its credential) instead of `url` + `bearer_token_env_var` (no token reaches the box).
    pub bridge: Option<McpBridgeArgv>,
}

/// `thread/start`'s (and `thread/resume`'s) `config` map, exported for the box overrides.
pub type CodexThreadConfig = IndexMap<String, CodexConfigValue>;
/// One `mcp_servers` override value.
pub type CodexConfigValue = Value;

/// `turn/start`'s `additionalContext`, by its key.
pub type CodexAdditionalContext = IndexMap<String, AdditionalContextEntry>;

/// Where a stub that denies a server the thread's config does not define points: never contacted.
pub const CODEX_DENIED_STUB_URL: &str = "http://127.0.0.1:9/orquester-denied";

/// The name our server takes in a thread whose effective config has `configured` servers: `orquester`, unless taken, then
/// `orquester_session`, `orquester_session_2`, … (never a taken one).
pub fn codex_session_tools_server_name(configured: &IndexSet<String>) -> String {
    if !configured.contains(SESSION_TOOLS_SERVER_NAME) {
        return SESSION_TOOLS_SERVER_NAME.to_owned();
    }
    let mut name = CODEX_SESSION_TOOLS_ALTERNATE_NAME.to_owned();
    let mut n = 2;
    while configured.contains(&name) {
        name = format!("{CODEX_SESSION_TOOLS_ALTERNATE_NAME}_{n}");
        n += 1;
    }
    name
}

/// The thread `config` that switches the denied servers off, also without our own server (no grant: `ours` empty, so a daemon-pointing
/// `orquester` of the config is denied like any other). `configured`: the servers the thread's config defines, when read. `extra`: the box
/// overrides ([`codex_box_mcp_overrides`]); a denial wins a name.
pub fn codex_deny_config(
    deny: &[String],
    ours: &str,
    configured: Option<&IndexSet<String>>,
    extra: Option<&IndexMap<String, CodexConfigValue>>,
) -> CodexThreadConfig {
    todo!()
}

/// The thread `config` overrides that attach the server (and switch the denied ones off). Names an env var, never the credential.
pub fn codex_session_tools_config(launch: &CodexSessionToolsLaunch, extra: Option<&IndexMap<String, CodexConfigValue>>) -> CodexThreadConfig {
    todo!()
}

/// One bridged server of [`codex_box_mcp_overrides`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodexBridgedMcpServer {
    pub name: String,
    /// The bridge's argv.
    pub command: String,
    pub args: Vec<String>,
    /// The bridged server's own transport.
    pub transport: McpServerTransport,
    /// The names of a stdio server's env values.
    pub env_keys: Vec<String>,
}

/// boxes (spec 2026-10-19 §8.4): the overrides that move a box thread's own MCP servers to the host. A bridged stdio server keeps its name
/// and becomes `orq-agent mcp-bridge <serverId>`; its env keys are blanked (an override table is MERGED into the server's, so the box's copy
/// of a value would otherwise ride into the bridge process). A bridged HTTP server (host loopback, or secret headers) cannot turn into a
/// stdio one under its own name (Codex refuses a `url` merged with a `command`): it is switched off and its bridge registered as
/// `<name>_host`.
///
/// A "Run in box" server (`in_box`, of which only the name, transport, env and headers are read) keeps running in the box, but the box's copy
/// of its config has every env and header value blanked by the sync: its `env` / `http_headers` values from the host's definition are merged
/// back here, in the thread's config, which reaches the app-server over its stdio and never a file in the box.
pub fn codex_box_mcp_overrides(bridged: &[CodexBridgedMcpServer], in_box: &[McpServerSpec]) -> IndexMap<String, CodexConfigValue> {
    todo!()
}

/// `turn/start`'s `additionalContext` for the instruction block, or `None` for none.
pub fn codex_session_tools_context(launch: Option<&CodexSessionToolsLaunch>) -> Option<CodexAdditionalContext> {
    todo!()
}

/// `turn/start`'s `additionalContext` for a turn that refers to another chat, while `search_sessions` is advertised: Orquester's hint beside
/// the user's input, never in it (`session_tools/mention_hint.rs`). `None` for any other turn.
pub fn codex_turn_hint_context(launch: Option<&CodexSessionToolsLaunch>, text: &str) -> Option<CodexAdditionalContext> {
    todo!()
}
