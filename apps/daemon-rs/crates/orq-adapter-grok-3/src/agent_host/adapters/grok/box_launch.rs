//! Port of apps/daemon/src/agent-host/adapters/grok/box-launch.ts
//!
//! Grok adapter: `grok agent stdio` in a box.
//!
//! - The launch (`boxes/mod.rs`): the System account refused, the account home (or the profile's prepared home) synced, the session's files
//!   pushed for a `session/load`, the box's `grok` resolved or installed.
//! - Login: no credential file, but `orq-agent token grok --account <id>`, run by Grok itself whenever it needs a token (`launch.rs`,
//!   `GROK_AUTH_PROVIDER_COMMAND` and the overlay's `[auth]` table). The overlay is written into the box, beside the host's at the same path.
//! - MCP: Grok loads the servers of its config files (its own `config.toml`, the Claude-compat `.claude.json`/`.mcp.json`), read by `grok
//!   inspect --json` IN the box, their definitions read from those files on the host (the source of truth; the box's are copies) or, for a
//!   project's own file, in the box. Each one that must run here becomes a same-named ACP stdio entry of the bridge, which REPLACES the
//!   config's server (`session_tools.rs`); a "Run in box" one is replaced the same way by its host definition, so its env and header values
//!   (blanked in the box's copy) reach Grok in memory. A bridged server's `bearer_token_file` is read by the bridge at every request, as
//!   Grok does; a "Run in box" one gets the token it holds at the launch.
//! - An Agent Profile chat: the prepared home's `config.toml` denies every plugin Grok discovers but the profile's own, discovered by `grok
//!   inspect --json` IN the box ([`box_grok_plugin_names`]), since the box's Grok loads the box's plugins. The file is rendered on this machine
//!   (the home's source of truth) once the launch is up, then synced into the box again (`BoxLaunch::sync_profile`).
use super::probe::{grok_inspect_exit, grok_inspect_failure, parse_grok_inspect_skills};
use super::profile_launch::GrokPluginInspect;
use indexmap::IndexMap;
use orq_adapter_codex_3::agent_isolation::grok::{GrokDiscoveredPluginNamesOptions, GrokPluginNamesResult, parse_plugin_names};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{
    EnvVariable, HttpHeader, McpServer, McpServerHttp, McpServerSse, McpServerStdio,
};
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::GrokBoxMcpServers;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxLaunchAgent, BoxLaunchInput, BoxMcpBridgeOwner, require_boxes};
use orq_agent_host_orchestration_1::agent_host::boxes::box_tools::{BoxCommandResult, RunInBoxInput, run_in_box};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::read_bearer_token_file;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{
    McpServerSpec, McpServerTransport, claude_mcp_spec, expand_env_references, expand_mcp_spec, toml_mcp_spec,
};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_api_agent_chat_13::api_pkg::agent_chat::Skill;
use orq_api_1::api_pkg::box_protocol::{BoxFsKind, BoxFsStatParams, BoxPathMap, box_methods, box_to_host_path};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxReadFileOptions, BoxRequestOptions};
use rt::path::{is_absolute, join};
use rt::{Env, Error, Result, fs, json, str16};
use serde_json::{Value, json};
use std::rc::Rc;
use toml_patch::TomlValue;

/// What `GrokSession` gets for a box start.
#[derive(Clone)]
pub struct GrokBoxLaunch {
    pub launch: Rc<BoxLaunch>,
    /// Removed from `orq-agent`'s own environment.
    pub env_unset: Vec<String>,
    /// The bridged (and "Run in box") servers and our own server's bridge, for `session/new` / `session/load`.
    pub mcp: GrokBoxMcpServers,
}

/// A Grok cursor's session id (`{schemaVersion, sessionId}`), for the transcript push.
fn grok_session_ref(cursor: Option<&Value>) -> Option<String> {
    json::non_empty(json::get_str(cursor?, &["sessionId"])).map(str::to_owned)
}

/// Prepare the box for `input`'s start (`input.box_` is TS's non-null `box`, given apart). Fails with the box service's `BoxLaunchError`, or
/// when the host has no box service.
pub async fn launch_grok_in_box(
    context: &AdapterContext,
    input: &StartSessionInput,
    box_: HostThreadBox,
    config_root: Option<&str>,
) -> Result<Rc<BoxLaunch>> {
    let (logger, thread_id) = (context.logger.clone(), input.thread_id.clone());
    let launch = BoxLaunchInput {
        profile: input.profile.clone(),
        config_root: config_root.map(str::to_owned),
        resume_session_ref: grok_session_ref(input.resume_cursor.as_ref()),
        signal: Some(context.signal.clone()),
        on_progress: Some(Rc::new(move |message| logger.info(&format!("grok: {message}"), Some(json!({ "threadId": thread_id }).into())))),
        ..BoxLaunchInput::new(input.thread_id.clone(), BoxLaunchAgent::Grok, box_, input.home.clone(), input.cwd.clone())
    };
    require_boxes(context.boxes.as_ref())?.launch(launch).await
}

