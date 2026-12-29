//! Port of apps/daemon/src/boxes/sync/rules.ts
//!
//! Config sync: what syncs, per agent CLI and per kind of root.
//!
//! A `BoxSyncScope` names config roots: an agent's account home (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`, OpenCode's
//! `~/.config/opencode`) and/or an Agent Profile prepared version dir. Each root gets a [`SyncRule`]: the top-level entries that sync (an
//! include list: an entry a CLI adds in a later version stays out until it is listed here), names excluded inside them, the codec of each
//! file (`codecs.rs`), and whether box-made changes are collected for the owner's approval (account homes) or simply overwritten (prepared
//! dirs: published versions are immutable on the host, and the CLIs rewrite parts of them at every start).
//!
//! Left out everywhere: transcripts (`projects/`, `sessions/`: `transcripts.rs` mirrors them), history files, caches, logs, telemetry
//! (`statsig/`), shell snapshots, `todos/`, `ide/`, state DBs, lock files, `.git/`.
//!
//! **Hard deny list.** [`is_denied_rel_path`] / [`is_denied_real_path`] refuse credential files (`.credentials.json`, `auth.json`, profile
//! `secrets.json`, `.netrc`, ssh keys, `.npmrc`, …), anything named like a credential, token, secret, password or key, and credential
//! stores (`.ssh/`, `.gnupg/`, `.aws/`, `~/.config/gh`, …). Both directions check it, on the path as the CLI sees it AND on its realpath, so
//! a symlink with an innocent name cannot carry a credential file into a box, and a box cannot get one written on the host.
use indexmap::IndexSet;
use orq_config_3::config_pkg::{box_secrets_path, boxes_dir, keys_dir, secret_files_dir, session_profile_sources_dir, workflow_secrets_path};
use rt::Regex;
use serde_json::Value;
use std::rc::Rc;

/// TS `BoxAgentId | "opencode"`.
pub use orq_boxes_1::boxes::contracts::BoxSyncAgent as SyncAgent;

rt::string_enum! {
    pub enum SyncRootKind { Account = "account", Prepared = "prepared" }
}

rt::string_enum! {
    pub enum SyncCodecId {
        /// Bytes as they are.
        Raw = "raw",
        /// A JSON(C) config whose MCP env and header values and credential-named keys are blanked in the box copy and restored from the
        /// host on approval.
        McpJson = "mcp-json",
        /// [`SyncCodecId::McpJson`] for TOML.
        McpToml = "mcp-toml",
        /// Codex's account `config.toml`: `mcp-toml`, but the project trust Codex adds (`projects.<dir>.trust_level`) stays in the box:
        /// never collected, never written to the host.
        CodexToml = "codex-toml",
        /// Claude's `.claude.json`: only the MCP servers and per-project MCP/trust keys sync (the rest is the CLI's own state:
        /// onboarding, tips, costs, `oauthAccount`, `userID`).
        ClaudeJson = "claude-json",
    }
}

/// Answers for a path relative to a root (POSIX, inside an included entry).
pub type RelPredicate = Rc<dyn Fn(&str) -> bool>;

/// What syncs of one config root.
#[derive(Clone)]
pub struct SyncRule {
    pub agent: SyncAgent,
    pub kind: SyncRootKind,
    /// Box-made changes become pending approvals (true) or are overwritten by the host copy (false).
    pub two_way: bool,
    /// Top-level entries (files or dirs) of the root that sync.
    pub include: IndexSet<String>,
    /// What stays out besides the names left out everywhere.
    exclude: Vec<RelPredicate>,
    codecs: &'static [(&'static str, SyncCodecId)],
    host_only: fn(&str) -> bool,
}
impl SyncRule {
    /// Whether `rel` (POSIX, relative to the root, inside an included entry) stays out.
    pub fn excluded(&self, rel: &str) -> bool {
        excluded_by_name(rel) || self.exclude.iter().any(|exclude| exclude(rel))
    }
    /// The codec of the file at `rel`.
    pub fn codec(&self, rel: &str) -> SyncCodecId {
        self.codecs.iter().find(|(path, _)| *path == rel).map_or(SyncCodecId::Raw, |(_, codec)| *codec)
    }
    /// Whether `rel` is host → box only in a two-way root: the CLI manages it (marketplace refreshes) and rewrites it in the box on its
    /// own, so a box-made change there is neither collected nor undone; only a host change is pushed.
    pub fn host_only(&self, rel: &str) -> bool {
        (self.host_only)(rel)
    }
}

