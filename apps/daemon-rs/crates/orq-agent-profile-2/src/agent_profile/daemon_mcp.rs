//! Port of apps/daemon/src/agent-profile/daemon-mcp.ts
//!
//! Daemon-pointing MCP servers (unified MCP design 2026-10-15 §12.1, D-12): every MCP server an agent CLI would load that reaches THIS
//! daemon's full-trust `/mcp`, so Orquester can deny it inside the chats it launches (the manifest's `deny`) and the agent-profile panel can
//! say "Disabled inside Orquester chats".
//!
//! ## What is scanned
//! | Agent    | User config (per home)                                   | Project-level config                     |
//! |----------|----------------------------------------------------------|------------------------------------------|
//! | claude   | `<home>/.claude.json` `mcpServers`; `projects[<p>].mcpServers` (local scope, reported as `project`) | `<p>/.mcp.json` `mcpServers` |
//! | codex    | `<CODEX_HOME>/config.toml` `[mcp_servers.<n>]`           | `<p>/.codex/config.toml`                 |
//! | grok     | `<GROK_HOME>/config.toml` `[mcp_servers.<n>]`, plus the system `~/.claude.json` `mcpServers` Grok inherits | `<p>/.grok/config.toml` |
//! | opencode | `<dir>/{config.json,opencode.json,opencode.jsonc}` `mcp` | `<p>/opencode.json`, `<p>/opencode.jsonc` |
//!
//! A chat whose cwd is a subdirectory of its project loads the project-level configs of EVERY directory from the project root down to its
//! cwd; each server names the directory whose config holds it (`project_path`).
//!
//! Codex loads a project-level `.codex/config.toml` only where it TRUSTS the directory (probed on 0.159.0): in a git repository, each
//! directory from the repository root down to the cwd, a directory trusted when its own `[projects."<dir>"] trust_level` in that home's
//! `config.toml` is `"trusted"`, else when the repository root's is (an explicit `"untrusted"` wins; keys match exactly); outside a
//! repository, the cwd's directory alone, by its own entry. That is reported for display only (`loaded_by_homes`): a chat denies every Codex
//! server found whatever the trust, because the Codex session sends a harmless disabled stub for one its config does not define. For the
//! same reason every ancestor of a scanned project is read for a `.codex/config.toml` too, up to the filesystem root (Codex starts at its
//! project root, which may lie above an Orquester project).
//!
//! Homes: the daemon user's own (`home: "system"`) and **every managed account home** of the agent's family (`home: <account id>`; spec
//! S11). A file already read through another home (an account's `config.toml` is a symlink to the system one) is read once, under the first
//! home. Project-level files carry `home: "system"`.
//!
//! ## When a server is flagged (most specific reason wins)
//! 1. `bearer`: one of its header values, environment values or arguments, or an environment variable it names for its bearer
//!    (`bearer_token_env_var`, `env_http_headers`, `${VAR}`), is a credential this daemon's auth verifier accepts. The comparison is the
//!    verifier's own constant-time digest check: a value is never logged, stored, returned or echoed.
//! 2. `url`: its URL (or an argument that is a URL) resolves to this daemon's `/mcp`: a loopback host on the daemon's HTTP port, or one of
//!    the configured public origins, with path `/mcp`.
//! 3. `name`: it is named exactly `orquester` (Orquester's own in-chat server is injected at launch, never written to a config). Not for
//!    Codex: there Orquester's own server takes another name when the config has an `orquester`.
//!
//! Unreadable or unparsable files contribute nothing (logged by path, never by content).
use fastify::{Fastify, Payload, Reply, Request};
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::jsonc::parse_jsonc_object;
use orq_agent_profile_adapters_4::agent_profile::adapters::grok::toml_patch::{TomlTable, TomlValue, parse_toml};
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::{
    AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, AgentProfileAgentId, AgentProfileErrorBody, AgentProfileErrorCode, AgentProfileErrorDetail,
    DAEMON_MCP_SERVERS_CHECK_ROUTE, DaemonMcpCheckResponse, DaemonMcpServersResponse, DaemonPointingReason, DaemonPointingScope, DaemonPointingServer,
};
use rt::console::Logger;
use rt::fs::{lstat, read_file_to_string, readdir_types, realpath, stat};
use rt::json::{Map, Value};
use rt::path::{dirname, join, resolve};
use rt::url::Url;
use rt::{LocalBoxFuture, str16};
use std::rc::Rc;

/// What the daemon knows about itself; injected by the daemon's wiring as an `Rc<dyn DaemonMcpIdentity>`. Never exposes the bearer.
pub trait DaemonMcpIdentity {
    /// The HTTP transport's own credential check (constant time); `false` when HTTP has no credential.
    fn verify_bearer(&self, token: &str) -> bool;
    /// The HTTP transport's port (loopback URLs on it reach `/mcp`).
    fn http_port(&self) -> Option<i64>;
    /// Other origins (`https://host[:port]`) that reach this daemon's HTTP transport.
    fn public_origins(&self) -> Vec<String>;
    /// The value of an environment variable a config names for its bearer (`bearer_token_env_var`, `${VAR}`).
    fn env(&self, name: &str) -> Option<String>;
}

