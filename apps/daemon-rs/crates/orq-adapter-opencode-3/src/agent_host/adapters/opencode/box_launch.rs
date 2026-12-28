//! Port of apps/daemon/src/agent-host/adapters/opencode/box-launch.ts
//!
//! OpenCode adapter: `opencode serve` in a box.
//!
//! - The server runs in the box (`server.rs`, a box entry of the pool): its port is a free one there, its HTTP is forwarded to a loopback
//!   port here (`BoxConnection::forward_to_host`), and every client, the health check included, talks to the forwarded port.
//! - Logins: OpenCode in a box works with API-key providers only. The host's `auth.json` never goes to the box; each API key in it rides the
//!   server's `OPENCODE_CONFIG_CONTENT` (process env) as `provider.<id>.options.apiKey`. A provider signed in with OAuth refuses the launch
//!   with a clear message: its refresh token must never leave the host.
//! - MCP: the servers of the global config (`opencode.json[c]` under the config dir) that must run here are bridged through the same
//!   `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over its config files.
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_agent_host_boxes_1::agent_host::boxes::box_env::BoxEnvResult;
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxLaunchAgent, BoxLaunchInput, BoxMcpBridgeOwner, require_boxes};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::McpBridgeTarget;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpServerSpec, open_code_mcp_spec};
use orq_agent_host_store_1::agent_host::orchestration::version_gate::check_minimum_version;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AgentAdapterId};
use rt::path::{dirname, join, resolve};
use rt::{Env, LocalBoxFuture, Result, fs, json, str16};
use serde_json::{Map, Value, json};
use std::rc::Rc;

/// What a starting box server registered. No `Debug`: `content` holds API keys.
#[derive(Clone)]
pub struct OpenCodeBoxConfig {
    /// What to merge into `OPENCODE_CONFIG_CONTENT`: the API keys and the bridged servers.
    pub content: Map<String, Value>,
    /// [`Self::release`].
    pub release: Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>,
}
impl OpenCodeBoxConfig {
    /// Ends the registrations: the pool calls it when the server is gone.
    pub fn release(&self) -> LocalBoxFuture<'static, ()> {
        (self.release)()
    }
}

/// The pieces a box server of the pool starts with. A clone is another handle on the same launch.
#[derive(Clone)]
pub struct OpenCodeBoxServer {
    pub launch: Rc<BoxLaunch>,
    /// The server's box env (`boxes/box_env.rs`).
    pub env: Env,
    pub env_unset: Vec<String>,
    /// [`Self::config_content`].
    pub config_content: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>>>,
}
impl OpenCodeBoxServer {
    /// Called only when the pool really STARTS a server with these pieces: registers the bridged MCP servers (owned by that server, not by any
    /// one thread, since its threads come and go) and answers what to merge into the config content, plus the release.
    pub fn config_content(&self) -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>> {
        (self.config_content)()
    }
}

/// The part of a `StartSessionInput` a box server needs; a fork, which has no cursor, builds one too.
#[derive(Clone, Debug)]
pub struct OpenCodeBoxStart {
    pub thread_id: String,
    pub home: AccountHome,
    /// HOST path.
    pub cwd: String,
    pub box_: HostThreadBox,
    pub profile: Option<HostThreadProfile>,
    pub resume_cursor: Option<Value>,
}
impl OpenCodeBoxStart {
    /// The required fields; no profile, no cursor.
    pub fn new(thread_id: impl Into<String>, home: AccountHome, cwd: impl Into<String>, box_: HostThreadBox) -> Self {
        Self { thread_id: thread_id.into(), home, cwd: cwd.into(), box_, profile: None, resume_cursor: None }
    }
}

/// [`prepare_open_code_box_server`]'s input.
#[derive(Clone)]
pub struct PrepareOpenCodeBoxServerInput<'a> {
    pub context: &'a AdapterContext,
    pub start: OpenCodeBoxStart,
    /// The project's launcher env (`build_env`), host-shaped.
    pub host_env: Env,
}

/// OpenCode's own dirs, as `xdg-basedir` resolves them.
struct OpenCodeDirs {
    config: String,
    data: String,
}

fn open_code_dirs(env: &Env, home: &str) -> OpenCodeDirs {
    let given = |name: &str| env.get(name).cloned();
    let config_home = given("XDG_CONFIG_HOME").unwrap_or_else(|| join(&[home, ".config"]));
    let data_home = given("XDG_DATA_HOME").unwrap_or_else(|| join(&[home, ".local", "share"]));
    OpenCodeDirs {
        config: given("OPENCODE_CONFIG_DIR").unwrap_or_else(|| join(&[&config_home, "opencode"])),
        data: join(&[&data_home, "opencode"]),
    }
}