/// Names left out inside every included tree.
const EXCLUDED_NAMES: [&str; 10] = [".git", ".DS_Store", "Thumbs.db", "__pycache__", ".cache", "cache.db", "logs", "log", "tmp", ".tmp"];

const EXCLUDED_SUFFIXES: [&str; 10] = [".lock", ".log", ".tmp", ".swp", ".sqlite", ".sqlite-wal", ".sqlite-shm", ".db-wal", ".db-shm", ".pyc"];

/// Our own temp files (`*.orq-sync-<id>`), never synced in either direction.
pub const SYNC_TEMP_MARKER: &str = ".orq-sync-";

/// `orq-agent`'s temp files (`.<name>.orq-tmp-<n>` while a file channel writes), never synced either.
pub const BOX_AGENT_TEMP_MARKER: &str = ".orq-tmp";

/// Whether a name is one of the two temp-file kinds.
pub fn is_temp_name(name: &str) -> bool {
    name.contains(SYNC_TEMP_MARKER) || name.contains(BOX_AGENT_TEMP_MARKER)
}

/// Whether a name a box listed (or a session id it reported) can be one path segment: not empty, not `.`/`..`, no separator of either OS,
/// no NUL. A box's listing is untrusted input; every name that becomes part of a host path goes through this.
pub fn is_safe_entry_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0'])
}

/// Whether a POSIX relative path is made only of [`is_safe_entry_name`] segments.
pub fn is_safe_rel_path(rel: &str) -> bool {
    !rel.is_empty() && rel.split('/').all(is_safe_entry_name)
}

/// Backups (`settings.json.bak-20260820`), CLI caches (`plugin-catalog-cache.json`, `plugin-directory-cache-v2.json`), sweep markers
/// (`.last_inuse_sweep`).
fn excluded_basename() -> &'static Regex {
    rt::re!(r"\.bak(-[^/]*)?$|\.orig$|(^|[-_.])cache([-_.]v?\d+)?\.json$|^\.last[-_]", "i")
}

fn excluded_by_name(rel: &str) -> bool {
    if rel.split('/').any(|segment| EXCLUDED_NAMES.contains(&segment) || is_temp_name(segment)) {
        return true;
    }
    let base = rt::path::basename(rel);
    excluded_basename().test(&base) || EXCLUDED_SUFFIXES.iter().any(|suffix| base.ends_with(suffix))
}

fn starts_with_dir(rel: &str, dir: &str) -> bool {
    rel.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The table entry a [`SyncRule`] is made from.
struct RuleSpec {
    include: &'static [&'static str],
    exclude: Option<fn(&str) -> bool>,
    codecs: &'static [(&'static str, SyncCodecId)],
    host_only: fn(&str) -> bool,
}

fn nothing(_rel: &str) -> bool {
    false
}

/// The Claude CLI's account-synced areas (`synced`, `.trash`, `.staging` in its skill and plugin stores).
const CLAUDE_CLI_MANAGED: [&str; 6] = ["skills/synced", "skills/.trash", "skills/.staging", "plugins/synced", "plugins/.trash", "plugins/.staging"];

/// `plugins/data/` is the plugins' own runtime state (`${CLAUDE_PLUGIN_DATA}`), written as they run; `plugins/store/` is the CLI's
/// per-machine state for its built-in plugins (a panel left open). `synced/`, `.trash/` and `.staging/` under `skills/` and `plugins/` are
/// the CLI's own copy of what the claude.ai account syncs (each box's CLI fetches it for the same account itself).
/// `plugins/cache/temp_git_*` are the CLI's leftover temporary clones; `.in_use/<pid>` in a cached plugin are per-process markers of the
/// machine they were made on, and `.orphaned_at` is when that machine's CLI saw the version replaced.
fn claude_account_excluded(rel: &str) -> bool {
    starts_with_dir(rel, "plugins/data")
        || starts_with_dir(rel, "plugins/store")
        || CLAUDE_CLI_MANAGED.iter().any(|dir| starts_with_dir(rel, dir))
        || rel.starts_with("plugins/cache/temp_git_")
        || (rel.starts_with("plugins/cache/") && rel.split('/').any(|segment| segment == ".in_use" || segment == ".orphaned_at"))
}