/// TS `{ id: string; home: string }`: a managed account and its home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonMcpAccountHome {
    pub id: String,
    pub home: String,
}

/// Where the detector looks.
#[derive(Clone)]
pub struct DaemonMcpSources {
    /// The daemon user's own agent homes.
    pub homes: AgentHomes,
    /// Every managed account home of an agent family (`[]` for OpenCode).
    pub account_homes: Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<Vec<DaemonMcpAccountHome>>>>,
    /// Every project directory (`<workspaces>/<ws>/<project>`), for the panel's all-projects view.
    pub projects: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>,
    /// The workspaces root: a `project_path` filter must realpath inside it.
    pub workspaces_root: Rc<dyn Fn() -> String>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// One server definition, normalised across the CLIs' shapes. Holds real values: never serialised or logged.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct McpCandidate {
    pub name: String,
    pub url: Option<String>,
    /// Every string a credential may hide in: header values, env values, arguments, the command.
    pub values: Vec<String>,
    /// Environment variable names whose value the CLI sends as (part of) a header.
    pub env_refs: Vec<String>,
}

/// The name Orquester's own in-chat server uses (`SESSION_TOOLS_SERVER_NAME`).
const ORQUESTER_NAME: &str = "orquester";
const MCP_PATH: &str = "/mcp";
const CLAUDE_JSON: &str = ".claude.json";
const OPENCODE_FILES: [&str; 3] = ["config.json", "opencode.json", "opencode.jsonc"];
const OPENCODE_PROJECT_FILES: [&str; 2] = ["opencode.json", "opencode.jsonc"];
/// A config file larger than this is not read (no CLI config is close).
const MAX_CONFIG_BYTES: i64 = 8 * 1024 * 1024;

/// Where a config's MCP definitions are read from: JSON or TOML.
trait ConfigValue {
    fn text(&self) -> Option<&str>;
    /// The value's own strings: itself, a list's, or an object's values.
    fn strings(&self) -> Vec<String>;
}
impl ConfigValue for Value {
    fn text(&self) -> Option<&str> {
        self.as_str()
    }
    fn strings(&self) -> Vec<String> {
        match self {
            Value::String(text) => vec![text.clone()],
            Value::Array(entries) => entries.iter().filter_map(owned_text).collect(),
            Value::Object(entries) => entries.values().filter_map(owned_text).collect(),
            _ => Vec::new(),
        }
    }
}
impl ConfigValue for TomlValue {
    fn text(&self) -> Option<&str> {
        self.as_str()
    }
    fn strings(&self) -> Vec<String> {
        match self {
            TomlValue::String(text) => vec![text.clone()],
            TomlValue::Array(entries) => entries.iter().filter_map(owned_text).collect(),
            TomlValue::Table(entries) => entries.iter().filter_map(|(_, entry)| owned_text(entry)).collect(),
            _ => Vec::new(),
        }
    }
}
fn owned_text<V: ConfigValue>(value: &V) -> Option<String> {
    value.text().map(str::to_owned)
}

// --- Matching ---

fn is_loopback_host(hostname: &str) -> bool {
    let host = hostname.to_lowercase();
    let host = host.strip_suffix('.').unwrap_or(&host);
    // WHATWG URL writes an IPv4-mapped loopback (`[::ffff:127.0.0.1]`) as `[::ffff:7f00:1]`.
    matches!(host, "localhost" | "0.0.0.0" | "::1" | "[::1]" | "::" | "[::]")
        || rt::re!(r"^127(\.\d{1,3}){3}$").test(host)
        || host.ends_with(".localhost")
        || rt::re!(r"^\[?::ffff:(127\.|7f[0-9a-f]{2}:)").test(host)
}

/// The port a URL names, or its protocol's.
fn port_of(url: &Url) -> Option<i64> {
    match (url.port(), url.protocol()) {
        ("", "http:" | "ws:") => Some(80),
        ("", "https:" | "wss:") => Some(443),
        ("", _) => None,
        (port, _) => port.parse().ok(),
    }
}

/// Whether `text` is a URL that reaches this daemon's `/mcp`.
pub fn url_reaches_daemon(text: &str, port: Option<i64>, origins: &[String]) -> bool {
    let Ok(url) = Url::parse(str16::trim(text)) else { return false };
    if url.pathname().trim_end_matches('/') != MCP_PATH {
        return false;
    }
    let url_port = port_of(&url);
    if port.is_some() && url_port == port && is_loopback_host(url.hostname()) {
        return true;
    }
    origins.iter().any(|origin| {
        // A bad configured origin matches nothing.
        Url::parse(origin).is_ok_and(|allowed| {
            allowed.protocol() == url.protocol()
                && allowed.hostname().to_lowercase() == url.hostname().to_lowercase()
                && port_of(&allowed) == url_port
        })
    })
}