/// What `grok inspect --json` may print (the host's cap, `agent_isolation/grok.rs`).
const INSPECT_MAX_BYTES: usize = 8 * 1024 * 1024;
const INSPECT_TIMEOUT_MS: i64 = 30_000;
/// A config file `grok inspect` names as a server's source is read from the box up to this size.
const CONFIG_SOURCE_MAX_BYTES: i64 = 1024 * 1024;

/// `grok_discovered_plugin_names` run in the box: the same contract (host paths and a host-built env in, the names or an error text out), with
/// `grok_bin` the box's `grok`, the env and cwd mapped to the box.
pub fn box_grok_plugin_names(launch: &Rc<BoxLaunch>) -> GrokPluginInspect {
    let launch = launch.clone();
    Rc::new(move |options| Box::pin(discover_plugin_names(launch.clone(), options)))
}

fn inspect_args() -> Vec<String> {
    vec!["inspect".to_owned(), "--json".to_owned()]
}

/// Why the box's `grok inspect` gave nothing to read.
fn inspect_failure(result: &BoxCommandResult) -> String {
    let how = match (result.code, result.signal) {
        (None, Some(signal)) => format!("was stopped by {signal}"),
        (code, _) => grok_inspect_exit(code),
    };
    grok_inspect_failure(" in the box", &how, &result.stderr)
}

async fn discover_plugin_names(launch: Rc<BoxLaunch>, options: GrokDiscoveredPluginNamesOptions) -> GrokPluginNamesResult {
    let box_env = launch.env(&options.env);
    let input = RunInBoxInput {
        command: options.grok_bin,
        args: options.args.unwrap_or_else(inspect_args),
        env: box_env.env,
        env_unset: box_env.unset,
        cwd: Some(launch.to_box(&options.cwd)),
        timeout_ms: Some(options.timeout_ms.unwrap_or(INSPECT_TIMEOUT_MS)),
        max_output_bytes: Some(INSPECT_MAX_BYTES + 1),
        label: "grok inspect in the box".to_owned(),
    };
    let result = run_in_box(&launch.connection, input)
        .await
        .map_err(|error| format!("grok inspect in the box did not finish: {}", error.message()))?;
    if result.code != Some(0) {
        return Err(inspect_failure(&result));
    }
    if result.stdout.len() > INSPECT_MAX_BYTES {
        return Err(format!("grok inspect --json printed more than {INSPECT_MAX_BYTES} bytes"));
    }
    parse_plugin_names(&result.stdout)
}

/// The skills `grok inspect` lists in the box, under the box env and cwd given. `Err` with why there are none to read.
pub async fn box_grok_skills(launch: &BoxLaunch, env: Env, cwd: String) -> Result<Vec<Skill>> {
    let input = RunInBoxInput {
        command: launch.bin.clone(),
        args: inspect_args(),
        env,
        cwd: Some(cwd),
        timeout_ms: Some(AGENT_HOST_DEADLINES.probe_ms),
        max_output_bytes: Some(INSPECT_MAX_BYTES),
        label: "grok inspect in the box".to_owned(),
        ..RunInBoxInput::default()
    };
    let result = run_in_box(&launch.connection, input).await?;
    let skills = if result.code == Some(0) { parse_grok_inspect_skills(&result.stdout) } else { None };
    skills.ok_or_else(|| Error::new(inspect_failure(&result)))
}

/// [`read_config_source`]'s answer.
#[derive(Debug, PartialEq)]
pub struct ConfigSource {
    pub text: String,
    /// The host's copy, not the box's.
    pub on_host: bool,
}

