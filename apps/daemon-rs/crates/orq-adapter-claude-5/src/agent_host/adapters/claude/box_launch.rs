//! Port of apps/daemon/src/agent-host/adapters/claude/box-launch.ts
//!
//! Claude adapter: a session whose CLI runs in a box.
//!
//! The SDK still runs here and still builds the command line; its `spawn_claude_code_process` hook starts that command in the box
//! (`boxes/claude_process.rs`). What differs from a host launch is decided here, once per start:
//!
//! - the box's `claude` (resolved, or installed, in the box), the box cwd and the box env (`boxes/box_env.rs`: no `ANTHROPIC_*`, no
//!   `CLAUDE_CODE_OAUTH_TOKEN`, which switches the default model to Sonnet);
//! - its login: a brokered ACCESS token in a refresh-token-free `<box config dir>/.credentials.json` (0600, atomic), which the running CLI
//!   re-reads on its next request, so it is rewritten with a fresh grant whenever the token has under 30 minutes left: before and after a
//!   turn, and by a timer mid-turn (`token_policy.rs`), with no restart; at once whenever the account's login on this machine
//!   is renewed, which revokes the token the box holds; and when the API refuses it ([`is_box_login_refusal`]);
//! - the MCP servers of the account's own config (user and local scope of its `.claude.json`) and a profile's `--mcp-config`, rewritten so every
//!   server that must run here is reached through `orq-agent mcp-bridge` under the same name (dynamic `mcpServers` replace a same-named server of
//!   another scope); a "Run in box" server keeps running in the box, its env and header secrets moved into the CLI's process env (`${VAR}` in the
//!   file, the value in env);
//! - attachments are copied into the box at their own (mapped) path when a turn names them (`BoxLaunch::adapter_context`).
//!
//! Host-side readers (history, the goal transcript, forks) keep reading the host's account home, which the transcript mirror keeps current after
//! every turn.
use indexmap::IndexMap;
use claude_sdk::SdkPluginConfig;
use orq_adapter_claude_2::agent_host::adapters::claude::models::{claude_version_gate_message, meets_minimum_claude_version, parse_claude_version};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{ClaudeProfileLaunch, ClaudeProfileLaunchContents, ClaudeProfileLaunchFiles};
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::{claude_config_dir, claude_json_path};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxLaunchAgent, BoxLaunchInput, BoxMcpBridgeOwner, require_boxes};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchError, BoxLaunchErrorCode};
use orq_agent_host_orchestration_1::agent_host::boxes::launch_info::join_box_path;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{
    McpBridgePlan, McpServerSpec, claude_mcp_spec, expand_env_references, expand_mcp_spec,
};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_agent_isolation_1::agent_isolation::claude_names::{ClaudeNamesFs, Doc};
use orq_agent_host_support_1::agent_host::support::tail_file::{TailChunk, TailReadOptions, TailSource};
use orq_api_1::api_pkg::box_protocol::{BoxFsKind, BoxFsMkdirParams, BoxFsRmParams, BoxFsStatParams, box_methods};
use orq_api_1::api_pkg::boxes::BoxOs;
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxReadFileOptions, BoxRequestOptions, BoxWriteFileOptions};
use orq_boxes_github_1::boxes::broker::credentials::{OwnBoxFile, claude_box_credentials, is_own_box_login, read_own_box_file};
use orq_boxes_remote_1::boxes::remote::fs::errors::{errno_of, fs_error, link_down_error};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{BoxProjectFs, collect_into};
use rt::abort::{AbortController, AbortSignal};
use rt::time::timeout;
use rt::{Env, LocalBoxFuture, Result, fs, json};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// A link that drops in silence counts as connected until its keepalive notices: a tail asks again rather than wait for that. Below
/// the deadline of the session's own tail reads, which ends a tail.
const BOX_TAIL_ANSWER_TIMEOUT_MS: i64 = 3_000;