/// The object in a JSONC file; `None` when it cannot be read or holds something else.
async fn read_jsonc(path: &str) -> Option<Map<String, Value>> {
    parse_jsonc(&fs::read_file_to_string(path).await.ok()?)
}

fn parse_jsonc(text: &str) -> Option<Map<String, Value>> {
    match jsonc::parse(text, None, jsonc::ParseOptions::default()) {
        Ok(Some(Value::Object(value))) => Some(value),
        _ => None,
    }
}

/// A config file whose `{env:VAR}` and `{file:path}` references are replaced in its text, as OpenCode itself does: a bridged server's
/// definition never reaches it. A file that cannot be read keeps its reference.
async fn read_config(path: &str, env: &Env, home: &str) -> Option<Map<String, Value>> {
    let raw = fs::read_file_to_string(path).await.ok()?;
    let text = rt::re!(r"\{env:([^}]+)\}", "g").replace_with(&raw, |found| env.get(found.str(1)).cloned().unwrap_or_default());
    let (mut out, mut end) = (String::new(), 0);
    for found in rt::re!(r"\{file:([^}]+)\}", "g").match_all(&text) {
        let named = found.str(1);
        let file = match named.strip_prefix("~/") {
            Some(rest) => join(&[home, rest]),
            None => resolve(&[&dirname(path), named]),
        };
        out.push_str(&text[end..found.start()]);
        match fs::read_file_to_string(&file).await {
            Ok(content) => {
                let quoted = json::stringify(&str16::trim(&content));
                out.push_str(&quoted[1..quoted.len() - 1]);
            }
            Err(_) => out.push_str(found.text()),
        }
        end = found.end();
    }
    out.push_str(&text[end..]);
    parse_jsonc(&out)
}

/// The host's `auth.json`. No `Debug`: it holds API keys.
#[derive(Default)]
struct OpenCodeBoxLogins {
    /// By provider: what the box's server is handed.
    api_keys: IndexMap<String, String>,
    /// The providers that refuse a box launch.
    oauth: Vec<String>,
}

/// A missing file is no login at all (the provider env decides).
async fn open_code_box_logins(data_dir: &str) -> OpenCodeBoxLogins {
    let mut logins = OpenCodeBoxLogins::default();
    for (provider, entry) in read_jsonc(&join(&[data_dir, "auth.json"])).await.unwrap_or_default() {
        if !entry.is_object() {
            continue;
        }
        let kind = json::get_str(&entry, &["type"]);
        let key = json::get_str(&entry, &["key"]).filter(|key| !key.is_empty());
        match (kind, key) {
            (Some("api"), Some(key)) => {
                logins.api_keys.insert(provider, key.to_owned());
            }
            (Some("oauth" | "wellknown"), _) => logins.oauth.push(provider),
            _ => {}
        }
    }
    logins
}

fn open_code_session_ref(cursor: Option<&Value>) -> Option<String> {
    json::get_str(cursor?, &["sessionId"]).filter(|id| !id.is_empty()).map(str::to_owned)
}

/// Launch into the box: sync, the box's `opencode` (installed on first use), its version gate, the API-key logins and the MCP bridge. Fails
/// with a `BoxLaunchError` the chat shows, or when the host has no box service.
pub async fn prepare_open_code_box_server(input: PrepareOpenCodeBoxServerInput<'_>) -> Result<OpenCodeBoxServer> {
    let PrepareOpenCodeBoxServerInput { context, start, host_env } = input;
    let home = host_env.get("HOME").unwrap_or(&start.home.path).clone();
    let dirs = open_code_dirs(&host_env, &home);
    let logins = open_code_box_logins(&dirs.data).await;
    if !logins.oauth.is_empty() {
        let (are, them) = if logins.oauth.len() == 1 { ("is", "it") } else { ("are", "them") };
        return Err(BoxLaunchError::new(
            BoxLaunchErrorCode::BoxUnsupported,
            format!(
                "OpenCode in a box works with API-key providers only, and {} {are} signed in with OAuth here. Sign {them} in with an API key (opencode auth login), or run this project's chats on the host.",
                logins.oauth.join(", ")
            ),
        )
        .into());
    }
    let (logger, thread_id) = (context.logger.clone(), start.thread_id.clone());
    let launch = require_boxes(context.boxes.as_ref())?
        .launch(BoxLaunchInput {
            profile: start.profile,
            config_root: Some(dirs.config.clone()),
            resume_session_ref: open_code_session_ref(start.resume_cursor.as_ref()),
            signal: Some(context.signal.clone()),
            on_progress: Some(Rc::new(move |message| {
                logger.info(&format!("opencode: {message}"), Some(json!({ "threadId": thread_id }).into()));
            })),
            ..BoxLaunchInput::new(start.thread_id, BoxLaunchAgent::Opencode, start.box_, start.home, start.cwd)
        })
        .await?;
    let prepared = box_server(launch.clone(), &host_env, &home, &dirs.config, logins.api_keys).await;
    if prepared.is_err() {
        launch.close().await;
    }
    prepared
}