/// Marketplaces are the CLI's own: a box CLI refreshes them on start (from a snapshot instead of the host's git clone, say). The box gets
/// the host's; what its CLI makes of them stays there.
fn claude_account_host_only(rel: &str) -> bool {
    rel == "plugins/known_marketplaces.json" || starts_with_dir(rel, "plugins/marketplaces")
}

/// Claude `CLAUDE_CONFIG_DIR` (`sync_account_home` links `skills`, `plugins`, `settings.json`, `CLAUDE.md` and `commands` into the system
/// `~/.claude`). `plugins/` holds the installed plugin cache, `installed_plugins.json` and `known_marketplaces.json`; marketplace clones
/// come without `.git`.
const CLAUDE_ACCOUNT: RuleSpec = RuleSpec {
    include: &[
        ".claude.json",
        "settings.json",
        "settings.local.json",
        "CLAUDE.md",
        "skills",
        "commands",
        "agents",
        "plugins",
        "hooks",
        "output-styles",
        "keybindings.json",
    ],
    exclude: Some(claude_account_excluded),
    codecs: &[
        (".claude.json", SyncCodecId::ClaudeJson),
        ("settings.json", SyncCodecId::McpJson),
        ("settings.local.json", SyncCodecId::McpJson),
    ],
    host_only: claude_account_host_only,
};

/// Claude prepared dir (`session_profiles/preparers/claude.rs`): what the CLI's launch options point at. Its `manifest.json` is read by the
/// agent host, on the host, so it stays out (as in every prepared dir).
const CLAUDE_PREPARED: RuleSpec = RuleSpec {
    include: &["plugin", "plugins", "plugin-data", "mcp-servers.json", "instructions.md"],
    exclude: None,
    codecs: &[("mcp-servers.json", SyncCodecId::McpJson)],
    host_only: nothing,
};

fn codex_bundled_skills(rel: &str) -> bool {
    starts_with_dir(rel, "skills/.system")
}

/// `plugins/` is Codex's own marketplace store: each box's Codex downloads the plugins `config.toml` enables into `plugins/cache` itself.
/// What turns one on is `config.toml`.
fn codex_account_host_only(rel: &str) -> bool {
    starts_with_dir(rel, "plugins")
}

/// Codex `CODEX_HOME`. Not `sessions/` (transcripts), `archived_sessions/`, `history.jsonl`, the state/log SQLite DBs, `version.json`,
/// `models_cache.json`, `shell_snapshots/`. `skills/.system` is Codex's bundled set, rewritten at every start. The project trust Codex adds
/// to `config.toml` in a box stays there (`codex-toml`).
const CODEX_ACCOUNT: RuleSpec = RuleSpec {
    include: &[
        "config.toml",
        "hooks.json",
        "AGENTS.md",
        "AGENTS.override.md",
        "prompts",
        "skills",
        "rules",
        "plugins",
        ".personality_migration",
        ".sandbox_migration",
    ],
    exclude: Some(codex_bundled_skills),
    codecs: &[("config.toml", SyncCodecId::CodexToml)],
    host_only: codex_account_host_only,
};

/// Codex prepared `CODEX_HOME` (`preparers/codex.rs`); its `auth.json` and `sessions` are links to the account's.
const CODEX_PREPARED: RuleSpec = RuleSpec {
    include: &["config.toml", "hooks.json", "AGENTS.md", "skills", "plugins"],
    exclude: Some(codex_bundled_skills),
    codecs: &[("config.toml", SyncCodecId::McpToml)],
    host_only: nothing,
};

