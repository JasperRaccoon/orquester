//! Port of apps/daemon/src/agent-isolation/grok.ts
//!
//! Agent isolation: Grok exclusion lists and the profile `config.toml` (spec §6.3).
//!
//! Verified with Grok 1.0.46:
//! - `[skills] ignore` skips a listed directory's REAL entries but follows SYMLINKED ones, so every entry of `~/.claude/skills`,
//!   `~/.agents/skills`, `~/.claude/commands` and `~/.agents/commands` is listed by absolute path, and each symlinked entry's
//!   resolved target too ([`grok_skill_ignore_list`]). `compat.claude.skills` also loads `~/.claude/commands/*.md` as user skills;
//!   the repo's `.claude/commands` load as in a Global chat.
//! - Grok enables Claude-installed plugins on its own; `compat.claude.hooks = false` does not stop their hooks and `["*"]` does not
//!   work: only exact names in `[plugins] disabled` do ([`grok_discovered_plugin_names`]). Note `grok inspect` lists a disabled
//!   plugin as enabled; confirm with the debug log, not inspect.
//! - Every `[compat.claude.*]` / `[compat.cursor.*]` cell is off except `compat.claude.skills`: with it off the REPO's
//!   `.claude/skills` is lost too (and `[skills] paths` cannot bring it back), so it stays on and the user path is ignored instead.
//!   The same cells are also forced off by env ([`GROK_PROFILE_ENV`]), never `GROK_CLAUDE_SKILLS_ENABLED`.
//! - Grok rewrites its `config.toml` itself: render it at every spawn.
use super::runtime_settings::{grok_runtime_config, structured_clone};
use indexmap::IndexSet;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{SpawnProviderChildOptions, describe_exit, spawn_provider_child};
use orq_agent_host_support_2::agent_host::support::deadline::{DeadlineOptions, with_deadline};
use rt::path::join;
use rt::sort::sort;
use rt::{Env, Result, fs, json, str16};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use toml_patch::{PartialTomlFormat, TomlTable, TomlValue};

/// Env for a profile Grok process: Claude and Cursor rules, agents, MCP servers and hooks off, Cursor skills off. Claude skills
/// compat stays on (see the module header).
pub const GROK_PROFILE_ENV: [(&str, &str); 9] = [
    ("GROK_CLAUDE_RULES_ENABLED", "false"),
    ("GROK_CLAUDE_AGENTS_ENABLED", "false"),
    ("GROK_CLAUDE_MCPS_ENABLED", "false"),
    ("GROK_CLAUDE_HOOKS_ENABLED", "false"),
    ("GROK_CURSOR_RULES_ENABLED", "false"),
    ("GROK_CURSOR_AGENTS_ENABLED", "false"),
    ("GROK_CURSOR_MCPS_ENABLED", "false"),
    ("GROK_CURSOR_HOOKS_ENABLED", "false"),
    ("GROK_CURSOR_SKILLS_ENABLED", "false"),
];

/// The variable naming the `auth.json` Grok reads (and refreshes in place, under `<dir>/auth.json.lock`) instead of
/// `<GROK_HOME>/auth.json`: a profile home holds no credential, the account's file is used where it is.
pub const GROK_AUTH_PATH_ENV: &str = "GROK_AUTH_PATH";

/// The user-level skill and command roots, as Grok's own `~` spelling.
pub const GROK_USER_SKILL_ROOTS: [&str; 4] = ["~/.claude/skills", "~/.agents/skills", "~/.agents/commands", "~/.claude/commands"];

/// The directories whose entries are listed one by one (relative to HOME).
const LISTED_ROOTS: [[&str; 2]; 4] = [[".claude", "skills"], [".agents", "skills"], [".claude", "commands"], [".agents", "commands"]];

/// Whose entries [`grok_skill_ignore_list`] lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokSkillIgnoreListOptions {
    pub home: String,
    pub grok_home: String,
    pub hide_bundled: bool,
}