/// The bearer candidates one string may hold: as it is, without `Authorization:` / `Bearer `, and each `Bearer x` inside it.
fn bearer_candidates(text: &str, identity: &dyn DaemonMcpIdentity) -> IndexSet<String> {
    let mut out = IndexSet::new();
    let mut add = |value: &str| {
        let trimmed = str16::trim(value);
        if !trimmed.is_empty() && str16::len(trimmed) <= 4096 {
            out.insert(trimmed.to_owned());
        }
    };
    let resolved = resolve_env_ref(text, identity);
    for value in std::iter::once(text).chain(resolved.as_deref()) {
        add(value);
        let bare = rt::re!(r"^\s*authorization\s*[:=]\s*", "i").replace(value, "");
        add(&rt::re!(r"^\s*bearer\s+", "i").replace(&bare, ""));
        for found in rt::re!(r"bearer\s+([A-Za-z0-9._~+/=-]+)", "gi").match_all(value) {
            add(found.str(1));
        }
    }
    out
}

/// `${VAR}`, `$VAR`, `${env:VAR}`, `{env:VAR}` (OpenCode) → the variable's value.
fn resolve_env_ref(text: &str, identity: &dyn DaemonMcpIdentity) -> Option<String> {
    let reference = rt::re!(
        r"^\s*(?:Bearer\s+)?(?:\$\{(?:env:)?([A-Za-z_][A-Za-z0-9_]*)\}|\$([A-Za-z_][A-Za-z0-9_]*)|\{env:([A-Za-z_][A-Za-z0-9_]*)\})\s*$",
        "i"
    );
    let found = reference.exec(text)?;
    identity.env((1..=3).find_map(|group| found.get(group))?)
}

/// Why `candidate` points at this daemon, or `None`. Never fails, never logs a value.
pub fn pointing_reason(candidate: &McpCandidate, identity: &dyn DaemonMcpIdentity) -> Option<DaemonPointingReason> {
    let mut values = candidate.values.clone();
    values.extend(candidate.env_refs.iter().filter_map(|name| identity.env(name)));
    for value in &values {
        if bearer_candidates(value, identity).iter().any(|token| identity.verify_bearer(token)) {
            return Some(DaemonPointingReason::Bearer);
        }
    }
    let port = identity.http_port();
    let origins = identity.public_origins();
    for text in candidate.url.iter().chain(&candidate.values) {
        if rt::re!(r"^\s*(?:https?|wss?):\/\/", "i").test(text) && url_reaches_daemon(text, port, &origins) {
            return Some(DaemonPointingReason::Url);
        }
    }
    (candidate.name == ORQUESTER_NAME).then_some(DaemonPointingReason::Name)
}

// --- Config shapes → candidates ---

/// One definition: `values` and `env_refs` are the fields their strings come from, in order.
fn candidate_of<'v, V: ConfigValue + 'v>(name: &str, field: impl Fn(&str) -> Option<&'v V>, values: &[&str], env_refs: &[&str]) -> McpCandidate {
    let strings = |fields: &[&str]| fields.iter().filter_map(|key| field(key)).flat_map(V::strings).collect();
    McpCandidate { name: name.to_owned(), url: field("url").and_then(owned_text), values: strings(values), env_refs: strings(env_refs) }
}

fn json_candidates(servers: Option<&Value>, values: &[&str]) -> Vec<McpCandidate> {
    let Some(Value::Object(servers)) = servers else { return Vec::new() };
    let tables = servers.iter().filter_map(|(name, definition)| Some((name, definition.as_object()?)));
    tables.map(|(name, definition)| candidate_of(name, |key| definition.get(key), values, &[])).collect()
}

/// Claude / Grok-inherited / `.mcp.json`: `{command, args, env, url, headers, headersHelper?}`.
fn claude_candidates(servers: Option<&Value>) -> Vec<McpCandidate> {
    json_candidates(servers, &["headers", "env", "args", "command"])
}

/// Codex / Grok `[mcp_servers.<n>]`: `url`, `http_headers`, `headers`, `env_http_headers`, `bearer_token_env_var`, `command`, `args`, `env`.
fn toml_candidates(doc: &TomlTable) -> Vec<McpCandidate> {
    let Some(TomlValue::Table(servers)) = doc.get("mcp_servers") else { return Vec::new() };
    let tables = servers.iter().filter_map(|(name, definition)| Some((name, definition.as_table()?)));
    tables
        .map(|(name, definition)| {
            let values = ["http_headers", "headers", "env", "args", "command"];
            candidate_of(name, |key| definition.get(key), &values, &["bearer_token_env_var", "env_http_headers", "env_vars"])
        })
        .collect()
}