/// Grok `GROK_HOME` (`sync_account_home`: shared `config.toml`, `trusted_folders.toml`, `hooks`, `plugins`, `skills`, …;
/// `installed-plugins/` holds the account's marketplace installs). Not `sessions/`, `bundled/` (Grok's own, unpacked at start), `bin/`,
/// `vendor/`, `marketplace-cache/`, `worktrees.db`, `active_sessions.json`, `*.lock`.
const GROK_ACCOUNT: RuleSpec = RuleSpec {
    include: &["config.toml", "trusted_folders.toml", "hooks", "plugins", "installed-plugins", "skills", "AGENTS.md", "commands", "rules"],
    exclude: None,
    codecs: &[("config.toml", SyncCodecId::McpToml)],
    host_only: nothing,
};

/// Grok prepared `GROK_HOME` (`preparers/grok.rs`).
const GROK_PREPARED: RuleSpec = RuleSpec {
    include: &["AGENTS.md", "skills", "commands", "hooks", "profile", "config.toml", "trusted_folders.toml"],
    exclude: None,
    codecs: &[("config.toml", SyncCodecId::McpToml), ("profile/config.base.toml", SyncCodecId::McpToml)],
    host_only: nothing,
};

/// What OpenCode writes into a config dir itself (dependency installs for plugins).
fn opencode_own(rel: &str) -> bool {
    rel.split('/').any(|segment| matches!(segment, "node_modules" | "package.json" | "package-lock.json" | "bun.lock" | "bun.lockb" | ".gitignore"))
}

/// OpenCode's `~/.config/opencode` (`agent_isolation/opencode_home.rs` lists what it loads).
const OPENCODE_ACCOUNT: RuleSpec = RuleSpec {
    include: &[
        "opencode.json",
        "opencode.jsonc",
        "config.json",
        "AGENTS.md",
        "agent",
        "agents",
        "command",
        "commands",
        "mode",
        "modes",
        "plugin",
        "plugins",
        "skill",
        "skills",
        "tool",
        "tools",
        "themes",
    ],
    exclude: Some(opencode_own),
    codecs: &[("opencode.json", SyncCodecId::McpJson), ("opencode.jsonc", SyncCodecId::McpJson), ("config.json", SyncCodecId::McpJson)],
    host_only: nothing,
};

/// `xdg/` is created empty in the box: its entries are links into the host's real `~/.config` (gh, git, …), which never sync.
fn opencode_prepared_excluded(rel: &str) -> bool {
    rel.starts_with("xdg/") || opencode_own(rel)
}

/// OpenCode prepared version (`preparers/opencode.rs`): `opencode/` (its `OPENCODE_CONFIG_DIR`), `home/` (`OPENCODE_TEST_HOME`, empty) and
/// `xdg/`.
const OPENCODE_PREPARED: RuleSpec = RuleSpec {
    include: &["opencode", "home", "xdg"],
    exclude: Some(opencode_prepared_excluded),
    codecs: &[
        ("opencode/opencode.json", SyncCodecId::McpJson),
        ("opencode/opencode.jsonc", SyncCodecId::McpJson),
        ("opencode/config.json", SyncCodecId::McpJson),
    ],
    host_only: nothing,
};

/// The rule of an agent's roots of one kind.
pub fn sync_rule_for(agent: SyncAgent, kind: SyncRootKind) -> SyncRule {
    let spec = match (agent, kind) {
        (SyncAgent::Claude, SyncRootKind::Account) => CLAUDE_ACCOUNT,
        (SyncAgent::Claude, SyncRootKind::Prepared) => CLAUDE_PREPARED,
        (SyncAgent::Codex, SyncRootKind::Account) => CODEX_ACCOUNT,
        (SyncAgent::Codex, SyncRootKind::Prepared) => CODEX_PREPARED,
        (SyncAgent::Grok, SyncRootKind::Account) => GROK_ACCOUNT,
        (SyncAgent::Grok, SyncRootKind::Prepared) => GROK_PREPARED,
        (SyncAgent::Opencode, SyncRootKind::Account) => OPENCODE_ACCOUNT,
        (SyncAgent::Opencode, SyncRootKind::Prepared) => OPENCODE_PREPARED,
    };
    SyncRule {
        agent,
        kind,
        two_way: kind == SyncRootKind::Account,
        include: spec.include.iter().map(|name| (*name).to_owned()).collect(),
        exclude: spec.exclude.into_iter().map(|exclude| Rc::new(exclude) as RelPredicate).collect(),
        codecs: spec.codecs,
        host_only: spec.host_only,
    }
}