/// A config file: the host's copy when it has one (the source of truth), else the box's, up to 1 MiB; `None` when neither can be read.
/// `paths` and `connection` are the `BoxLaunch`'s.
pub async fn read_config_source(paths: &BoxPathMap, connection: &Rc<dyn BoxConnection>, box_path: &str) -> Option<ConfigSource> {
    if let Some(host_path) = box_to_host_path(paths, box_path)
        && let Ok(text) = fs::read_file_to_string(&host_path).await
    {
        return Some(ConfigSource { text, on_host: true });
    }
    // Not on the host: a project's own file, which lives in the box.
    let params = BoxFsStatParams { path: box_path.to_owned(), follow_symlinks: None };
    let info = connection.request(box_methods::FsStat, params, BoxRequestOptions::default()).await.ok()??;
    if info.kind != BoxFsKind::File || info.size > CONFIG_SOURCE_MAX_BYTES {
        return None;
    }
    // Bounded by the stat's size: the box sends no more than that.
    let options = BoxReadFileOptions { length: Some(info.size), ..Default::default() };
    let stream = connection.read_file(box_path, options).await.ok()?;
    let mut chunks = stream.iter();
    let mut bytes: Vec<u8> = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.ok()?;
        if (bytes.len() + chunk.len()) as i64 > CONFIG_SOURCE_MAX_BYTES {
            stream.destroy();
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(ConfigSource { text: String::from_utf8_lossy(&bytes).into_owned(), on_host: false })
}

/// What a TOML value is to a reader of strings, numbers, booleans and lists: a date and a bigint are none of them, so they are left out.
fn plain(value: &TomlValue) -> Option<Value> {
    Some(match value {
        TomlValue::Date(_) | TomlValue::BigInt(_) => return None,
        TomlValue::Array(items) => items.iter().filter_map(plain).collect(),
        TomlValue::Table(table) => Value::Object(table.iter().filter_map(|(key, value)| Some((key.clone(), plain(value)?))).collect()),
        scalar => scalar.to_json().ok()?,
    })
}

/// A server's `[mcp_servers.<name>]` table in a `config.toml`.
fn toml_server(text: &str, name: &str) -> Option<Value> {
    let doc = toml_patch::parse(text).ok()?;
    plain(doc.get("mcp_servers")?.as_table()?.get(name)?)
}

/// The file a server names with `bearer_token_file`, and its token; none (logged) when it holds no usable one.
struct HostBearerToken {
    /// `None` when the config names no absolute path.
    file: Option<String>,
    token: Option<String>,
}

/// The file a host `config.toml` names with `bearer_token_file` (absolute or `~/`, with `${VAR}`) and its token; `None` when the server
/// names none.
async fn host_bearer_token(text: &str, name: &str, env: &Env, logger: &dyn AdapterLogger) -> Option<HostBearerToken> {
    let entry = toml_server(text, name)?;
    let named = expand_env_references(str16::trim(json::get_str(&entry, &["bearer_token_file"])?), env);
    let path = match (named.strip_prefix("~/"), env.get("HOME")) {
        (Some(rest), Some(home)) => join(&[home, rest]),
        _ => named,
    };
    let problem = if is_absolute(&path) {
        match read_bearer_token_file(&path).await {
            Ok(token) => return Some(HostBearerToken { file: Some(path), token: Some(token) }),
            Err(problem) => problem,
        }
    } else {
        "the path is not absolute and does not start with ~/".to_owned()
    };
    let message = format!("grok: MCP server \"{name}\" gets no token from its bearer_token_file");
    logger.warn(&message, Some(json!({ "path": &path, "problem": problem }).into()));
    Some(HostBearerToken { file: Some(path).filter(|path| is_absolute(path)), token: None })
}

/// `spec` with its `bearer_token_file` and that file's token, which replaces any other `Authorization`.
fn with_bearer_token(mut spec: McpServerSpec, bearer: Option<&HostBearerToken>) -> McpServerSpec {
    if let Some(bearer) = bearer
        && spec.transport != McpServerTransport::Stdio
    {
        let headers = spec.headers.get_or_insert_default();
        headers.retain(|header, _| !header.eq_ignore_ascii_case("authorization"));
        headers.extend(bearer.token.iter().map(|token| ("Authorization".to_owned(), format!("Bearer {token}"))));
        spec.bearer_token_file = bearer.file.clone();
    }
    spec
}

/// One server's definition out of the file `grok inspect` named as its source, its variable references expanded from `env`.
fn definition_in(text: &str, path: &str, name: &str, cwd: &str, env: &Env) -> Option<McpServerSpec> {
    let spec = if path.ends_with(".toml") {
        toml_mcp_spec(name, &toml_server(text, name)?, env)
    } else {
        let doc = json::parse(text).ok()?;
        let server = json::get(&doc, &["mcpServers", name]).or_else(|| json::get(&doc, &["projects", cwd, "mcpServers", name]))?;
        claude_mcp_spec(name, server)
    };
    Some(expand_mcp_spec(spec?, env))
}

/// [`grok_box_mcp_servers`]' input.
#[derive(Clone)]
pub struct GrokBoxMcpServersInput {
    pub launch: Rc<BoxLaunch>,
    /// The box env.
    pub env: Env,
    /// The env a host launch would get: a server that runs on the host is resolved from it.
    pub host_env: Env,
    pub env_unset: Vec<String>,
    /// Host cwd.
    pub cwd: String,
    pub logger: Rc<dyn AdapterLogger>,
}

/// The servers Grok would load in the box, planned and registered for the bridge, and each "Run in box" one given again with its host
/// definition. A failing inspect leaves every server as the box's config has it (logged): the session still starts. `Err` when the bridge
/// cannot be registered.
pub async fn grok_box_mcp_servers(input: GrokBoxMcpServersInput) -> Result<Vec<McpServer>> {
    let launch = &input.launch;
    let command = RunInBoxInput {
        command: launch.bin.clone(),
        args: inspect_args(),
        env: input.env.clone(),
        env_unset: input.env_unset,
        cwd: Some(launch.to_box(&input.cwd)),
        timeout_ms: Some(30_000),
        max_output_bytes: Some(8 * 1024 * 1024),
        label: "grok inspect in the box".to_owned(),
    };
    let listed = match run_in_box(&launch.connection, command).await {
        Ok(result) if result.code == Some(0) => json::parse(&result.stdout),
        Ok(result) => Err(Error::new(inspect_failure(&result))),
        Err(error) => Err(error),
    };
    let listed = match listed {
        Ok(listed) => listed,
        Err(error) => {
            input.logger.warn("grok: could not list the box's MCP servers; they run in the box as configured there", Some((&error).into()));
            return Ok(Vec::new());
        }
    };
    let mut specs = Vec::new();
    let mut in_box_specs: IndexMap<String, McpServerSpec> = IndexMap::new();
    let mut files: IndexMap<&str, Option<ConfigSource>> = IndexMap::new();
    for entry in json::get_array(&listed, &["mcpServers"]).into_iter().flatten() {
        let Some(name) = json::get_str(entry, &["name"]) else { continue };
        // A plugin's servers live with the plugin (synced into the box); they run there.
        if json::get_str(entry, &["source", "type"]) == Some("plugin") {
            continue;
        }
        let Some(path) = json::get_str(entry, &["source", "path"]) else { continue };
        if !files.contains_key(path) {
            files.insert(path, read_config_source(launch.paths(), &launch.connection, path).await);
        }
        let Some(Some(file)) = files.get(path) else { continue };
        let Some(in_box) = definition_in(&file.text, path, name, &input.cwd, &input.env) else { continue };
        // Only the host's own config names a file of the host's.
        let bearer = if file.on_host && path.ends_with(".toml") {
            host_bearer_token(&file.text, name, &input.host_env, &*input.logger).await
        } else {
            None
        };
        in_box_specs.insert(name.to_owned(), with_bearer_token(in_box.clone(), bearer.as_ref()));
        // A box file never names a variable the box env leaves out (the host's credentials).
        let spec = if file.on_host { definition_in(&file.text, path, name, &input.cwd, &input.host_env) } else { Some(in_box) };
        specs.extend(spec.map(|spec| with_bearer_token(spec, bearer.as_ref())));
    }
    let plan = launch.bridge_mcp_servers(&specs, BoxMcpBridgeOwner::Launch).await?;
    let bridged = plan.bridged.iter().map(|server| {
        let (name, command, args) = (server.name.clone(), server.command.clone(), server.args.clone());
        McpServer::Stdio(McpServerStdio { name, command, args, ..Default::default() })
    });
    let in_box = plan.in_box.iter().map(|server| in_box_acp_server(in_box_specs.get(&server.name).unwrap_or(server).clone()));
    Ok(bridged.chain(in_box).collect())
}

/// A "Run in box" server as a same-named ACP entry that replaces the config's: the box's copy of the file has its env and header values blanked,
/// so the host's definition (with them) rides the `session/new` / `session/load` request into Grok's memory, never a file in the box.
fn in_box_acp_server(server: McpServerSpec) -> McpServer {
    let headers = |headers: Option<IndexMap<String, String>>| -> Vec<HttpHeader> {
        headers.unwrap_or_default().into_iter().map(|(name, value)| HttpHeader { name, value, meta: None }).collect()
    };
    let (name, url) = (server.name, server.url.unwrap_or_default());
    match server.transport {
        McpServerTransport::Stdio => McpServer::Stdio(McpServerStdio {
            name,
            command: server.command.unwrap_or_default(),
            args: server.args.unwrap_or_default(),
            env: server.env.unwrap_or_default().into_iter().map(|(name, value)| EnvVariable { name, value, meta: None }).collect(),
            meta: None,
        }),
        McpServerTransport::Http => McpServer::Http(McpServerHttp { name, url, headers: headers(server.headers), meta: None }),
        McpServerTransport::Sse => McpServer::Sse(McpServerSse { name, url, headers: headers(server.headers), meta: None }),
    }
}

#[cfg(test)]
#[path = "box_launch_test.rs"]
mod box_launch_test;