/// The files a box's CLI writes in its box: a background shell's output, a workflow agent's transcript.
pub struct BoxTailSource {
    connection: Rc<dyn BoxConnection>,
}
impl BoxTailSource {
    pub fn new(connection: Rc<dyn BoxConnection>) -> Self {
        BoxTailSource { connection }
    }
}
impl TailSource for BoxTailSource {
    /// `path` is a BOX path.
    fn read(&self, path: &str, options: TailReadOptions) -> LocalBoxFuture<'static, Result<Option<TailChunk>>> {
        let (connection, path) = (self.connection.clone(), path.to_owned());
        Box::pin(async move {
            if !connection.connected() {
                return Ok(None);
            }
            let late = AbortController::new();
            let (mut start, mut arrived) = (0, Vec::new());
            let reading = read_box_chunk(&*connection, path, options, late.signal(), &mut start, &mut arrived);
            let Some(read) = timeout(BOX_TAIL_ANSWER_TIMEOUT_MS, reading).await else {
                late.abort();
                // What a slow link brought is the file's all the same: the next read goes on after it.
                return Ok((!arrived.is_empty()).then(|| TailChunk { start, bytes: arrived.into() }));
            };
            match read {
                Err(error)
                    if !connection.connected()
                        || errno_of(&error) == Some("TIMEOUT")
                        || link_down_error(&error, connection.box_id()).is_some() =>
                {
                    Ok(None)
                }
                read => read.map(|()| Some(TailChunk { start, bytes: arrived.into() })),
            }
        })
    }
}

/// Fills in what [`TailChunk`] holds: `start` once the file's size is known, `arrived` as its bytes come.
async fn read_box_chunk(
    connection: &dyn BoxConnection,
    path: String,
    options: TailReadOptions,
    signal: AbortSignal,
    start: &mut i64,
    arrived: &mut Vec<u8>,
) -> Result<()> {
    let params = BoxFsStatParams { path: path.clone(), follow_symlinks: Some(options.follow_link) };
    let within = BoxRequestOptions { timeout_ms: Some(BOX_TAIL_ANSWER_TIMEOUT_MS), ..Default::default() };
    let Some(found) = connection.request(box_methods::FsStat, params, within).await? else {
        return Err(fs_error("ENOENT", &format!("no such file or directory in the box, '{path}'")));
    };
    if found.kind != BoxFsKind::File {
        return Err(fs_error("EINVAL", &format!("not a file in the box, '{path}'")));
    }
    *start = if found.size < options.offset { 0 } else { options.offset };
    let length = (found.size - *start).min(options.limit);
    if length <= 0 {
        return Ok(());
    }
    let range = BoxReadFileOptions { offset: Some(*start), length: Some(length), signal: Some(signal) };
    collect_into(arrived, connection.read_file(&path, range).await?, length).await
}

/// Everything a box start hands `ClaudeSession`. Holds SECRETS (`env`, `profile_launch`): no `Debug`.
#[derive(Clone)]
pub struct ClaudeBoxSession {
    pub launch: Rc<BoxLaunch>,
    /// The BOX cwd the SDK starts the CLI in.
    pub cwd: String,
    /// The box's `claude`.
    pub executable_path: String,
    /// The box env, the brokered token in it. Never logged.
    pub env: Env,
    /// Removed from `orq-agent`'s own environment.
    pub env_unset: Vec<String>,
    /// Bridged servers that replace the account's own same-named ones (SDK `mcpServers`).
    pub mcp_servers: IndexMap<String, Doc>,
    /// The profile's launch with its servers rewritten for the box; absent for a Global chat.
    pub profile_launch: Option<ClaudeProfileLaunch>,
}

/// What [`account_mcp_servers`] reads.
#[derive(Default)]
struct AccountMcpServers {
    specs: Vec<McpServerSpec>,
    /// Each server's definition as the file has it, secrets included.
    defs: IndexMap<String, Doc>,
}