/// `rule` with `top` its only included entry (a linked root: the one shared dir an account root links to).
pub fn rule_with_only(rule: &SyncRule, top: &str) -> SyncRule {
    SyncRule { include: IndexSet::from([top.to_owned()]), ..rule.clone() }
}

/// `rule` that also leaves out what `exclude` says.
pub fn rule_excluding(rule: &SyncRule, exclude: impl Fn(&str) -> bool + 'static) -> SyncRule {
    let mut next = rule.clone();
    next.exclude.push(Rc::new(exclude));
    next
}

// Claude's plugin cache: installed versions only

/// Where a Claude config root lists its installed plugins (and the cache dir each one runs from).
pub const CLAUDE_INSTALLED_PLUGINS_REL: &str = "plugins/installed_plugins.json";
const PLUGIN_CACHE_PREFIX: &str = "plugins/cache/";

/// The `plugins/cache` dirs (`<marketplace>/<plugin>/<version>`, relative to `plugins/cache`) a Claude `installed_plugins.json` points at:
/// each install's `installPath` below a `/plugins/cache/` (of whichever account home wrote it; the box has the same paths), and its
/// `<name>@<marketplace>` + `version`. `None` when the file does not parse as one.
pub fn installed_plugin_cache_dirs(data: &[u8]) -> Option<Vec<String>> {
    let parsed = rt::json::parse(&rt::buffer::to_utf8(data)).ok()?;
    let plugins = parsed.get("plugins")?.as_object()?;
    let mut out: IndexSet<String> = IndexSet::new();
    for (id, installs) in plugins {
        let named = id.rfind('@').filter(|at| *at > 0).map(|at| (&id[..at], &id[at + 1..]));
        // Version 1 files hold one install object per plugin, version 2 a list.
        let installs = match installs {
            Value::Array(list) => list.as_slice(),
            one => std::slice::from_ref(one),
        };
        for install in installs {
            if let Some(path) = install.get("installPath").and_then(Value::as_str) {
                let normalized = path.replace('\\', "/");
                if let Some(index) = normalized.rfind("/plugins/cache/") {
                    let rel = normalized[index + PLUGIN_CACHE_PREFIX.len() + 1..].trim_end_matches('/');
                    if is_safe_rel_path(rel) {
                        out.insert(rel.to_owned());
                    }
                }
            }
            if let (Some((name, marketplace)), Some(version)) = (named, install.get("version").and_then(Value::as_str)) {
                let rel = format!("{marketplace}/{name}/{version}");
                if is_safe_rel_path(&rel) {
                    out.insert(rel);
                }
            }
        }
    }
    Some(out.into_iter().collect())
}

/// Whether `rel` is in `plugins/cache` but in none of the `allowed` dirs (nor on the way to one): the old versions the CLI leaves behind.
/// `allowed` `None` = no filter (no `installed_plugins.json` on the host to go by).
pub fn is_uninstalled_plugin_cache(rel: &str, allowed: Option<&IndexSet<String>>) -> bool {
    let (Some(allowed), Some(rest)) = (allowed, rel.strip_prefix(PLUGIN_CACHE_PREFIX)) else { return false };
    // Compared as far as the shorter of the two goes.
    !allowed.iter().any(|dir| dir.split('/').zip(rest.split('/')).all(|(a, b)| a == b))
}

/// Whether `path` is `root` or inside it (both absolute POSIX paths, already normalized).
pub fn is_inside_path(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|rest| root.ends_with('/') || rest.starts_with('/'))
}

/// The kind of a config root: inside the Agent Profiles prepared root = `Prepared`.
pub fn sync_root_kind(root: &str, prepared_root: Option<&str>) -> SyncRootKind {
    match prepared_root {
        Some(prepared) if is_inside_path(&rt::path::normalize(root), &rt::path::normalize(prepared)) => SyncRootKind::Prepared,
        _ => SyncRootKind::Account,
    }
}

/// Whether `rel` (relative to a root of `rule`) syncs at all: under an included top-level entry, not excluded, not denied.
pub fn is_synced_rel(rule: &SyncRule, rel: &str) -> bool {
    is_safe_rel_path(rel) && rule.include.contains(rel.split('/').next().unwrap_or_default()) && !rule.excluded(rel) && !is_denied_rel_path(rel)
}

