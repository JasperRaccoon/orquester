//! Port of packages/config/src/index.ts: `daemon.json`, `app.json`, `remotes.json` and the connections.
use super::paths::{
    ConfigVars, DEFAULT_HTTP_HOST, DEFAULT_HTTP_PORT, LOCAL_CONNECTION_ID, daemon_config_dir, daemon_config_path, default_socket_path, resolve_base_dir,
};
use indexmap::IndexMap;
use rt::env::Env;
use rt::json::{self, Value};
use rt::{num, str16, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Val, z};

type Map = json::Map<String, Value>;

// daemon.json

zod::schema! {
    pub static HTTP_TRANSPORT_SCHEMA = z::object([
        ("enabled", z::boolean().default(false)),
        ("host", z::string().min(1).default(DEFAULT_HTTP_HOST)),
        ("port", z::coerce::number().int().min(1).max(65535).default(DEFAULT_HTTP_PORT)),
        ("username", z::string().min(1).transform(|v| str16::trim(v.str()).to_lowercase()).default("mapacho")),
        ("password", z::string().min(8).optional()),
        ("passwordHash", z::string().optional()),
        ("fsRoot", z::string().min(1).optional()),
    ]);

    pub static DAEMON_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("workspacesDir", z::string().min(1)),
        ("logsDir", z::string().min(1)),
        ("protectArchivedData", z::boolean().default(false)),
        // Only the external HTTP transport is configurable; the local unix socket is always there (`resolve_daemon_paths`).
        (
            "transports",
            z::object([("http", HTTP_TRANSPORT_SCHEMA.default(json!({ "enabled": false })))]).default(json!({ "http": { "enabled": false } })),
        ),
    ]);
}

/// The remote HTTP transport of `daemon.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct HttpTransportConfig {
    pub enabled: bool,
    pub host: String,
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// The username a login checks with the password (trimmed and lowercased, compared in constant time). A login mints a
    /// session token (`auth-sessions.json`); neither this nor the hash is a bearer.
    pub username: String,
    /// Transient plaintext input (env / settings). Migrated to `password_hash`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// bcrypt hash of the password: what is persisted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password_hash: Option<String>,
    /// Filesystem-browser sandbox root: `/api/fs/*` rejects paths whose realpath is outside it. Unset: the resolved
    /// workspaces dir.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_root: Option<String>,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
rt::keys_as_set!(HttpTransportConfig: ["enabled", "host", "port", "username", "password", "passwordHash", "fsRoot"]);

/// `DaemonConfig["transports"]`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonTransportsConfig {
    pub http: HttpTransportConfig,
}

/// `daemon.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// May hold `$vars`: expand with `expand_vars` before use.
    pub workspaces_dir: String,
    /// May hold `$vars`: expand with `expand_vars` before use.
    pub logs_dir: String,
    /// "Protect archived data": the UI asks for the password before showing archived workspaces and projects. A client-side
    /// curtain, not a server boundary: archived items still appear (flagged) in API responses.
    pub protect_archived_data: bool,
    pub transports: DaemonTransportsConfig,
}

/// Runtime-only daemon paths resolved from home, platform and appdir (not persisted).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct DaemonPaths {
    pub home_dir: String,
    pub base_dir: String,
    pub daemon_dir: String,
    pub config_path: String,
    pub socket_path: String,
    pub vars: ConfigVars,
}

/// The input of `resolve_daemon_paths`.
#[derive(Clone, Debug, Default)]
pub struct ResolveDaemonPathsInput {
    pub home_dir: String,
    /// A `RuntimePlatform`.
    pub platform: String,
    pub cwd: String,
    /// Absolute base config dir, or `None` for the default `~/.orquester`.
    pub appdir: Option<String>,
    /// `USER`, `USERNAME`, `ORQUESTER_DAEMON_CONFIG` and `ORQUESTER_UNIX_SOCKET` are read from it.
    pub env: Env,
}

/// The daemon's paths: the appdir layout, with the env overrides of the config file and the socket.
pub fn resolve_daemon_paths(input: &ResolveDaemonPathsInput) -> DaemonPaths {
    let env = &input.env;
    let base_dir = resolve_base_dir(&input.home_dir, input.appdir.as_deref());
    let user = env.get("USER").or_else(|| env.get("USERNAME")).cloned().unwrap_or_else(|| last_segment(&input.home_dir));
    DaemonPaths {
        home_dir: input.home_dir.clone(),
        daemon_dir: daemon_config_dir(&base_dir),
        config_path: env.get("ORQUESTER_DAEMON_CONFIG").cloned().unwrap_or_else(|| daemon_config_path(&base_dir)),
        socket_path: env.get("ORQUESTER_UNIX_SOCKET").cloned().unwrap_or_else(|| default_socket_path(&base_dir, &input.platform)),
        vars: ConfigVars { user, userhome: input.home_dir.clone(), cwd: input.cwd.clone(), appdir: base_dir.clone() },
        base_dir,
    }
}