/// The account's user- and local-scope servers (`.claude.json`), the host copy being the source of truth: each one's spec, and its definition
/// as the file has it (secrets included: the box's copy has them blanked).
async fn account_mcp_servers(claude_json: &str, cwd: &str) -> AccountMcpServers {
    let text = fs::read_file_to_string(claude_json).await.ok();
    let Some(Value::Object(doc)) = text.and_then(|text| json::parse(&text).ok()) else { return AccountMcpServers::default() };
    let mut by_name: IndexMap<String, McpServerSpec> = IndexMap::new();
    let mut defs: IndexMap<String, Doc> = IndexMap::new();
    let project = doc.get("projects").and_then(|projects| projects.as_object()?.get(cwd));
    // Local scope wins over user scope, as in the CLI.
    for servers in [doc.get("mcpServers"), project.and_then(|project| project.as_object()?.get("mcpServers"))] {
        for (name, def) in servers.and_then(Value::as_object).into_iter().flatten() {
            let (Some(spec), Some(def)) = (claude_mcp_spec(name, def), def.as_object()) else { continue };
            by_name.insert(name.clone(), spec);
            defs.insert(name.clone(), def.clone());
        }
    }
    AccountMcpServers { specs: by_name.into_values().collect(), defs: js_ordered(defs) }
}

/// A CLI frame saying the API refused the box's login (`BoxLaunch::renew_rejected_login`): an `api_retry` after a 401, one per attempt (CLI
/// 2.1.307 re-reads its login file after a 401 and retries with a token it finds changed there), or the assistant error that ends the request.
pub fn is_box_login_refusal(message: &Value) -> bool {
    let field = |key: &str| json::get_str(message, &[key]);
    let refused = field("error") == Some("authentication_failed");
    if field("type") == Some("system") && field("subtype") == Some("api_retry") {
        return json::get_num(message, &["error_status"]) == Some(401.0) || refused;
    }
    field("type") == Some("assistant") && refused
}

/// A "Run in box" server's secrets out of the file and into the CLI's env: each env value and header becomes `${ORQ_MCP_<n>_<KEY>}`, which the
/// CLI expands when it loads `--mcp-config`. Names that differ only in case or punctuation get a numbered variable each.
fn in_box_entry(def: &Doc, index: usize, cli_env: &mut Env) -> Doc {
    let mut entry = def.clone();
    for (section, kind) in [("env", "E"), ("headers", "H")] {
        let Some(values) = def.get(section).and_then(Value::as_object) else { continue };
        let mut moved = Doc::new();
        for (key, value) in values {
            let Some(value) = value.as_str() else { continue };
            let base = format!("ORQ_MCP_{index}_{kind}_{}", rt::re!(r"[^A-Za-z0-9]", "g").replace(key, "_").to_uppercase());
            let mut variable = base.clone();
            for n in 2.. {
                if !cli_env.contains_key(&variable) {
                    break;
                }
                variable = format!("{base}_{n}");
            }
            moved.insert(key.clone(), format!("${{{variable}}}").into());
            // The CLI expands the reference written above once: one inside the value is expanded here.
            let value = expand_env_references(value, cli_env);
            cli_env.insert(variable, value);
        }
        entry.insert(section.to_owned(), Value::Object(moved));
    }
    entry
}

/// `servers` in the order a JS object gives them: integer-like names first.
fn js_ordered(servers: IndexMap<String, Doc>) -> IndexMap<String, Doc> {
    let mut object: Doc = servers.into_iter().map(|(name, def)| (name, Value::Object(def))).collect();
    json::order_keys(&mut object);
    let entry = |(name, def)| match def {
        Value::Object(def) => Some((name, def)),
        _ => None,
    };
    object.into_iter().filter_map(entry).collect()
}