// The hard deny list

/// Exact file names that are credentials whatever their content.
const DENIED_BASENAMES: [&str; 14] = [
    ".credentials.json",
    "auth.json",
    "secrets.json",
    "box-secrets.json",
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".npmrc",
    ".yarnrc.yml",
    ".pypirc",
    ".pgpass",
    ".htpasswd",
    "known_hosts",
    "authorized_keys",
];

/// A name that says credential, token, secret, password or key (`.pem`, `id_ed25519`, `.env`, …).
fn denied_name() -> &'static Regex {
    rt::re!(
        r"credential|token|secret|passw(or)?d|passphrase|private[-_.]?key|api[-_.]?key|apikey|\.pem$|\.key$|\.p12$|\.pfx$|\.jks$|\.keystore$|\.kdbx$|^id_(rsa|dsa|ecdsa|ed25519)(_sk)?(\.pub)?$|^\.env(\..*)?$",
        "i"
    )
}

/// Directories that are credential stores.
const DENIED_DIRS: [&str; 9] = [".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker", ".password-store", ".gcloud", ".terraform.d"];

/// `~/.config/<name>` dirs that hold logins (gh's `hosts.yml`, gcloud, 1Password, …).
const DENIED_CONFIG_DIRS: [&str; 10] = ["gh", "gcloud", "op", "hub", "doctl", "flyctl", "vercel", "netlify", "heroku", "configstore"];

fn path_segments(path: &str) -> Vec<&str> {
    path.split(['\\', '/']).filter(|segment| !segment.is_empty()).collect()
}

fn is_denied_name(name: &str) -> bool {
    DENIED_BASENAMES.contains(&name) || denied_name().test(name)
}

fn denied_segments(segments: &[&str], check_names: bool) -> bool {
    segments.iter().enumerate().any(|(index, segment)| {
        DENIED_DIRS.contains(segment)
            || (*segment == ".config" && segments.get(index + 1).is_some_and(|next| DENIED_CONFIG_DIRS.contains(next)))
            || (check_names && is_denied_name(segment))
    })
}

/// The path as a CLI sees it, relative to its config root: every segment is checked (a dir named `tokens/` denies its whole tree).
pub fn is_denied_rel_path(rel: &str) -> bool {
    denied_segments(&path_segments(rel), true)
}

/// An absolute host path (a realpath reached through symlinks, or a write target): credential store dirs anywhere on it, a credential-like
/// file NAME, or anything inside `deny_roots` (the daemon's keys, secret stores, box credentials, Agent Profile sources).
/// Other directory names are not checked: a project path, or a CLI's encoding of one, may say `secret-files`.
pub fn is_denied_real_path(path: &str, deny_roots: &[String]) -> bool {
    let segments = path_segments(path);
    denied_segments(&segments, false)
        || is_denied_name(segments.last().copied().unwrap_or_default())
        || deny_roots.iter().any(|root| is_inside_path(path, root))
}

/// The daemon's own secret places: never read nor written by any sync.
pub fn default_sync_deny_roots(appdir: &str) -> Vec<String> {
    vec![
        keys_dir(appdir),
        boxes_dir(appdir),
        box_secrets_path(appdir),
        workflow_secrets_path(appdir),
        secret_files_dir(appdir),
        session_profile_sources_dir(appdir),
    ]
}

// Which changes run code (for the approval card)

const SCRIPT_EXTENSIONS: [&str; 25] = [
    ".sh", ".bash", ".zsh", ".fish", ".py", ".js", ".mjs", ".cjs", ".ts", ".mts", ".cts", ".rb", ".pl", ".php", ".lua", ".ps1", ".psm1", ".bat",
    ".cmd", ".exe", ".dll", ".so", ".dylib", ".jar", ".wasm",
];

/// Dirs whose every file is code a CLI runs or loads (hooks, OpenCode plugins and tools, Codex exec rules).
const CODE_DIRS: [&str; 5] = ["hooks", "plugin", "tool", "tools", "rules"];

/// Dirs of skills and plugins: a script anywhere in them is code.
const SCRIPT_DIRS: [&str; 6] = ["plugins", "installed-plugins", "skills", "plugin", "skill", "profile"];

