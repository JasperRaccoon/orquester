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
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::{AdditionalContextEntry, AdditionalContextKind};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgeArgv, McpServerSpec, McpServerTransport};
use orq_api_agent_chat_13::api_pkg::agent_chat::{CODEX_SESSION_TOOLS_ALTERNATE_NAME, SESSION_TOOLS_SERVER_NAME};
use orq_agent_host_session_tools_2::agent_host::session_tools::mention_hint::session_mention_hint;
use orq_session_tools_1::session_tools::contract::SESSION_TOOL_CALL_TIMEOUT_MS;
use serde_json::{Value, json};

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

/// The `mcp_servers` entries a thread's config overrides: ours, and `{enabled: false}` per denial.
fn codex_server_overrides(
    launch: Option<&CodexSessionToolsLaunch>,
    deny: &[String],
    ours: &str,
    configured: Option<&IndexSet<String>>,
) -> IndexMap<String, CodexConfigValue> {
    let mut entries = IndexMap::new();
    if let Some(launch) = launch {
        // boxes: a box CLI reaches ours through the bridge; its credential stays on the host.
        let mut entry = match &launch.bridge {
            Some(bridge) => json!({ "command": bridge.command, "args": bridge.args }),
            None => json!({ "url": launch.url, "bearer_token_env_var": CODEX_SESSION_TOOLS_TOKEN_ENV }),
        };
        entry["default_tools_approval_mode"] = json!("approve");
        // Codex gives up on an MCP call after 60 s by default; a session tool that waits for the user (`request_secret`) ends its own wait
        // first.
        entry["tool_timeout_sec"] = json!(SESSION_TOOL_CALL_TIMEOUT_MS / 1000);
        entries.insert(ours.to_owned(), entry);
    }
    for name in deny {
        // Ours is never denied. Under `orquester` it replaces a user's same-named one (there is none: the session renamed ours when the config
        // has one); a user's `orquester` beside ours, under its alternate name, is denied like any server when it points at this daemon.
        if name == ours || name.is_empty() {
            continue;
        }
        // A name the thread's config does not define gets a complete, disabled stub (a valid transport, never contacted): `enabled = false`
        // alone would fail the thread ("invalid transport", probed). A defined one is merged with `enabled = false` (keeps its transport).
        let undefined = configured.is_some_and(|configured| !configured.contains(name));
        entries.insert(
            name.clone(),
            if undefined { json!({ "url": CODEX_DENIED_STUB_URL, "enabled": false }) } else { json!({ "enabled": false }) },
        );
    }
    entries
}

/// The thread `config` for `launch` (none: no server of ours) and the denials (§12.1): dotted keys `mcp_servers.<name>` while every name can be
/// one, else ONE `mcp_servers` table holding them all (see the module header), never a denial dropped.
fn codex_thread_config(
    launch: Option<&CodexSessionToolsLaunch>,
    deny: &[String],
    ours: &str,
    configured: Option<&IndexSet<String>>,
    extra: Option<&IndexMap<String, CodexConfigValue>>,
) -> CodexThreadConfig {
    let mut entries = codex_server_overrides(launch, deny, ours, configured);
    // boxes: the bridged replacements of the thread's own servers; ours and a denial win a name.
    for (name, entry) in extra.into_iter().flatten() {
        entries.entry(name.clone()).or_insert_with(|| entry.clone());
    }
    if entries.keys().any(|name| name.contains('.')) {
        return IndexMap::from([("mcp_servers".to_owned(), json!(entries))]);
    }
    let keyed = entries.into_iter().map(|(name, entry)| {
        // Only a bare `{enabled: false}` becomes the one dotted key; any other entry (boxes: a "Run in box" server's `{env}` alone) is a table
        // merged whole.
        let disable_only = entry.as_object().is_some_and(|entry| entry.len() == 1 && entry.get("enabled") == Some(&Value::Bool(false)));
        let whole = (name == ours && launch.is_some()) || !disable_only;
        if whole { (format!("mcp_servers.{name}"), entry) } else { (format!("mcp_servers.{name}.enabled"), Value::Bool(false)) }
    });
    keyed.collect()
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
    codex_thread_config(None, deny, ours, configured, extra)
}

/// The thread `config` overrides that attach the server (and switch the denied ones off). Names an env var, never the credential.
pub fn codex_session_tools_config(launch: &CodexSessionToolsLaunch, extra: Option<&IndexMap<String, CodexConfigValue>>) -> CodexThreadConfig {
    let ours = launch.server_name.as_deref().unwrap_or(SESSION_TOOLS_SERVER_NAME);
    codex_thread_config(Some(launch), launch.deny.as_deref().unwrap_or_default(), ours, launch.configured.as_ref(), extra)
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
    let mut entries = IndexMap::new();
    for server in in_box {
        let stdio = server.transport == McpServerTransport::Stdio;
        let values = if stdio { &server.env } else { &server.headers };
        let Some(values) = values.as_ref().filter(|values| !values.is_empty()) else { continue };
        entries.insert(server.name.clone(), if stdio { json!({ "env": values }) } else { json!({ "http_headers": values }) });
    }
    for server in bridged {
        let bridge = json!({ "command": server.command, "args": server.args });
        if server.transport == McpServerTransport::Stdio {
            let blanked: IndexMap<&String, &str> = server.env_keys.iter().map(|key| (key, "")).collect();
            let mut bridge = bridge;
            bridge["env"] = json!(blanked);
            bridge["env_vars"] = json!([]);
            entries.insert(server.name.clone(), bridge);
        } else {
            entries.insert(server.name.clone(), json!({ "enabled": false }));
            entries.insert(format!("{}_host", server.name), bridge);
        }
    }
    entries
}

/// One `application` context fragment under `key`.
fn application_context(key: &str, value: String) -> CodexAdditionalContext {
    IndexMap::from([(key.to_owned(), AdditionalContextEntry { value, kind: AdditionalContextKind::Application })])
}

/// `turn/start`'s `additionalContext` for the instruction block, or `None` for none.
pub fn codex_session_tools_context(launch: Option<&CodexSessionToolsLaunch>) -> Option<CodexAdditionalContext> {
    let launch = launch.filter(|launch| !launch.instructions.is_empty())?;
    let instructions = &launch.instructions;
    let value = match launch.server_name.as_deref().unwrap_or(SESSION_TOOLS_SERVER_NAME) {
        SESSION_TOOLS_SERVER_NAME => instructions.clone(),
        name => {
            let denied = launch.deny.iter().flatten().any(|denied| denied == SESSION_TOOLS_SERVER_NAME);
            let other = if denied {
                "The Codex config also has a server named `orquester` that points at Orquester; it is switched off in this chat."
            } else {
                "The Codex config also has a server named `orquester`: that one is the user's own, not Orquester's."
            };
            format!("{instructions}\n\nIn this chat Orquester's MCP server is named `{name}`: the tools above are that server's. {other}")
        }
    };
    Some(application_context(CODEX_SESSION_TOOLS_CONTEXT_KEY, value))
}

/// `turn/start`'s `additionalContext` for a turn that refers to another chat, while `search_sessions` is advertised: Orquester's hint beside
/// the user's input, never in it (`session_tools/mention_hint.rs`). `None` for any other turn.
pub fn codex_turn_hint_context(launch: Option<&CodexSessionToolsLaunch>, text: &str) -> Option<CodexAdditionalContext> {
    launch?.names.as_ref().filter(|names| names.contains("search_sessions"))?;
    session_mention_hint(text).map(|hint| application_context(CODEX_TURN_HINT_CONTEXT_KEY, hint.to_owned()))
}