/// Rewrite one `mcpServers` map with `plan` (bridged replaced, in-box secrets moved, direct kept).
fn rewrite_servers(servers: &IndexMap<String, Doc>, plan: &McpBridgePlan, cli_env: &mut Env) -> IndexMap<String, Doc> {
    let bridged: HashMap<&str, _> = plan.bridged.iter().map(|server| (server.name.as_str(), server)).collect();
    let in_box: HashSet<&str> = plan.in_box.iter().map(|server| server.name.as_str()).collect();
    let mut index = 0;
    let mut rewrite = |name: &str, def: &Doc| {
        if let Some(bridge) = bridged.get(name) {
            return Doc::from_iter([
                ("type".to_owned(), json!("stdio")),
                ("command".to_owned(), json!(bridge.command)),
                ("args".to_owned(), json!(bridge.args)),
            ]);
        }
        if !in_box.contains(name) {
            return def.clone();
        }
        index += 1;
        in_box_entry(def, index - 1, cli_env)
    };
    servers.iter().map(|(name, def)| (name.clone(), rewrite(name, def))).collect()
}

/// A profile's launch files at their box paths (the host paths, mapped).
pub fn box_profile_files(files: &ClaudeProfileLaunchFiles, launch: &BoxLaunch) -> ClaudeProfileLaunchFiles {
    ClaudeProfileLaunchFiles { dir: launch.to_box(&files.dir), settings: launch.to_box(&files.settings), mcp_config: launch.to_box(&files.mcp_config) }
}

/// Write a profile chat's launch files into the box (0600, under a fresh 0700 directory); `files` are the HOST paths. After the rewrite they
/// hold no MCP secret of a host-run server; a "Run in box" server's secrets are `${VAR}` references whose values ride the CLI's env.
pub async fn write_box_profile_files(launch: &BoxLaunch, files: &ClaudeProfileLaunchFiles, contents: &ClaudeProfileLaunchContents) -> Result<()> {
    let dir = box_profile_files(files, launch).dir;
    let rm = BoxFsRmParams { path: dir.clone(), recursive: Some(true), force: Some(true) };
    launch.connection.request(box_methods::FsRm, rm, BoxRequestOptions::default()).await?;
    let mkdir = BoxFsMkdirParams { path: dir, recursive: Some(true), mode: Some(0o700) };
    launch.connection.request(box_methods::FsMkdir, mkdir, BoxRequestOptions::default()).await?;
    let text = |doc: &Doc| format!("{}\n", json::stringify_pretty(doc, 2));
    launch.write_file(&files.settings, text(&contents.settings).into(), None).await?;
    if let Some(mcp_config) = &contents.mcp_config {
        launch.write_file(&files.mcp_config, text(mcp_config).into(), None).await?;
    }
    Ok(())
}

/// Remove them from the box (`files` are the HOST paths); never fails (a box that is gone took them with it).
pub async fn remove_box_profile_files(launch: &BoxLaunch, files: &ClaudeProfileLaunchFiles) {
    let rm = BoxFsRmParams { path: launch.to_box(&files.dir), recursive: Some(true), force: Some(true) };
    let _ = launch.connection.request(box_methods::FsRm, rm, BoxRequestOptions::default()).await;
}

/// A machine paired on this very host maps to this host's own account home, and a real login there holds the only copy of its refresh token.
/// Read before every write, rewrites included.
async fn refuse_real_login(launch: &BoxLaunch, credentials_path: &str) -> Result<()> {
    let ours = match read_own_box_file(&*launch.connection, credentials_path).await? {
        OwnBoxFile::Absent => true,
        OwnBoxFile::NotOurs => false,
        OwnBoxFile::Text(found) => is_own_box_login(&found, launch.host_login().await?.as_deref()),
    };
    if ours {
        return Ok(());
    }
    let message = format!(
        "{credentials_path} on this machine is a real login, so this chat will not overwrite it. It may be this account's own home on a machine paired on this host; run the chat there without a box, or on another machine."
    );
    Err(BoxLaunchError::new(BoxLaunchErrorCode::BoxLoginInUse, message).into())
}