/// The `[skills] ignore` list for a profile Grok: [`GROK_USER_SKILL_ROOTS`], then for each of `<home>/.claude/skills`,
/// `<home>/.agents/skills`, `<home>/.claude/commands` and `<home>/.agents/commands` every entry by absolute path and, for a
/// symlinked entry, its realpath as well (a dangling link contributes only its own path); a root that is itself a symlink adds its
/// realpath too. Plus `<grok_home>/bundled/skills` when `hide_bundled`. Missing directories are skipped; the result has no
/// duplicates. Compute it at every spawn: a skill linked in later must be listed.
pub async fn grok_skill_ignore_list(options: &GrokSkillIgnoreListOptions) -> Vec<String> {
    let mut out: IndexSet<String> = GROK_USER_SKILL_ROOTS.map(str::to_owned).into();
    for [agent, kind] in LISTED_ROOTS {
        let root = join(&[&options.home, agent, kind]);
        if is_symlink(&root).await
            && let Ok(resolved) = fs::realpath(&root).await
        {
            out.insert(resolved);
        }
        let Ok(mut names) = fs::readdir(&root).await else { continue };
        sort(&mut names);
        for name in names {
            let entry = join(&[&root, &name]);
            out.insert(entry.clone());
            if is_symlink(&entry).await
                && let Ok(resolved) = fs::realpath(&entry).await
            {
                out.insert(resolved);
            }
        }
    }
    if options.hide_bundled {
        out.insert(join(&[&options.grok_home, "bundled", "skills"]));
    }
    out.into_iter().collect()
}

async fn is_symlink(path: &str) -> bool {
    fs::lstat(path).await.is_ok_and(|st| st.is_symbolic_link())
}

// --- [plugins] disabled: `grok inspect --json` ---

const DEFAULT_INSPECT_TIMEOUT_MS: i64 = 30_000;
const INSPECT_MAX_BYTES: usize = 8 * 1024 * 1024;

/// `{ ok: true, names }` is `Ok(names)`, `{ ok: false, error }` is `Err(error)`.
pub type GrokPluginNamesResult = std::result::Result<Vec<String>, String>;

/// What [`grok_discovered_plugin_names`] runs.
#[derive(Clone, Debug, Default)]
pub struct GrokDiscoveredPluginNamesOptions {
    pub grok_bin: String,
    pub env: Env,
    pub cwd: String,
    /// 30 s by default.
    pub timeout_ms: Option<i64>,
    /// Arguments to `grok_bin`; `["inspect", "--json"]` unless a test runs a fake.
    pub args: Option<Vec<String>>,
}

/// Runs `grok inspect --json` (with `env`, `GROK_HOME` set to the profile home, and `cwd`) and answers the exact `.plugins[].name`
/// values, in report order, without duplicates. A spawn failure, a non-zero exit, a deadline or an unreadable report is an error
/// text.
pub async fn grok_discovered_plugin_names(options: GrokDiscoveredPluginNamesOptions) -> GrokPluginNamesResult {
    let child = spawn_provider_child(SpawnProviderChildOptions {
        command: options.grok_bin,
        args: options.args.unwrap_or_else(|| vec!["inspect".into(), "--json".into()]),
        env: options.env,
        cwd: options.cwd,
        kill_grace_ms: None,
    })
    .map_err(|error| format!("grok inspect could not start: {}", error.message()))?;
    child.stdin.end();
    let stdout: Rc<RefCell<Vec<u8>>> = Rc::default();
    let stdout_bytes = Rc::new(Cell::new(0));
    let stderr: Rc<RefCell<String>> = Rc::default();
    let (out, bytes) = (stdout.clone(), stdout_bytes.clone());
    child.stdout.on_data(move |chunk| {
        if bytes.get() < INSPECT_MAX_BYTES {
            out.borrow_mut().extend_from_slice(chunk);
        }
        bytes.set(bytes.get() + chunk.len());
    });
    let err = stderr.clone();
    child.stderr.on_data(move |chunk| {
        let mut err = err.borrow_mut();
        err.push_str(&rt::stream::text(chunk));
        let kept = str16::slice_from(&err, -2048).into_owned();
        *err = kept;
    });
    let (exited, expired) = (child.exited.clone(), child.clone());
    let deadline = DeadlineOptions::new("grok inspect --json", options.timeout_ms.unwrap_or(DEFAULT_INSPECT_TIMEOUT_MS))
        .on_timeout(move || expired.kill().detach());
    let reason = match with_deadline(async move { Ok(exited.await) }, deadline).await {
        Ok(reason) => reason,
        Err(error) => {
            child.kill().await;
            return Err(error.message().to_owned());
        }
    };
    if reason.code() != Some(0) {
        let stderr = stderr.borrow();
        let lines: Vec<&str> = str16::trim(&stderr).split('\n').collect();
        let tail = lines[lines.len().saturating_sub(3)..].join("\n");
        let tail = if tail.is_empty() { tail } else { format!(": {tail}") };
        return Err(format!("grok inspect --json {}{tail}", describe_exit(&reason)));
    }
    if stdout_bytes.get() > INSPECT_MAX_BYTES {
        return Err(format!("grok inspect --json printed more than {INSPECT_MAX_BYTES} bytes"));
    }
    let stdout = stdout.take();
    parse_plugin_names(&String::from_utf8_lossy(&stdout))
}