/// The version gate, and what the server starts with, once the box is ready.
async fn box_server(
    launch: Rc<BoxLaunch>,
    host_env: &Env,
    home: &str,
    config_dir: &str,
    api_keys: IndexMap<String, String>,
) -> Result<OpenCodeBoxServer> {
    let BoxEnvResult { env, unset } = launch.env(host_env);
    let version_line = launch.version(&unset).await.unwrap_or_default();
    let version = rt::re!(r"(\d+\.\d+\.\d+[^\s]*)").exec(&version_line).and_then(|found| found.get(1));
    let gate = check_minimum_version(AgentAdapterId::Opencode, version);
    if !gate.ok {
        let message = gate.message.as_deref().unwrap_or("this OpenCode is too old for chat.");
        return Err(launch.version_refused(format!("In the box: {message}")).into());
    }
    // The global config's MCP servers (the project's own `opencode.json` lives in the box and runs there).
    let mut config = read_config(&join(&[config_dir, "opencode.json"]), host_env, home).await;
    if config.is_none() {
        config = read_config(&join(&[config_dir, "opencode.jsonc"]), host_env, home).await;
    }
    let servers = config.as_ref().and_then(|config| config.get("mcp")).and_then(Value::as_object);
    let specs: Rc<[McpServerSpec]> = servers.into_iter().flatten().filter_map(|(name, entry)| open_code_mcp_spec(name, entry)).collect();
    let provider: Map<String, Value> = api_keys.into_iter().map(|(id, key)| (id, json!({ "options": { "apiKey": key } }))).collect();

    let bridging = launch.clone();
    let config_content = Rc::new(move || -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>> {
        Box::pin(box_config(bridging.clone(), specs.clone(), provider.clone()))
    });
    Ok(OpenCodeBoxServer { launch, env, env_unset: unset, config_content })
}

/// [`OpenCodeBoxServer::config_content`].
async fn box_config(launch: Rc<BoxLaunch>, specs: Rc<[McpServerSpec]>, provider: Map<String, Value>) -> Result<OpenCodeBoxConfig> {
    let plan = launch.bridge_mcp_servers(&specs, BoxMcpBridgeOwner::Caller).await?;
    let mut mcp = Map::new();
    for server in &plan.bridged {
        let command: Vec<&String> = [&server.command].into_iter().chain(&server.args).collect();
        let mut local = json!({ "type": "local", "command": command, "enabled": true });
        match &server.target {
            McpBridgeTarget::Stdio(target) => {
                // Merged over the config's entry: its environment's values blanked, never carried into the box.
                local["environment"] = target.env.keys().map(|key| (key.clone(), Value::from(""))).collect::<Map<_, _>>().into();
                mcp.insert(server.name.clone(), local);
            }
            McpBridgeTarget::Http(_) => {
                // A remote entry cannot become a local one under its own name: off, and bridged beside it.
                mcp.insert(server.name.clone(), json!({ "enabled": false }));
                mcp.insert(format!("{}_host", server.name), local);
            }
        }
    }
    let content = [("mcp", mcp), ("provider", provider)].into_iter().filter(|(_, entries)| !entries.is_empty());
    Ok(OpenCodeBoxConfig { content: content.map(|(key, entries)| (key.to_owned(), entries.into())).collect(), release: plan.release })
}

/// Deep-merge `extra` over a JSON config text (`OPENCODE_CONFIG_CONTENT`); objects merge, the rest replaces. A `base` that is not a JSON
/// object counts as an empty one.
pub fn merge_open_code_config_content(base: &str, extra: &Map<String, Value>) -> String {
    let mut merged = match json::parse(base) {
        Ok(Value::Object(base)) => base,
        _ => Map::new(),
    };
    merge(&mut merged, extra);
    json::stringify(&merged)
}

fn merge(into: &mut Map<String, Value>, extra: &Map<String, Value>) {
    for (key, value) in extra {
        match (into.get_mut(key), value) {
            (Some(Value::Object(left)), Value::Object(right)) => merge(left, right),
            _ => {
                into.insert(key.clone(), value.clone());
            }
        }
    }
}