/// Where a box thread's profile launch reads the project: [`LoadBoxProfileLaunch`]'s argument, and what goes in `ClaudeProfileLaunchWhere`'s
/// `project_fs` and `home`.
#[derive(Clone)]
pub struct ClaudeBoxProject {
    /// The project's files, read in the box (host paths mapped).
    pub project_fs: Rc<dyn ClaudeNamesFs>,
    /// The box's home, where the project walk stops.
    pub home: String,
}

/// The thread's profile launch (`load_claude_profile_launch`), or `None` for a Global thread.
pub type LoadBoxProfileLaunch = Rc<dyn Fn(ClaudeBoxProject) -> LocalBoxFuture<'static, Result<Option<ClaudeProfileLaunch>>>>;

/// [`prepare_claude_box_session`]'s argument.
#[derive(Clone)]
pub struct PrepareClaudeBoxSessionInput {
    pub context: AdapterContext,
    pub start: StartSessionInput,
    /// TS's non-null `start.box`, given apart: `start.box_` is not read.
    pub box_: HostThreadBox,
    pub host_env: Env,
    pub resume_session_id: Option<String>,
    /// Called once the launch is up, with the project's files read in the box.
    pub load_profile_launch: LoadBoxProfileLaunch,
}

/// Prepare a box start: launch (sync, CLI, version gate), token, env, MCP rewrite. Fails with a `BoxLaunchError` the chat shows; whatever was
/// registered is released on a failure.
pub async fn prepare_claude_box_session(input: PrepareClaudeBoxSessionInput) -> Result<ClaudeBoxSession> {
    let (context, start) = (&input.context, &input.start);
    let (logger, thread_id) = (context.logger.clone(), start.thread_id.clone());
    let launch_input = BoxLaunchInput {
        profile: start.profile.clone(),
        config_root: Some(claude_config_dir(&input.host_env)),
        resume_session_ref: input.resume_session_id.clone(),
        signal: Some(context.signal.clone()),
        on_progress: Some(Rc::new(move |message| logger.info(&format!("claude: {message}"), Some(json!({ "threadId": thread_id }).into())))),
        ..BoxLaunchInput::new(start.thread_id.clone(), BoxLaunchAgent::Claude, input.box_.clone(), start.home.clone(), start.cwd.clone())
    };
    let launch = require_boxes(context.boxes.as_ref())?.launch(launch_input).await?;
    let prepared = prepare_launched(&input, &launch).await;
    if prepared.is_err() {
        launch.close().await;
    }
    prepared
}