/// The config of a fresh install, with the `ORQUESTER_HTTP_*` values of `env`. An error when one does not fit the schema.
pub fn create_default_daemon_config(env: &Env) -> rt::Result<DaemonConfig> {
    let mut http = json!({
        "enabled": env.get("ORQUESTER_HTTP_ENABLED").is_some_and(|enabled| enabled == "true"),
        "host": env.get("ORQUESTER_HTTP_HOST").map_or(DEFAULT_HTTP_HOST, String::as_str),
        "port": env.get("ORQUESTER_HTTP_PORT").cloned().unwrap_or_else(|| DEFAULT_HTTP_PORT.to_string()),
    });
    for (key, name) in [("username", "ORQUESTER_HTTP_USERNAME"), ("password", "ORQUESTER_HTTP_PASSWORD")] {
        if let Some(value) = env.get(name) {
            http[key] = value.as_str().into();
        }
    }
    parse_daemon_config(&json!({
        "version": 1,
        "workspacesDir": "$userhome/workspaces",
        "logsDir": "$appdir/daemon/logs",
        "transports": { "http": http },
    }))
}

/// `daemon.json`, validated; a `ZodError` otherwise.
pub fn parse_daemon_config(value: &Value) -> rt::Result<DaemonConfig> {
    DAEMON_CONFIG_SCHEMA.parse_as(value)
}

fn last_segment(path: &str) -> String {
    path.split(['\\', '/']).rfind(|part| !part.is_empty()).unwrap_or_default().to_owned()
}

// Connections

zod::schema! {
    pub static LOCAL_CONNECTION_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("name", z::string().min(1)),
        ("kind", z::literal("local")),
        ("socketPath", z::string().min(1)),
    ]);

    pub static REMOTE_CONNECTION_SCHEMA = z::object([
        ("id", z::string().min(1)),
        ("name", z::string().min(1)),
        ("kind", z::literal("remote")),
        ("baseUrl", z::string().url()),
        ("password", z::string().optional()),
    ]);
}

string_enum! {
    /// `LocalConnectionConfig["kind"]`.
    #[derive(Default)]
    pub enum LocalConnectionKind {
        #[default]
        Local = "local",
    }
}
string_enum! {
    /// `RemoteConnectionConfig["kind"]`.
    #[derive(Default)]
    pub enum RemoteConnectionKind {
        #[default]
        Remote = "remote",
    }
}

/// The daemon on this machine, reached over its unix socket.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: LocalConnectionKind,
    pub socket_path: String,
}

/// A server the user added.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnectionConfig {
    pub id: String,
    pub name: String,
    pub kind: RemoteConnectionKind,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// The implicit local connection.
pub fn create_local_connection(socket_path: &str) -> LocalConnectionConfig {
    LocalConnectionConfig { id: LOCAL_CONNECTION_ID.into(), name: "Local daemon".into(), kind: LocalConnectionKind::Local, socket_path: socket_path.into() }
}

// app.json (desktop app config; the daemon reads `usage` and `agents`)

string_enum! {
    /// Which agent drives the collapsed usage chip.
    #[derive(Default)]
    pub enum UsageChip {
        #[default]
        Busiest = "busiest",
        Claude = "claude",
        Codex = "codex",
        Grok = "grok",
    }
}

zod::schema! {
    /// Folds the legacy per-agent booleans (`claude`, `codex`) into `agents`; the output fits `UsagePrefs`.
    pub static USAGE_PREFS_SCHEMA = z::object([
        ("enabled", z::boolean().default(true)),
        ("claude", z::boolean().optional()),
        ("codex", z::boolean().optional()),
        ("agents", z::record(z::string(), z::boolean()).default(json!({}))),
        ("chip", z::enum_(["busiest", "claude", "codex", "grok"]).default("busiest")),
    ])
    .transform(|p| {
        let mut agents = p["agents"].as_object().cloned().unwrap_or_default();
        for agent in ["claude", "codex"] {
            if let (Some(on), false) = (p.get(agent), agents.contains_key(agent)) {
                agents.insert(agent.into(), on.clone());
            }
        }
        json!({ "enabled": p["enabled"], "agents": agents, "chip": p["chip"] })
    });
}