/// OpenCode `mcp.<n>`: `{type: "local", command: [...], environment}` | `{type: "remote", url, headers}`.
fn opencode_candidates(doc: &Map<String, Value>) -> Vec<McpCandidate> {
    json_candidates(doc.get("mcp"), &["headers", "environment", "command"])
}

// --- The detector ---

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum FileShape {
    ClaudeJson,
    McpJson,
    Toml,
    Opencode,
}

/// `ClaudeJson` user files: also read `projects[<p>].mcpServers` (local scope).
#[derive(Clone)]
enum LocalScope {
    /// Of every project.
    All,
    /// Of these directories (realpaths).
    Only(Rc<IndexSet<String>>),
}

#[derive(Clone)]
struct ScanTarget {
    agent: AgentProfileAgentId,
    home: String,
    scope: DaemonPointingScope,
    project_path: Option<String>,
    path: String,
    shape: FileShape,
    local: Option<LocalScope>,
    /// Every home of `agent` loads this file ([`DaemonPointingServer::all_homes`]).
    all_homes: bool,
    /// A Codex project-level file: the cwd of the chat it is read for (its trust decides who loads it).
    codex_cwd: Option<String>,
}
impl ScanTarget {
    fn user(agent: AgentProfileAgentId, home: &str, path: String, shape: FileShape) -> Self {
        let scope = DaemonPointingScope::User;
        Self { agent, home: home.to_owned(), scope, project_path: None, path, shape, local: None, all_homes: false, codex_cwd: None }
    }
    fn project(agent: AgentProfileAgentId, project: &str, path: String, shape: FileShape) -> Self {
        Self { scope: DaemonPointingScope::Project, project_path: Some(project.to_owned()), ..Self::user(agent, SYSTEM_HOME, path, shape) }
    }
}

/// The daemon user's own homes, in [`DaemonPointingServer::home`].
const SYSTEM_HOME: &str = "system";

/// A definition and where it was found.
struct FoundCandidate {
    candidate: McpCandidate,
    scope: DaemonPointingScope,
    project_path: Option<String>,
}

fn not_contained(message: &str) -> rt::Error {
    AgentProfileError::new(400, AgentProfileErrorCode::PathNotContained, message).into()
}

/// One Codex home's project trust table (`[projects."<dir>"] trust_level`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CodexHomeTrust {
    /// `"system"` or a managed account id.
    pub home: String,
    /// Directory → trust level, as written and by real path.
    pub levels: IndexMap<String, String>,
}
/// Each Codex home's trust table.
pub type CodexTrust = Vec<CodexHomeTrust>;

/// [`DaemonMcpDetector::detect`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DaemonMcpDetectOptions {
    /// Only this project's configs (an absolute path under the workspaces root); `None` or empty: every project's.
    pub project_path: Option<String>,
    /// A directory inside `project_path`: every directory's configs from the project down to it. Needs `project_path`.
    pub cwd: Option<String>,
}

/// Finds the MCP servers that point at this daemon. Shared as `Rc<DaemonMcpDetector>`.
pub struct DaemonMcpDetector {
    identity: Rc<dyn DaemonMcpIdentity>,
    sources: DaemonMcpSources,
}

impl DaemonMcpDetector {
    /// `new DaemonMcpDetector(identity, sources)`.
    pub fn new(identity: Rc<dyn DaemonMcpIdentity>, sources: DaemonMcpSources) -> Self {
        Self { identity, sources }
    }

    /// The reason `candidate` would be flagged, or `None` (a card preview's check).
    pub fn check(&self, candidate: &McpCandidate) -> Option<DaemonPointingReason> {
        pointing_reason(candidate, &*self.identity)
    }

