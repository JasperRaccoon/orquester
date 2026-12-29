//! Port of apps/daemon/src/agent-host/adapters/opencode/box-launch.ts
//!
//! OpenCode adapter: `opencode serve` in a box.
//!
//! - The server runs in the box (`server.rs`, a box entry of the pool): its port is a free one there, its HTTP is forwarded to a loopback
//!   port here (`BoxConnection::forward_to_host`), and every client, the health check included, talks to the forwarded port.
//! - Logins: OpenCode in a box works with API-key providers only. The host's `auth.json` never goes to the box; each API key in it rides the
//!   server's `OPENCODE_CONFIG_CONTENT` (process env) as `provider.<id>.options.apiKey`. A provider signed in with OAuth refuses the launch
//!   with a clear message: its refresh token must never leave the host.
//! - MCP: the servers of the config files this server loads (the global dir, `OPENCODE_CONFIG`, `~/.opencode` and `OPENCODE_CONFIG_DIR`, a
//!   profile server's own ones) that must run here are bridged through the same `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over its
//!   config files. So do the "Run in box" ones, and what the files that stay on the host configure.
//! - Of the `OPENCODE_CONFIG` file and `~/.opencode` only the MCP servers reach the box: config sync keeps host paths, and the box's OpenCode
//!   reads `~/.opencode` from the box's own home. Their agents, commands and plugins stay on the host.
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_isolation::{OPENCODE_HOME_CONFIG_FILES, OPENCODE_TEST_HOME_ENV};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_agent_host_boxes_1::agent_host::boxes::box_env::BoxEnvResult;
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxLaunchAgent, BoxLaunchInput, BoxMcpBridgeOwner, require_boxes};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::McpBridgeTarget;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::open_code_mcp_spec;
use orq_agent_host_store_1::agent_host::orchestration::version_gate::check_minimum_version;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AgentAdapterId};
use rt::path::{dirname, is_absolute, join, resolve};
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

/// The env changes of a keyed server (`OpenCodeServerPoolSpec`), host-shaped; none for the global one.
#[derive(Clone, Debug, Default)]
pub struct OpenCodeBoxServerSpec {
    pub env: IndexMap<String, String>,
    pub unset_env: Vec<String>,
}