/// Top-bar agent-usage widget preferences.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsagePrefs {
    /// Master switch for the top-bar usage widget (also gates daemon polling).
    pub enabled: bool,
    pub agents: IndexMap<String, bool>,
    pub chip: UsageChip,
}

/// Whether usage of agent `id` is shown and polled: on unless switched off.
pub fn usage_agent_enabled(prefs: &UsagePrefs, id: &str) -> bool {
    prefs.enabled && prefs.agents.get(id).copied().unwrap_or(true)
}

/// One row of `IDLE_COMPACTION_MODES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct IdleCompactionModeOption {
    pub value: IdleCompactionMode,
    pub label: &'static str,
}

// Adapted from T3 Code (MIT): packages/contracts/src/settings.ts
/// When an idle Claude chat is compacted, with T3 Code's names, labels and order.
pub const IDLE_COMPACTION_MODES: &[IdleCompactionModeOption] = &[
    IdleCompactionModeOption { value: IdleCompactionMode::OnReturn, label: "When you return" },
    IdleCompactionModeOption { value: IdleCompactionMode::BeforeCacheExpires, label: "Before the cache expires (beta)" },
    IdleCompactionModeOption { value: IdleCompactionMode::Off, label: "Never" },
];

string_enum! {
    /// When an idle Claude chat over 200,000 tokens is compacted.
    #[derive(Default)]
    pub enum IdleCompactionMode {
        /// Offered when the user comes back after the prompt cache expired.
        #[default]
        OnReturn = "onReturn",
        /// The daemon sends `/compact` two minutes before the cache expires.
        BeforeCacheExpires = "beforeCacheExpires",
        /// Never on its own; Claude's resume prompt is answered with "keep full history".
        Off = "off",
    }
}
pub const DEFAULT_IDLE_COMPACTION_MODE: IdleCompactionMode = IdleCompactionMode::OnReturn;

/// The smallest autocompact limit that can be set: Claude Code ignores a smaller one.
pub const AUTO_COMPACT_MIN_TOKENS: i64 = 100_000;

string_enum! {
    /// Prompt-cache lifetime for Claude subagents: fixed, or `auto`, decided from recent usage (`SubagentCacheTtlState`).
    #[derive(Default)]
    pub enum SubagentCacheTtlMode {
        #[default]
        Auto = "auto",
        OneHour = "1h",
        FiveMinutes = "5m",
    }
}

/// `adapter → model key → tokens`. An entry of the wrong shape, or under the minimum, is dropped.
fn read_auto_compact_limits(adapters: &Val) -> Map {
    let mut out = Map::new();
    for (adapter, models) in adapters.as_object().into_iter().flatten() {
        let Some(models) = models.as_object() else { continue };
        let fits = |tokens: &Value| tokens.as_f64().is_some_and(|n| num::is_safe_integer(n) && n >= AUTO_COMPACT_MIN_TOKENS as f64);
        let limits: Map = models.iter().filter(|(_, tokens)| fits(tokens)).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !limits.is_empty() {
            out.insert(adapter.clone(), limits.into());
        }
    }
    out
}

zod::schema! {
    pub static IDLE_COMPACTION_MODE_SCHEMA = z::enum_(["onReturn", "beforeCacheExpires", "off"]);

    /// Agent-harness runtime preferences; the output fits `AgentPrefs`.
    pub static AGENT_PREFS_SCHEMA = z::object([
        ("claudeTimeoutMinutes", z::number().int().min(1).max(30).default(30)),
        ("claudeSubagentCacheTtl", z::enum_(["auto", "1h", "5m"]).default("auto")),
        ("continueThreadsAfterRestart", z::boolean().default(true)),
        ("continueThreadsByProject", z::record(z::string(), z::boolean()).default(json!({}))),
        ("autoResumeLimitedChats", z::boolean().default(true)),
        ("switchAccountOnUsageLimit", z::boolean().default(false)),
        (
            "claudeIdleCompaction",
            IDLE_COMPACTION_MODE_SCHEMA.catch(DEFAULT_IDLE_COMPACTION_MODE.as_str()).default(DEFAULT_IDLE_COMPACTION_MODE.as_str()),
        ),
        (
            "autoCompactLimits",
            z::record(z::string(), z::unknown()).catch(json!({})).default(json!({})).transform(|adapters| read_auto_compact_limits(&adapters)),
        ),
        ("sshConfigInclude", z::boolean().default(false)),
        (
            "claudeIdleCompactionByAccount",
            z::record(z::string(), z::unknown()).catch(json!({})).default(json!({})).transform(|entries| {
                let known = |mode: &Value| IDLE_COMPACTION_MODE_SCHEMA.safe_parse(mode).is_ok();
                entries.as_object().into_iter().flatten().filter(|(_, mode)| known(mode)).map(|(k, v)| (k.clone(), v.clone())).collect::<Map>()
            }),
        ),
    ]);
}