    /// Every flagged server: user configs of every home, and project-level configs: of `project_path` only when given (the chat manifest;
    /// with `cwd`, of every directory from it down to `cwd`), else of every project (the panel). Refuses (`AgentProfileError`, 400) a `cwd`
    /// without `project_path`, and a path outside the workspaces root or the project.
    pub async fn detect(&self, options: DaemonMcpDetectOptions) -> rt::Result<Vec<DaemonPointingServer>> {
        let DaemonMcpDetectOptions { project_path, cwd } = options;
        let project_path = project_path.filter(|path| !path.is_empty());
        if cwd.is_some() && project_path.is_none() {
            return Err(AgentProfileError::new(400, AgentProfileErrorCode::InvalidRequest, "cwd needs projectPath.").into());
        }
        let mut dirs = None;
        let mut lexical = None;
        if let Some(project_path) = &project_path {
            let project = self.contained_project(project_path).await?;
            dirs = Some(config_dirs(&project, cwd.as_deref()).await?);
            // A project reached through a symlink: Codex may resolve its layers from the LINK's path, so that path's ancestors are read too.
            lexical = Some(resolve(&[project_path])).filter(|path| *path != project);
        }
        let chat_cwd = cwd.and(dirs.as_ref().and_then(|dirs| dirs.last().cloned()));
        let targets = self.targets(dirs, chat_cwd, lexical).await;
        let codex_trust = if targets.iter().any(|target| target.codex_cwd.is_some()) { self.codex_trust().await } else { Vec::new() };
        let mut git_roots: IndexMap<String, Option<String>> = IndexMap::new();
        let mut seen_files = IndexSet::new();
        let mut out: Vec<DaemonPointingServer> = Vec::new();
        // Where each server already found is in `out`.
        let mut seen: IndexMap<(AgentProfileAgentId, String, DaemonPointingScope, String, String), usize> = IndexMap::new();
        for target in &targets {
            let real = realpath_or(&target.path).await;
            if !seen_files.insert((target.agent, target.shape, real.clone())) {
                continue;
            }
            let Some(text) = read_config(&real).await else { continue };
            let found = match candidates_of(target, &text).await {
                Ok(found) => found,
                Err(error) => {
                    if let Some(logger) = &self.sources.logger {
                        logger.warn(&format!("daemon-pointing MCP scan: {} could not be parsed ({}); skipped.", target.path, error.name()));
                    }
                    continue;
                }
            };
            for FoundCandidate { candidate, scope, project_path } in found {
                let Some(reason) = pointing_reason(&candidate, &*self.identity) else { continue };
                // Codex registers Orquester's own server under another name where the config has an `orquester`
                // (`adapters/codex/session_tools.rs`): a user's `orquester` that does not point at this daemon is left alone there.
                if target.agent == AgentProfileAgentId::Codex && reason == DaemonPointingReason::Name {
                    continue;
                }
                let project_path = project_path.filter(|path| !path.is_empty());
                let key = (target.agent, target.home.clone(), scope, project_path.clone().unwrap_or_default(), candidate.name.clone());
                if let Some(&at) = seen.get(&key) {
                    // The same name in the system Grok config and in ~/.claude.json: every Grok home loads it.
                    if let Some(entry) = out.get_mut(at).filter(|_| target.all_homes) {
                        entry.all_homes = Some(true);
                    }
                    continue;
                }
                seen.insert(key, out.len());
                let mut loaded_by_homes = None;
                if let (Some(codex_cwd), Some(dir)) = (&target.codex_cwd, &target.project_path) {
                    // Codex matches its trust keys against real paths.
                    let cwd = realpath_or(codex_cwd).await;
                    let git_root = match git_roots.get(&cwd) {
                        Some(root) => root.clone(),
                        None => {
                            let root = git_root_of(&cwd).await;
                            git_roots.insert(cwd.clone(), root.clone());
                            root
                        }
                    };
                    loaded_by_homes = Some(codex_loading_homes(&realpath_or(dir).await, &cwd, git_root.as_deref(), &codex_trust));
                }
                out.push(DaemonPointingServer {
                    agent: target.agent,
                    home: target.home.clone(),
                    scope,
                    project_path,
                    name: candidate.name,
                    reason,
                    all_homes: target.all_homes.then_some(true),
                    loaded_by_homes,
                });
            }
        }
        Ok(out)
    }

    /// A `project_path` filter's realpath, which must lie strictly inside the workspaces root (the sandbox rule): anything else is refused
    /// (400, the same answer whether or not it exists) and never read.
    async fn contained_project(&self, project_path: &str) -> rt::Result<String> {
        let refused = || not_contained("projectPath is not a project under the workspaces root.");
        let root = (self.sources.workspaces_root)();
        let (Ok(real), Ok(root)) = (realpath(project_path).await, realpath(&root).await) else { return Err(refused()) };
        if !real.starts_with(&format!("{root}/")) {
            return Err(refused());
        }
        Ok(real)
    }

    /// The managed account homes of `agent`'s family; none when they cannot be listed.
    async fn accounts(&self, agent: AgentProfileAgentId) -> Vec<DaemonMcpAccountHome> {
        (self.sources.account_homes)(agent).await.unwrap_or_default()
    }

    /// The trust table of every Codex home (system and managed accounts); an unreadable one trusts nothing.
    async fn codex_trust(&self) -> CodexTrust {
        let accounts = self.accounts(AgentProfileAgentId::Codex).await;
        let system = DaemonMcpAccountHome { id: SYSTEM_HOME.to_owned(), home: self.sources.homes.codex_home.clone() };
        let mut out = Vec::new();
        for DaemonMcpAccountHome { id, home } in std::iter::once(system).chain(accounts) {
            let mut levels: IndexMap<String, String> = IndexMap::new();
            let text = read_config(&realpath_or(&join(&[&home, "config.toml"])).await).await;
            let doc = text.and_then(|text| parse_toml(&text).ok());
            if let Some(TomlValue::Table(projects)) = doc.as_ref().and_then(|doc| doc.get("projects")) {
                for (dir, entry) in projects.iter() {
                    let Some(level) = entry.get("trust_level").and_then(|level| level.as_str()) else { continue };
                    // As written, and as its real path: a key spelled through a symlink still counts (at worst a server is denied that Codex
                    // would not load: the thread fails closed, never open).
                    levels.insert(dir.clone(), level.to_owned());
                    levels.entry(realpath_or(dir).await).or_insert_with(|| level.to_owned());
                }
            }
            out.push(CodexHomeTrust { home: id, levels });
        }
        out
    }