/// The pieces a box server of the pool starts with. A clone is another handle on the same launch.
#[derive(Clone)]
pub struct OpenCodeBoxServer {
    pub launch: Rc<BoxLaunch>,
    /// The server's box env (`boxes/box_env.rs`).
    pub env: Env,
    pub env_unset: Vec<String>,
    /// [`Self::config_content`].
    pub config_content: Rc<dyn Fn(OpenCodeBoxServerSpec) -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>>>,
}
impl OpenCodeBoxServer {
    /// Called only when the pool really STARTS a server with these pieces: registers the bridged MCP servers (owned by that server, not by any
    /// one thread, since its threads come and go) and answers what to merge into the config content, plus the release. `spec`: what the
    /// server's pool key changes in its env, and so in the config it loads.
    pub fn config_content(&self, spec: OpenCodeBoxServerSpec) -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>> {
        (self.config_content)(spec)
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

/// OpenCode's own dirs, as `xdg-basedir` resolves them (an empty value counts as unset).
struct OpenCodeDirs {
    config: String,
    /// `OPENCODE_CONFIG_DIR`, loaded on top of `config`; a relative one is the box project's own and runs there.
    extra_config: Option<String>,
    data: String,
}

fn open_code_dirs(env: &Env, home: &str) -> OpenCodeDirs {
    let given = |name: &str| env.get(name).filter(|value| !value.is_empty()).cloned();
    let config_home = given("XDG_CONFIG_HOME").unwrap_or_else(|| join(&[home, ".config"]));
    let data_home = given("XDG_DATA_HOME").unwrap_or_else(|| join(&[home, ".local", "share"]));
    OpenCodeDirs {
        config: join(&[&config_home, "opencode"]),
        extra_config: given("OPENCODE_CONFIG_DIR").filter(|dir| is_absolute(dir)),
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
/// definition never reaches it. A file that cannot be read keeps its reference. `env` holds the variables they name.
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

/// An `mcp` entry with `disabled` spelled as `enabled`, so a later file's switch wins over an earlier one's in either spelling.
fn with_enabled_spelling(entry: &mut Value) {
    let Some(entry) = entry.as_object_mut().filter(|entry| !entry.contains_key("enabled")) else { return };
    if let Some(disabled) = entry.get("disabled").and_then(Value::as_bool) {
        entry.shift_remove("disabled");
        entry.insert("enabled".to_owned(), (!disabled).into());
    }
}

/// The `mcp` entries of the config a server started with `env` loads, deep-merged in OpenCode's order (1.19.5): the files of the global dir,
/// `OPENCODE_CONFIG`, `~/.opencode`, then `OPENCODE_CONFIG_DIR`. The project's own `opencode.json` lives in the box and runs there, as a
/// relative `OPENCODE_CONFIG` does. `references`: the variables `{env:VAR}` reads. Also answers the names that a file which never reaches the
/// box configures.
async fn configured_mcp_entries(env: &Env, home: &str, references: &Env) -> (Map<String, Value>, IndexSet<String>) {
    let dirs = open_code_dirs(env, home);
    let opencode_home = env.get(OPENCODE_TEST_HOME_ENV).filter(|home| !home.is_empty()).map_or(home, String::as_str);
    let home_dir = join(&[opencode_home, ".opencode"]);
    let mut host_files: Vec<String> = env.get("OPENCODE_CONFIG").filter(|file| is_absolute(file)).cloned().into_iter().collect();
    host_files.extend(OPENCODE_HOME_CONFIG_FILES.iter().map(|name| join(&[&home_dir, name])));
    let mut files: Vec<String> = ["config.json", "opencode.json", "opencode.jsonc"].iter().map(|name| join(&[&dirs.config, name])).collect();
    files.extend(host_files.iter().cloned());
    if let Some(dir) = &dirs.extra_config {
        files.extend(OPENCODE_HOME_CONFIG_FILES.iter().map(|name| join(&[dir, name])));
    }
    let (mut entries, mut host_only) = (Map::new(), IndexSet::new());
    for file in files {
        let config = read_config(&file, references, home).await;
        let Some(Value::Object(mut mcp)) = config.and_then(|mut config| config.shift_remove("mcp")) else { continue };
        if host_files.contains(&file) {
            host_only.extend(mcp.keys().cloned());
        }
        mcp.values_mut().for_each(with_enabled_spelling);
        merge(&mut entries, &mcp);
    }
    (entries, host_only)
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
            // A profile's server loads its prepared dir in place of the launcher's extra one.
            extra_config_roots: dirs.extra_config.filter(|_| start.profile.is_none()).into_iter().collect(),
            profile: start.profile,
            config_root: Some(dirs.config),
            resume_session_ref: open_code_session_ref(start.resume_cursor.as_ref()),
            signal: Some(context.signal.clone()),
            on_progress: Some(Rc::new(move |message| {
                logger.info(&format!("opencode: {message}"), Some(json!({ "threadId": thread_id }).into()));
            })),
            ..BoxLaunchInput::new(start.thread_id, BoxLaunchAgent::Opencode, start.box_, start.home, start.cwd)
        })
        .await?;
    let prepared = box_server(launch.clone(), host_env, home, logins.api_keys).await;
    if prepared.is_err() {
        launch.close().await;
    }
    prepared
}

/// The version gate, and what the server starts with, once the box is ready.
async fn box_server(launch: Rc<BoxLaunch>, host_env: Env, home: String, api_keys: IndexMap<String, String>) -> Result<OpenCodeBoxServer> {
    let BoxEnvResult { env, unset } = launch.env(&host_env);
    let version_line = launch.version(&unset).await.unwrap_or_default();
    let version = rt::re!(r"(\d+\.\d+\.\d+[^\s]*)").exec(&version_line).and_then(|found| found.get(1));
    let gate = check_minimum_version(AgentAdapterId::Opencode, version);
    if !gate.ok {
        let message = gate.message.as_deref().unwrap_or("this OpenCode is too old for chat.");
        return Err(launch.version_refused(format!("In the box: {message}")).into());
    }
    let provider: Map<String, Value> = api_keys.into_iter().map(|(id, key)| (id, json!({ "options": { "apiKey": key } }))).collect();

    let bridging = launch.clone();
    let config_content = Rc::new(move |spec: OpenCodeBoxServerSpec| -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>> {
        let mut server_env = host_env.clone();
        for name in &spec.unset_env {
            server_env.shift_remove(name);
        }
        server_env.extend(spec.env);
        Box::pin(box_config(bridging.clone(), server_env, home.clone(), provider.clone()))
    });
    Ok(OpenCodeBoxServer { launch, env, env_unset: unset, config_content })
}

/// [`OpenCodeBoxServer::config_content`].
async fn box_config(launch: Rc<BoxLaunch>, server_env: Env, home: String, provider: Map<String, Value>) -> Result<OpenCodeBoxConfig> {
    let (entries, _) = configured_mcp_entries(&server_env, &home, &server_env).await;
    let specs: Vec<_> = entries.iter().filter_map(|(name, entry)| open_code_mcp_spec(name, entry)).collect();
    let plan = launch.bridge_mcp_servers(&specs, BoxMcpBridgeOwner::Caller).await?;
    let mut mcp = Map::new();
    // A "Run in box" server's values are blanked in the box's files, and what a host-only file says is in none of them. The rest stays with
    // those files: the box project's own config wins over them. References name the box's variables: never a credential the box env leaves out.
    let (entries, host_only) = configured_mcp_entries(&server_env, &home, &launch.env(&server_env).env).await;
    for server in plan.in_box.iter().chain(plan.direct.iter().filter(|server| host_only.contains(&server.name))) {
        mcp.extend(entries.get(&server.name).map(|entry| (server.name.clone(), entry.clone())));
    }
    for name in host_only {
        if entries.get(&name).and_then(|entry| entry.get("enabled")) == Some(&Value::Bool(false)) {
            mcp.insert(name, json!({ "enabled": false }));
        }
    }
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