/// `.plugins[].name` of an inspect report (exact strings; non-string names skipped).
pub fn parse_plugin_names(stdout: &str) -> GrokPluginNamesResult {
    let parsed = json::parse(stdout).map_err(|_| "grok inspect --json did not print JSON".to_owned())?;
    let parsed = parsed.as_object().ok_or("grok inspect --json did not print an object")?;
    let Some(plugins) = parsed.get("plugins") else { return Ok(Vec::new()) };
    let plugins = plugins.as_array().ok_or("grok inspect --json: `plugins` is not an array")?;
    let names: IndexSet<&str> =
        plugins.iter().filter_map(|plugin| plugin.get("name")?.as_str()).filter(|name| !name.is_empty()).collect();
    Ok(names.into_iter().map(str::to_owned).collect())
}

// --- config.toml ---

/// The compat cells the profile config writes (all off except `claude.skills`).
const GROK_COMPAT_CELLS: [&str; 5] = ["skills", "rules", "agents", "mcps", "hooks"];

/// What the profile `config.toml` is made of. TOML tables, not JSON: a carried-over big integer is written back whole, a date as its
/// instant.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GrokProfileConfigInput {
    /// The global `config.toml`, parsed; filtered with `grok_runtime_config` here again.
    pub carried_over: TomlTable,
    /// `[mcp_servers.<name>]` tables, in Grok's own shape.
    pub mcp_servers: TomlTable,
    /// From [`grok_skill_ignore_list`].
    pub skills_ignore: Vec<String>,
    /// Exact names of every discovered plugin that is not the profile's.
    pub plugins_disabled: Vec<String>,
}

/// The profile config as TOML text (sub-tables as `[a.b]` sections, deeper ones inline): the carried-over runtime settings, then
/// `[cli] auto_update = false, use_leader = false` (other `cli` keys kept), the compat cells, `[skills] ignore`, `[plugins]
/// disabled` and `[mcp_servers]`. The recipe's keys win.
pub fn render_grok_profile_config_toml(input: &GrokProfileConfigInput) -> Result<String> {
    toml_patch::stringify_with(&grok_profile_config(input), PartialTomlFormat { inline_table_start: Some(2), ..Default::default() })
}

fn grok_profile_config(input: &GrokProfileConfigInput) -> TomlTable {
    let mut doc = grok_runtime_config(&input.carried_over);
    let mut cli = doc.get("cli").and_then(TomlValue::as_table).cloned().unwrap_or_default();
    cli.insert("auto_update", false);
    cli.insert("use_leader", false);
    doc.insert("cli", cli);
    let claude: TomlTable = GROK_COMPAT_CELLS.map(|cell| (cell, cell == "skills")).into_iter().collect();
    let cursor: TomlTable = GROK_COMPAT_CELLS.map(|cell| (cell, false)).into_iter().collect();
    doc.insert("compat", TomlTable::from_iter([("claude", claude), ("cursor", cursor)]));
    let strings = |list: &[String]| TomlValue::Array(list.iter().map(TomlValue::from).collect());
    doc.insert("skills", TomlTable::from_iter([("ignore", strings(&input.skills_ignore))]));
    doc.insert("plugins", TomlTable::from_iter([("disabled", strings(&input.plugins_disabled))]));
    if !input.mcp_servers.is_empty() {
        doc.insert("mcp_servers", structured_clone(&input.mcp_servers.clone().into()));
    }
    doc
}