/// Agent-harness runtime preferences. Daemon-side and per-VPS: the daemon reads them at session launch, so every client gets
/// the same value.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPrefs {
    /// Claude harness stream/API timeout, in minutes, injected at every Claude launch. 30 is Claude Code's own hard clamp.
    #[serde(with = "rt::serde_ext::int")]
    pub claude_timeout_minutes: i64,
    /// Prompt-cache lifetime for Claude subagents. A 1h cache write costs 2x input instead of 1.25x, so it only pays off when
    /// subagents sit idle past 5 minutes often enough.
    pub claude_subagent_cache_ttl: SubagentCacheTtlMode,
    /// After the agent host restarts, whether a thread that was working is continued from its saved resume cursor. Host-wide
    /// default, on; the per-project override wins.
    pub continue_threads_after_restart: bool,
    /// Per-project override of the flag above, by absolute project path; absent: the default.
    pub continue_threads_by_project: IndexMap<String, bool>,
    /// When a chat stops on its account's usage limit and the reset time is known, the daemon continues it once the limit has
    /// reset. A chat the user has written to since, or that waits on an approval, is never resumed.
    pub auto_resume_limited_chats: bool,
    /// When a chat stops on its account's usage limit, move it to another account of the same agent. Off by default: it
    /// spends another account's quota without asking.
    pub switch_account_on_usage_limit: bool,
    /// When an idle Claude chat is compacted. A value from another version reads as the default.
    pub claude_idle_compaction: IdleCompactionMode,
    /// How much context each model fills before its CLI compacts, in tokens: `adapter → model key → tokens`. An absent model
    /// keeps its CLI's own limit.
    pub auto_compact_limits: IndexMap<String, IndexMap<String, i64>>,
    /// Whether the daemon keeps one `SSH_CONFIG_INCLUDE_LINE` in the daemon user's `~/.ssh/config`. Off by default: that file
    /// is the owner's.
    pub ssh_config_include: bool,
    /// Per-account override of `claude_idle_compaction`, by managed account id (`"system"` for the system login). Absent: the
    /// default; an unreadable one is dropped.
    pub claude_idle_compaction_by_account: IndexMap<String, IdleCompactionMode>,
}

/// The idle-compaction mode a Claude chat on `account_key` runs under: its account's override, else the host-wide default.
/// The single resolution point. *T3: `resolveIdleCompaction`.*
pub fn resolve_idle_compaction(prefs: &AgentPrefs, account_key: &str) -> IdleCompactionMode {
    prefs.claude_idle_compaction_by_account.get(account_key).copied().unwrap_or(prefs.claude_idle_compaction)
}

/// The limits set for one adapter's models (`auto_compact_limits`), by model key.
pub fn auto_compact_limits_for(prefs: &AgentPrefs, adapter: &str) -> IndexMap<String, i64> {
    prefs.auto_compact_limits.get(adapter).cloned().unwrap_or_default()
}

/// Whether an interrupted turn in this project is continued after a host restart. The single resolution point.
pub fn continue_threads_for_project(prefs: &AgentPrefs, project_path: &str) -> bool {
    prefs.continue_threads_by_project.get(project_path).copied().unwrap_or(prefs.continue_threads_after_restart)
}

zod::schema! {
    pub static APP_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("activeConnectionId", z::string().min(1).default(LOCAL_CONNECTION_ID)),
        ("useTitlebar", z::boolean().default(true)),
        ("runInBackground", z::boolean().default(false)),
        ("confirmCloseSession", z::boolean().default(true)),
        ("desktopNotifications", z::boolean().default(true)),
        ("usage", USAGE_PREFS_SCHEMA.default(json!({}))),
        ("agents", AGENT_PREFS_SCHEMA.default(json!({}))),
    ]);
}

/// `app.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    /// Connection opened on launch. "local" is always available.
    pub active_connection_id: String,
    /// Render the custom frameless titlebar with window controls.
    pub use_titlebar: bool,
    /// Desktop: keep the daemon running in a tray when the window is closed.
    pub run_in_background: bool,
    /// Confirm before closing a live terminal/agent session tab (it ends the session).
    pub confirm_close_session: bool,
    /// Desktop: native notifications for the daemon's pushes, and the dock/taskbar attention badge.
    pub desktop_notifications: bool,
    pub usage: UsagePrefs,
    pub agents: AgentPrefs,
}