/// A plugin's files that only declare servers: the commands a CLI starts for it.
const PLUGIN_SERVER_FILES: [&str; 2] = [".mcp.json", ".lsp.json"];

/// Keys of a plugin's JSON files that declare commands, inline or as paths of other files.
const PLUGIN_COMMAND_KEYS: [&str; 4] = ["hooks", "mcpServers", "lspServers", "command"];

/// Whether a plugin's JSON file (its `plugin.json`, or a file of any name that one points to) declares commands, at any depth; one that cannot
/// be read counts as doing so.
fn plugin_json_runs_code(content: Option<&[u8]>) -> bool {
    let Some(parsed) = content.and_then(|content| rt::json::parse(&String::from_utf8_lossy(content)).ok()) else { return true };
    let mut pending = vec![&parsed];
    while let Some(value) = pending.pop() {
        match value {
            Value::Object(entries) if PLUGIN_COMMAND_KEYS.iter().any(|key| entries.contains_key(*key)) => return true,
            Value::Object(entries) => pending.extend(entries.values()),
            Value::Array(items) => pending.extend(items),
            _ => {}
        }
    }
    false
}

/// One step of a [`ConfigKeyPattern`].
#[derive(Clone)]
pub enum ConfigKeySegment {
    Key(String),
    /// TS `"*"`: any key.
    Any,
    /// A key the pattern matches.
    Match(Regex),
}
impl ConfigKeySegment {
    /// Whether the step takes `key`.
    pub fn matches(&self, key: &str) -> bool {
        match self {
            Self::Key(name) => name == key,
            Self::Any => true,
            Self::Match(pattern) => pattern.test(key),
        }
    }
}
/// `"*"` is [`ConfigKeySegment::Any`].
impl From<&str> for ConfigKeySegment {
    fn from(key: &str) -> Self {
        if key == "*" { Self::Any } else { Self::Key(key.to_owned()) }
    }
}

/// A key path in a structured config. `["projects", "*", "allowedTools"]` is every project's `allowedTools`.
pub type ConfigKeyPattern = Vec<ConfigKeySegment>;

/// In every structured config: keys whose values start processes (hooks, status lines, MCP servers, notify commands, credential helpers) or
/// say where requests and their credentials go. The list ends with every key like `base_url` ([`executable_config_keys`]).
const COMMON_EXECUTABLE_KEYS: &[&[&str]] =
    &[&["hooks"], &["statusLine"], &["mcpServers"], &["mcp_servers"], &["mcp"], &["notify"], &["apiKeyHelper"], &["otelHeadersHelper"]];

/// Claude `settings.json`: `env` reaches the CLI and everything it runs (`NODE_OPTIONS`, `*_BASE_URL`, `PATH`, proxies…), so any change
/// there counts; permission mode and allow rules let tools run unasked; plugins and marketplaces install code; AWS helpers and the file
/// suggestion command are commands.
const CLAUDE_SETTINGS_KEYS: &[&[&str]] = &[
    &["env"],
    &["permissions", "defaultMode"],
    &["permissions", "allow"],
    &["enabledPlugins"],
    &["extraKnownMarketplaces"],
    &["enableAllProjectMcpServers"],
    &["enabledMcpjsonServers"],
    &["disabledMcpjsonServers"],
    &["awsAuthRefresh"],
    &["awsCredentialExport"],
    &["fileSuggestion"],
];

/// `.claude.json` (its synced subset): MCP servers, `.mcp.json` approvals, trust and allowed tools per project.
const CLAUDE_JSON_KEYS: &[&[&str]] = &[
    &["mcpServers"],
    &["projects", "*", "mcpServers"],
    &["projects", "*", "enabledMcpjsonServers"],
    &["projects", "*", "disabledMcpjsonServers"],
    &["projects", "*", "hasTrustDialogAccepted"],
    &["projects", "*", "allowedTools"],
];

/// Codex `config.toml`: providers and their endpoints, the shell's environment, approval and sandbox modes, trust.
const CODEX_CONFIG_KEYS: &[&[&str]] = &[
    &["model_providers"],
    &["model_provider"],
    &["profiles"],
    &["profile"],
    &["shell_environment_policy"],
    &["approval_policy"],
    &["sandbox_mode"],
    &["sandbox_workspace_write"],
    &["projects", "*", "trust_level"],
];