    async fn targets(&self, dirs: Option<Vec<String>>, cwd: Option<String>, lexical: Option<String>) -> Vec<ScanTarget> {
        use AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
        let homes = &self.sources.homes;
        let local = Some(dirs.as_ref().map_or(LocalScope::All, |dirs| LocalScope::Only(Rc::new(dirs.iter().cloned().collect()))));
        let config_toml = |home: &str| join(&[home, "config.toml"]);
        let user = |agent, path, shape| ScanTarget::user(agent, SYSTEM_HOME, path, shape);
        // System homes. Grok loads the user's Claude servers too (`grok inspect`: source `claudeJson`): a managed Grok account sets only
        // GROK_HOME (HOME stays the user's), so every Grok home loads them.
        let mut targets = vec![
            ScanTarget { local: local.clone(), ..user(Claude, homes.claude_json.clone(), FileShape::ClaudeJson) },
            user(Codex, config_toml(&homes.codex_home), FileShape::Toml),
            user(Grok, config_toml(&homes.grok_home), FileShape::Toml),
            ScanTarget { all_homes: true, ..user(Grok, homes.claude_json.clone(), FileShape::ClaudeJson) },
        ];
        targets.extend(OPENCODE_FILES.map(|name| user(Opencode, join(&[&homes.opencode_dir, name]), FileShape::Opencode)));
        // Every managed account home (CLAUDE_CONFIG_DIR / CODEX_HOME / GROK_HOME = the home).
        for agent in [Claude, Codex, Grok] {
            for account in self.accounts(agent).await {
                targets.push(if agent == Claude {
                    let path = join(&[&account.home, CLAUDE_JSON]);
                    ScanTarget { local: local.clone(), ..ScanTarget::user(agent, &account.id, path, FileShape::ClaudeJson) }
                } else {
                    ScanTarget::user(agent, &account.id, config_toml(&account.home), FileShape::Toml)
                });
            }
        }
        // Project-level configs.
        let projects = match dirs {
            Some(dirs) => dirs,
            None => (self.sources.projects)().await.unwrap_or_default(),
        };
        // Codex reads a `.codex/config.toml` in every directory from its project root (the git root, or what `project_root_markers` names) down
        // to the cwd, which may lie ABOVE an Orquester project. Denying a server Codex does not load is harmless (the session sends a stub for
        // it), so every ancestor of a scanned project is read for Codex too, up to the filesystem root.
        let mut ancestors: IndexSet<String> = IndexSet::new();
        for project in projects.iter().chain(&lexical) {
            let mut dir = dirname(project).to_string();
            loop {
                if !projects.contains(&dir) {
                    ancestors.insert(dir.clone());
                }
                let parent = dirname(&dir).to_string();
                if parent == dir {
                    break;
                }
                dir = parent;
            }
        }
        // A project root read on its own (no chat cwd) is its own cwd.
        let codex = |dir: &str| ScanTarget {
            codex_cwd: Some(cwd.as_deref().unwrap_or(dir).to_owned()),
            ..ScanTarget::project(Codex, dir, join(&[dir, ".codex", "config.toml"]), FileShape::Toml)
        };
        targets.extend(ancestors.iter().map(|dir| codex(dir)));
        for project in &projects {
            targets.push(ScanTarget::project(Claude, project, join(&[project, ".mcp.json"]), FileShape::McpJson));
            targets.push(codex(project));
            targets.push(ScanTarget::project(Grok, project, join(&[project, ".grok", "config.toml"]), FileShape::Toml));
            for name in OPENCODE_PROJECT_FILES {
                targets.push(ScanTarget::project(Opencode, project, join(&[project, name]), FileShape::Opencode));
            }
        }
        targets
    }
}

/// The directories a chat in `project` (a contained realpath) with `cwd` loads project-level configs from: `project`, then each directory down
/// to `cwd`'s realpath, which must be `project` or inside it (else refused, 400, never read). Without `cwd`, `project` alone.
async fn config_dirs(project: &str, cwd: Option<&str>) -> rt::Result<Vec<String>> {
    let mut dirs = vec![project.to_owned()];
    let Some(cwd) = cwd else { return Ok(dirs) };
    let refused = || not_contained("cwd is not a directory inside projectPath.");
    let real = realpath(cwd).await.map_err(|_| refused())?;
    if real == project {
        return Ok(dirs);
    }
    let inner = real.strip_prefix(&format!("{project}/")).ok_or_else(refused)?;
    let mut dir = project.to_owned();
    for part in inner.split('/') {
        dir = join(&[&dir, part]);
        dirs.push(dir.clone());
    }
    Ok(dirs)
}