/// The app config of a fresh install. (`AppConfig::default()` is NOT it.)
pub fn create_default_app_config() -> AppConfig {
    APP_CONFIG_SCHEMA.parse_as(&json!({})).expect("the schema fills every field")
}

/// `app.json`, validated; a `ZodError` otherwise.
pub fn parse_app_config(value: &Value) -> rt::Result<AppConfig> {
    APP_CONFIG_SCHEMA.parse_as(value)
}

/// The `app.json` groups a client writes as a whole object, which an update merges field-wise.
const APP_CONFIG_GROUPS: [&str; 2] = ["usage", "agents"];

/// `{ ...current, ...value }` when both are objects, else `value`.
fn over(current: Option<&Value>, value: &Value) -> Value {
    match (current, value) {
        (Some(Value::Object(current)), Value::Object(_)) => {
            let mut fields = current.clone();
            json::spread(&mut fields, value);
            fields.into()
        }
        _ => value.clone(),
    }
}

/// What `apply_app_config_update` gives.
#[derive(Clone, Debug, PartialEq)]
pub struct AppConfigUpdate {
    /// The validated result.
    pub config: AppConfig,
    /// What to write: the validated values over the raw merge, so known fields are normalized and unknown ones survive.
    pub stored: Map,
}

/// Apply a client's `PUT /api/config/app` body to what `app.json` holds now (`Value::Null` when there is no file), without
/// losing what the client does not know.
///
/// A client sends a whole group (`usage`, `agents`) as its own schema parsed it, so an older client drops the fields it does
/// not know. So each group is merged field-wise over the stored one (a field the body names wins; a record-valued field is
/// still replaced whole, so removing a key works), and every field this build does not know is kept in the file. An error
/// when the merged config is invalid.
pub fn apply_app_config_update(stored_raw: &Value, update: &Value) -> rt::Result<AppConfigUpdate> {
    let mut merged = stored_raw.as_object().cloned().unwrap_or_default();
    for (key, value) in update.as_object().into_iter().flatten() {
        let value = if APP_CONFIG_GROUPS.contains(&key.as_str()) { over(merged.get(key), value) } else { value.clone() };
        merged.insert(key.clone(), value);
    }
    let merged = Value::Object(merged);
    let parsed = APP_CONFIG_SCHEMA.parse(&merged)?;
    let mut stored = merged.as_object().cloned().unwrap_or_default();
    for (key, value) in parsed.as_object().into_iter().flatten() {
        stored.insert(key.clone(), over(merged.get(key), value));
    }
    Ok(AppConfigUpdate { config: json::from_value(parsed)?, stored })
}

// remotes.json (user-added remote servers; local is implicit)

zod::schema! {
    pub static REMOTES_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("remotes", z::array(REMOTE_CONNECTION_SCHEMA.clone()).default(json!([]))),
    ]);
}

/// `remotes.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotesConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub remotes: Vec<RemoteConnectionConfig>,
}

/// No remotes.
pub fn create_default_remotes_config() -> RemotesConfig {
    RemotesConfig { version: 1, remotes: vec![] }
}

/// `remotes.json`, validated; a `ZodError` otherwise.
pub fn parse_remotes_config(value: &Value) -> rt::Result<RemotesConfig> {
    REMOTES_CONFIG_SCHEMA.parse_as(value)
}

// ClientConfig: what the daemon reports about how to reach itself.

zod::schema! {
    pub static CLIENT_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("activeConnectionId", z::string().min(1).optional()),
        (
            "connections",
            z::array(z::discriminated_union("kind", [LOCAL_CONNECTION_SCHEMA.clone(), REMOTE_CONNECTION_SCHEMA.clone()])).default(json!([])),
        ),
    ]);
}

/// `ClientConfig["connections"][number]`, told apart by `kind`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConnectionConfig {
    Local(LocalConnectionConfig),
    Remote(RemoteConnectionConfig),
}

/// What the daemon reports about how to reach itself.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_connection_id: Option<String>,
    pub connections: Vec<ConnectionConfig>,
}

/// The local connection alone. An error when `socket_path` is empty.
pub fn create_default_client_config(socket_path: &str) -> rt::Result<ClientConfig> {
    parse_client_config(&json!({ "version": 1, "activeConnectionId": LOCAL_CONNECTION_ID, "connections": [create_local_connection(socket_path)] }))
}

/// A client config, validated; a `ZodError` otherwise.
pub fn parse_client_config(value: &Value) -> rt::Result<ClientConfig> {
    CLIENT_CONFIG_SCHEMA.parse_as(value)
}