/// Grok `config.toml`: model providers, feature switches (`support_permission`), permissions, plugins.
const GROK_CONFIG_KEYS: &[&[&str]] = &[&["models"], &["providers"], &["features"], &["permission"], &["permissions"], &["plugins"]];

/// OpenCode config: plugins, providers, formatters and LSP servers (commands), permissions (also per agent / mode).
const OPENCODE_CONFIG_KEYS: &[&[&str]] =
    &[&["plugin"], &["provider"], &["formatter"], &["lsp"], &["permission"], &["agent"], &["mode"], &["tools"]];

fn executable_keys_by_file(agent: SyncAgent, rel: &str) -> &'static [&'static [&'static str]] {
    match (agent, rel) {
        (SyncAgent::Claude, "settings.json" | "settings.local.json") => CLAUDE_SETTINGS_KEYS,
        (SyncAgent::Claude, ".claude.json") => CLAUDE_JSON_KEYS,
        (SyncAgent::Codex, "config.toml") => CODEX_CONFIG_KEYS,
        (SyncAgent::Grok, "config.toml" | "profile/config.base.toml") => GROK_CONFIG_KEYS,
        (SyncAgent::Opencode, rel) if matches!(rel.strip_prefix("opencode/").unwrap_or(rel), "opencode.json" | "opencode.jsonc" | "config.json") => {
            OPENCODE_CONFIG_KEYS
        }
        _ => &[],
    }
}

/// The key paths of a config file (`rel` in a root of `agent`) whose change runs code or redirects credentials.
pub fn executable_config_keys(agent: SyncAgent, rel: &str) -> Vec<ConfigKeyPattern> {
    let pattern = |path: &&[&str]| path.iter().map(|key| ConfigKeySegment::from(*key)).collect::<ConfigKeyPattern>();
    let mut keys: Vec<ConfigKeyPattern> = COMMON_EXECUTABLE_KEYS.iter().map(pattern).collect();
    keys.push(vec![ConfigKeySegment::Match(rt::re!(r"base_?url$", "i").clone())]);
    keys.extend(executable_keys_by_file(agent, rel).iter().map(pattern));
    keys
}

/// What [`is_executable_change`] judges.
#[derive(Clone, Copy)]
pub struct ExecutableChangeInput<'a> {
    pub rule: &'a SyncRule,
    pub rel: &'a str,
    pub mode: Option<i64>,
    pub content: Option<&'a [u8]>,
    /// Whether its [`executable_config_keys`] differ, decided by the codec.
    pub config_keys_changed: bool,
}

/// Whether a changed file is executable for the card: a script of a plugin or skill (by extension or shebang), a plugin file that
/// declares hooks or servers, anything under a hooks/plugin/tool dir, a file with an exec bit, Grok's folder trust list, or a config whose
/// [`executable_config_keys`] differ.
pub fn is_executable_change(input: &ExecutableChangeInput<'_>) -> bool {
    if input.config_keys_changed || input.mode.is_some_and(|mode| mode & 0o111 != 0) {
        return true;
    }
    let segments: Vec<&str> = input.rel.split('/').collect();
    let top = segments.first().copied().unwrap_or_default();
    if CODE_DIRS.contains(&top)
        || (input.rule.agent == SyncAgent::Opencode && top == "plugins")
        || top == "hooks.json"
        || top == "trusted_folders.toml"
        || segments.iter().any(|segment| matches!(*segment, "hooks" | "bin" | "scripts"))
    {
        return true;
    }
    let name = segments.last().copied().unwrap_or_default();
    let extension = rt::path::extname(input.rel).to_lowercase();
    SCRIPT_DIRS.contains(&top)
        && (PLUGIN_SERVER_FILES.contains(&name)
            || (extension == ".json" && plugin_json_runs_code(input.content))
            || SCRIPT_EXTENSIONS.contains(&extension.as_str())
            || input.content.is_some_and(|content| content.starts_with(b"#!")))
}

#[cfg(test)]
#[path = "rules_test.rs"]
mod rules_test;