/// The git repository `cwd` is in, as Codex finds it (display only: `loaded_by_homes`).
async fn git_root_of(cwd: &str) -> Option<String> {
    let mut dir = cwd.to_owned();
    loop {
        if lstat(&join(&[&dir, ".git"])).await.is_ok() {
            return Some(dir);
        }
        // Not here: one level up.
        let parent = dirname(&dir).to_string();
        if parent == dir {
            return None;
        }
        dir = parent;
    }
}

async fn candidates_of(target: &ScanTarget, text: &str) -> rt::Result<Vec<FoundCandidate>> {
    let own = |candidates: Vec<McpCandidate>| -> Vec<FoundCandidate> {
        let found = |candidate| FoundCandidate { candidate, scope: target.scope, project_path: target.project_path.clone() };
        candidates.into_iter().map(found).collect()
    };
    Ok(match target.shape {
        FileShape::Toml => own(toml_candidates(&parse_toml(text)?)),
        FileShape::Opencode => match parse_jsonc_object(text) {
            Ok(doc) => own(opencode_candidates(&doc)),
            Err(_) => return Err(rt::Error::named("SyntaxError", "not JSONC")),
        },
        FileShape::McpJson => {
            let doc = rt::json::parse(text)?;
            own(claude_candidates(Some(doc.get("mcpServers").filter(|servers| servers.is_object()).unwrap_or(&doc))))
        }
        FileShape::ClaudeJson => {
            let doc = rt::json::parse(text)?;
            let mut out = own(claude_candidates(doc.get("mcpServers")));
            if let (Some(local), Some(Value::Object(projects))) = (&target.local, doc.get("projects")) {
                for (project_path, entry) in projects {
                    if !entry.is_object() {
                        continue;
                    }
                    if let LocalScope::Only(only) = local
                        && !only.contains(&realpath_or(project_path).await)
                    {
                        continue;
                    }
                    for candidate in claude_candidates(entry.get("mcpServers")) {
                        out.push(FoundCandidate { candidate, scope: DaemonPointingScope::Project, project_path: Some(project_path.clone()) });
                    }
                }
            }
            out
        }
    })
}

/// A config file's text; `None` when it is not a readable regular file of a sane size.
async fn read_config(path: &str) -> Option<String> {
    let stats = lstat(path).await.ok()?;
    if !stats.is_file() || stats.size > MAX_CONFIG_BYTES {
        return None;
    }
    read_file_to_string(path).await.ok()
}

async fn realpath_or(path: &str) -> String {
    realpath(path).await.unwrap_or_else(|_| path.to_owned())
}

/// The Codex homes that load the project-level `.codex/config.toml` in `dir` for a chat in `cwd` (see the module header): `dir` is one of the
/// layers Codex reads there, and that home trusts it.
pub fn codex_loading_homes(dir: &str, cwd: &str, git_root: Option<&str>, trust: &[CodexHomeTrust]) -> Vec<String> {
    let within = |path: &str, root: &str| path == root || path.strip_prefix(root).is_some_and(|rest| rest.starts_with('/'));
    let layer = git_root.map_or(dir == cwd, |root| within(dir, root) && within(cwd, dir));
    if !layer {
        return Vec::new();
    }
    let trusts = |home: &&CodexHomeTrust| {
        let level = home.levels.get(dir).or_else(|| home.levels.get(git_root?));
        level.is_some_and(|level| level == "trusted")
    };
    trust.iter().filter(trusts).map(|home| home.home.clone()).collect()
}

/// Every `<root>/<workspace>/<project>` directory (hidden names skipped). A PROJECT that is a symlink to a directory is listed too (one
/// level, the project's own link, never a workspace's) by the path of its link: its chats load its configs through it. A deliberate exception
/// to realpath containment, for this detection read only (`session-tools/README.md`). Never fails: an unreadable directory is empty.
pub async fn list_project_dirs(workspaces_root: &str) -> Vec<String> {
    let mut out = Vec::new();
    for workspace in readdir_types(workspaces_root).await.unwrap_or_default() {
        if workspace.name.starts_with('.') || !workspace.is_directory() {
            continue;
        }
        let dir = join(&[workspaces_root, &workspace.name]);
        for project in readdir_types(&dir).await.unwrap_or_default() {
            if project.name.starts_with('.') {
                continue;
            }
            let path = join(&[&dir, &project.name]);
            // A dangling link is no project.
            if project.is_directory() || project.is_symbolic_link() && stat(&path).await.is_ok_and(|target| target.is_directory()) {
                out.push(path);
            }
        }
    }
    out
}

/// The current definition of an MCP item (agent, item id), as a candidate (real values, daemon-side only).
pub type CurrentMcpCandidate = Rc<dyn Fn(AgentProfileAgentId, String) -> LocalBoxFuture<'static, rt::Result<Option<McpCandidate>>>>;