/// The rest of [`prepare_claude_box_session`], whose failures close `launch`.
async fn prepare_launched(input: &PrepareClaudeBoxSessionInput, launch: &Rc<BoxLaunch>) -> Result<ClaudeBoxSession> {
    let (context, start) = (&input.context, &input.start);
    let box_env = launch.env(&input.host_env);
    let (mut env, env_unset) = (box_env.env, box_env.unset);
    // A rented box is a throwaway sandbox, and orq-agent runs as root on most VMs: Claude refuses `--dangerously-skip-permissions` (Full
    // access) as root unless `IS_SANDBOX=1` says so.
    if launch.sys().is_root && launch.sys().os != BoxOs::Win32 {
        env.insert("IS_SANDBOX".to_owned(), "1".to_owned());
    }
    // The version gate runs against the BOX's CLI: never started and told to fail later.
    let version = parse_claude_version(&launch.version(&env_unset).await.unwrap_or_default());
    if !meets_minimum_claude_version(version.as_deref()) {
        let message = format!("In the box: {}", claude_version_gate_message(version.as_deref()));
        return Err(launch.version_refused(message).into());
    }
    // The login: a refresh-token-free `.credentials.json` in the box's config dir (`CLAUDE_CODE_OAUTH_TOKEN` would silently
    // switch the default model to Sonnet). The running CLI re-reads the file, so it is rewritten whenever the token runs short.
    let Some(config_dir) = env.get("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) else {
        let message = "This chat's Claude account has no config directory, so it cannot run in a box.";
        return Err(BoxLaunchError::new(BoxLaunchErrorCode::BoxSystemAccount, message).into());
    };
    let credentials_path = join_box_path(launch.sys().os, config_dir, &[".credentials.json"]);
    refuse_real_login(launch, &credentials_path).await?;
    // The launch owns this writer: a strong handle in it would keep the launch alive forever.
    let writer_launch = Rc::downgrade(launch);
    launch
        .install_credentials(Rc::new(move |grant| {
            let (launch, credentials_path) = (writer_launch.upgrade(), credentials_path.clone());
            Box::pin(async move {
                let Some(launch) = launch else { return Ok(()) };
                refuse_real_login(&launch, &credentials_path).await?;
                let text = format!("{}\n", json::stringify(&claude_box_credentials(&grant, rt::time::now_ms())));
                let options = BoxWriteFileOptions { mode: Some(0o600), mkdirs: Some(true) };
                launch.connection.write_file(&credentials_path, text.into(), options).await
            })
        }))
        .await?;

    let cwd = launch.to_box(&start.cwd);
    launch.ensure_dirs(&[context.attachments_dir(&start.thread_id)]).await?;

    // The project's `.mcp.json` servers, settings and `.claude/` entries are the box's: the host's project directory is an empty stub.
    let project = ClaudeBoxProject { project_fs: Rc::new(BoxProjectFs::new(launch.connection.clone())), home: launch.sys().home.clone() };
    let loaded_profile = (input.load_profile_launch)(project).await?;

    let mut mcp_servers = IndexMap::new();
    let mut profile_launch = None;
    if let Some(loaded) = loaded_profile {
        // A profile chat is strict: its `--mcp-config` is the whole set, rewritten in place.
        let defs = js_ordered(loaded.mcp_servers);
        let specs = defs.iter().filter_map(|(name, def)| claude_mcp_spec(name, &Value::Object(def.clone())));
        let specs: Vec<McpServerSpec> = specs.map(|spec| expand_mcp_spec(spec, &input.host_env)).collect();
        let plan = launch.bridge_mcp_servers(&specs, BoxMcpBridgeOwner::Launch).await?;
        let plugins = loaded.plugins.iter().map(|plugin| SdkPluginConfig { path: launch.to_box(&plugin.path), ..plugin.clone() }).collect();
        let servers = rewrite_servers(&defs, &plan, &mut env);
        profile_launch = Some(ClaudeProfileLaunch { mcp_servers: servers, plugins, ..loaded });
    } else {
        // A Global chat loads the account's own config from the box's synced copy; the bridged servers replace their same-named entries there,
        // and so does each "Run in box" one: the copy has its env and header values blanked, so it is given again from the host's definition
        // with those values moved into the CLI's env (`${VAR}` in the entry).
        let account = account_mcp_servers(&claude_json_path(&input.host_env), &start.cwd).await;
        let specs: Vec<McpServerSpec> = account.specs.into_iter().map(|spec| expand_mcp_spec(spec, &input.host_env)).collect();
        let plan = launch.bridge_mcp_servers(&specs, BoxMcpBridgeOwner::Launch).await?;
        let replaced: HashSet<&str> =
            plan.bridged.iter().map(|server| server.name.as_str()).chain(plan.in_box.iter().map(|server| server.name.as_str())).collect();
        let mut defs = account.defs;
        defs.retain(|name, _| replaced.contains(name.as_str()));
        mcp_servers = rewrite_servers(&defs, &plan, &mut env);
    }

    Ok(ClaudeBoxSession { launch: launch.clone(), cwd, executable_path: launch.bin.clone(), env, env_unset, mcp_servers, profile_launch })
}

#[cfg(test)]
#[path = "box_launch_test.rs"]
mod box_launch_test;