rt::string_enum! {
    /// TS `mode: "local" | "remote"`: the transport the routes are registered on.
    pub enum DaemonMcpRoutesMode { Local = "local", Remote = "remote" }
}

/// TS `registerDaemonMcpServersRoutes`'s `deps`.
#[derive(Clone)]
pub struct DaemonMcpServersRoutesDeps {
    pub detector: Rc<DaemonMcpDetector>,
    pub mode: DaemonMcpRoutesMode,
    /// Absent: a check's `id` adds nothing.
    pub current: Option<CurrentMcpCandidate>,
}

/// Registers `GET AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE` (both transports) and, on the local transport only, `POST
/// DAEMON_MCP_SERVERS_CHECK_ROUTE`: the check takes candidate values (possibly a credential), so it is trusted local control only.
pub fn register_daemon_mcp_servers_routes(app: &Fastify, deps: DaemonMcpServersRoutesDeps) {
    let detector = deps.detector.clone();
    app.get(AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE, move |request, reply| {
        let detector = detector.clone();
        async move { list_servers(&detector, &request, &reply).await }
    });
    // The check takes candidate values (possibly a credential): trusted local control only.
    if deps.mode != DaemonMcpRoutesMode::Local {
        return;
    }
    app.post(DAEMON_MCP_SERVERS_CHECK_ROUTE, move |request, reply| {
        let deps = deps.clone();
        async move { check_candidate(&deps, &request, &reply).await }
    });
}

const CHECK_VALUES_MAX: usize = 2_000;
const CHECK_VALUE_MAX_CHARS: usize = 64 * 1024;

fn refuse(reply: &Reply, status: i64, code: AgentProfileErrorCode, message: &str) -> rt::Result<Payload> {
    reply.code(status).send_json(&AgentProfileErrorBody { error: AgentProfileErrorDetail { code, message: message.to_owned() } })
}

async fn list_servers(detector: &DaemonMcpDetector, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let query = request.query();
    let bad = |message: &str| refuse(reply, 400, AgentProfileErrorCode::InvalidRequest, message);
    let absolute = |name: &str| query.get(name).filter(|path| path.starts_with('/') && !path.contains('\0')).map(str::to_owned);
    let (project_path, cwd) = (absolute("projectPath"), absolute("cwd"));
    if query.has("projectPath") && project_path.is_none() {
        return bad("projectPath must be an absolute path.");
    }
    if query.has("cwd") && (cwd.is_none() || project_path.is_none()) {
        return bad("cwd must be an absolute path, with projectPath.");
    }
    match detector.detect(DaemonMcpDetectOptions { project_path, cwd }).await {
        Ok(servers) => Ok(Payload::json(&DaemonMcpServersResponse { servers })),
        Err(error) => match error.downcast_ref::<AgentProfileError>() {
            Some(refused) => refuse(reply, refused.status, refused.code, &refused.message),
            None => Err(error),
        },
    }
}

async fn check_candidate(deps: &DaemonMcpServersRoutesDeps, request: &Request, reply: &Reply) -> rt::Result<Payload> {
    let body = request.body();
    let bad = |message: &str| refuse(reply, 400, AgentProfileErrorCode::InvalidRequest, message);
    let text = |name: &str| body.get(name).and_then(Value::as_str);
    let (Some(agent), Some(name)) = (text("agent").and_then(AgentProfileAgentId::from_name), text("name")) else {
        return bad("Expected {agent, name, url?, values?, id?}.");
    };
    if body.get("url").is_some_and(|url| !url.is_string()) {
        return bad("url must be a string.");
    }
    if body.get("id").is_some_and(|id| !id.is_string()) {
        return bad("id must be a string.");
    }
    let values: Option<Vec<String>> = match body.get("values") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(Value::Array(values)) if values.len() <= CHECK_VALUES_MAX => {
            values.iter().map(|value| value.as_str().filter(|text| str16::len(text) <= CHECK_VALUE_MAX_CHARS).map(str::to_owned)).collect()
        }
        Some(_) => None,
    };
    let Some(values) = values else { return bad("values must be a list of strings.") };
    let url = text("url").filter(|url| !url.is_empty()).map(str::to_owned);
    let mut candidate = McpCandidate { name: name.to_owned(), url, values, env_refs: Vec::new() };
    if let (Some(id), Some(current)) = (text("id").filter(|id| !id.is_empty()), &deps.current) {
        match current(agent, id.to_owned()).await {
            Ok(Some(current)) => {
                candidate.values.extend(current.values);
                candidate.env_refs.extend(current.env_refs);
                candidate.url = candidate.url.or(current.url);
            }
            Ok(None) => {}
            // An item that cannot be read adds nothing.
            Err(error) if error.is::<AgentProfileError>() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Payload::json(&DaemonMcpCheckResponse { reason: deps.detector.check(&candidate) }))
}

#[cfg(test)]
#[path = "daemon_mcp_test.rs"]
mod daemon_mcp_test;
