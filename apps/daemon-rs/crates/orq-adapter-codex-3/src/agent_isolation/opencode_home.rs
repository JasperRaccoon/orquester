//! Port of apps/daemon/src/agent-isolation/opencode-home.ts
//!
//! Agent isolation: OpenCode's `$HOME/.opencode`.
//!
//! Verified with OpenCode 1.18.34 (its bundled source and the real binary):
//! - Its config dirs are `$XDG_CONFIG_HOME/opencode`, the project's `.opencode` dirs, `<home>/.opencode` and
//!   `OPENCODE_CONFIG_DIR`. `<home>` is `process.env.OPENCODE_TEST_HOME ?? os.homedir()`, so neither `XDG_CONFIG_HOME` nor
//!   `OPENCODE_CONFIG_DIR` keeps `~/.opencode` (its `opencode.json[c]`, MCP servers, commands, agents, plugins…) out.
//! - `OPENCODE_TEST_HOME` (undocumented, a test hook) moves only that `<home>`: the XDG dirs (auth and the session DB under
//!   `XDG_DATA_HOME`), `{file:~/…}` and the `permission` `~`/`$HOME` expansion keep using the real HOME. It also moves the
//!   `~/.claude/CLAUDE.md` fallback and the `~/.claude` / `~/.agents` skill scans, which a profile server switches off anyway.
//!
//! Being undocumented, the variable is probed against the installed binary ([`probe_opencode_test_home`]) and a caller refuses a
//! profile launch when `~/.opencode` holds config ([`opencode_home_config_items`]) and the probe did not prove the override
//! effective.
use super::cli_output::cli_output;
use orq_agent_host_session_tools_1::agent_host::support::spawn::SpawnProviderChildOptions;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::path::join;
use rt::sort::sort;
use rt::{Env, Result, json};
use serde_json::Value;

/// The variable that moves the home OpenCode reads `.opencode` from (OpenCode 1.18.34).
pub const OPENCODE_TEST_HOME_ENV: &str = "OPENCODE_TEST_HOME";

/// The config files OpenCode reads from a `.opencode` dir.
pub const OPENCODE_HOME_CONFIG_FILES: [&str; 2] = ["opencode.json", "opencode.jsonc"];

/// The item dirs OpenCode scans in every config dir (`{agent,agents}/**`, `{tool,tools}/*`, …).
pub const OPENCODE_HOME_ITEM_DIRS: [&str; 12] =
    ["agent", "agents", "command", "commands", "mode", "modes", "plugin", "plugins", "skill", "skills", "tool", "tools"];

/// What `<home>/.opencode` holds that OpenCode would load as config: each config file that exists (a dangling link does not) and
/// each item dir with at least one entry (`"command/"`), sorted. `bin/`, `package.json`, `node_modules/` and the like (written by
/// OpenCode or its installer) are not config. Empty when the directory is missing.
pub async fn opencode_home_config_items(home: &str) -> Vec<String> {
    let dir = join(&[home, ".opencode"]);
    let mut out = Vec::new();
    for name in OPENCODE_HOME_CONFIG_FILES {
        if fs::stat(&join(&[&dir, name])).await.is_ok_and(|st| st.is_file()) {
            out.push(name.to_owned());
        }
    }
    for name in OPENCODE_HOME_ITEM_DIRS {
        // An error: missing, not a directory, or dangling.
        if fs::readdir(&join(&[&dir, name])).await.is_ok_and(|entries| !entries.is_empty()) {
            out.push(format!("{name}/"));
        }
    }
    sort(&mut out);
    out
}

/// Whether the installed OpenCode honours [`OPENCODE_TEST_HOME_ENV`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpencodeTestHomeProbe {
    /// `{ effective: true }`.
    Effective,
    /// `{ effective: false, reason }`.
    Ineffective { reason: String },
}

impl OpencodeTestHomeProbe {
    /// `probe.effective`.
    pub fn effective(&self) -> bool {
        matches!(self, Self::Effective)
    }
    /// `probe.reason`.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Effective => None,
            Self::Ineffective { reason } => Some(reason),
        }
    }
}

const DEFAULT_PROBE_TIMEOUT_MS: i64 = 60_000;
const CANARY: &str = "orquester-test-home-canary";
/// A closed port: OpenCode's plugin-dependency install fails at once, offline.
const CLOSED_REGISTRY: &str = "http://127.0.0.1:9/";

/// What [`probe_opencode_test_home`] runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeOpencodeTestHomeOptions {
    pub opencode_bin: String,
    /// Created, then removed.
    pub scratch_dir: String,
    /// Prepended to `debug config` (a test runs a fake through `node`).
    pub args: Vec<String>,
    /// 60 s by default.
    pub timeout_ms: Option<i64>,
}

/// Proves, against the given binary, that `OPENCODE_TEST_HOME` keeps `$HOME/.opencode` out. In `scratch_dir` a fake HOME gets
/// `.opencode/command/<canary>.md`; two `opencode debug config` runs follow, sandboxed (temp XDG dirs, no sign-in, no network
/// registry): the control (no override) must list the canary command, the override run (the variable pointed at an empty dir) must
/// not. Anything else (a failure, a deadline, output that is not JSON, a control without the canary) is `Ineffective`.
pub async fn probe_opencode_test_home(options: ProbeOpencodeTestHomeOptions) -> OpencodeTestHomeProbe {
    let scratch_dir = options.scratch_dir.clone();
    let probe = match run_probe(options).await {
        Ok(None) => OpencodeTestHomeProbe::Effective,
        Ok(Some(reason)) => OpencodeTestHomeProbe::Ineffective { reason },
        Err(error) => OpencodeTestHomeProbe::Ineffective { reason: format!("the probe failed: {}", error.message()) },
    };
    let _ = fs::rm(&scratch_dir, RmOptions::RECURSIVE_FORCE.max_retries(5)).await;
    probe
}

/// Why the variable is not effective, `None` when it is.
async fn run_probe(options: ProbeOpencodeTestHomeOptions) -> Result<Option<String>> {
    let ProbeOpencodeTestHomeOptions { opencode_bin, scratch_dir, args, timeout_ms } = options;
    let home = join(&[&scratch_dir, "home"]);
    let empty = join(&[&scratch_dir, "empty"]);
    fs::mkdir(&join(&[&home, ".opencode", "command"]), MkdirOptions::RECURSIVE.mode(0o700)).await?;
    fs::mkdir(&empty, MkdirOptions::RECURSIVE.mode(0o700)).await?;
    fs::write_file(&join(&[&home, ".opencode", "command", &format!("{CANARY}.md")]), "---\ndescription: canary\n---\ncanary\n").await?;
    let path = rt::env::get("PATH").unwrap_or_default();
    let run = |label: &str, extra: Option<(&str, &str)>| {
        let base = join(&[&scratch_dir, label]);
        let env: Env = [
            ("PATH", path.as_str()),
            ("HOME", &home),
            ("TMPDIR", &scratch_dir),
            ("XDG_CONFIG_HOME", &join(&[&base, "config"])),
            ("XDG_DATA_HOME", &join(&[&base, "data"])),
            ("XDG_CACHE_HOME", &join(&[&base, "cache"])),
            ("XDG_STATE_HOME", &join(&[&base, "state"])),
            ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
            ("OPENCODE_DISABLE_MODELS_FETCH", "1"),
            ("OPENCODE_DISABLE_DEFAULT_PLUGINS", "1"),
            ("OPENCODE_PURE", "1"),
            ("BUN_CONFIG_REGISTRY", CLOSED_REGISTRY),
            ("npm_config_registry", CLOSED_REGISTRY),
        ]
        .into_iter()
        .chain(extra)
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        let args = args.iter().cloned().chain(["debug".to_owned(), "config".to_owned()]).collect();
        rt::spawn(debug_config_commands(
            SpawnProviderChildOptions { command: opencode_bin.clone(), args, env, cwd: empty.clone(), kill_grace_ms: None },
            timeout_ms.unwrap_or(DEFAULT_PROBE_TIMEOUT_MS),
        ))
    };
    let (control, overridden) = (run("control", None), run("override", Some((OPENCODE_TEST_HOME_ENV, &empty))));
    let (control, overridden) = (control.await, overridden.await);
    let control = match control {
        Ok(commands) => commands,
        Err(error) => return Ok(Some(error)),
    };
    let overridden = match overridden {
        Ok(commands) => commands,
        Err(error) => return Ok(Some(error)),
    };
    if !control.iter().any(|command| command == CANARY) {
        return Ok(Some("the probe's control run did not load ~/.opencode, so the probe cannot tell".into()));
    }
    if overridden.iter().any(|command| command == CANARY) {
        return Ok(Some(format!("OpenCode still loads ~/.opencode with {OPENCODE_TEST_HOME_ENV} set")));
    }
    Ok(None)
}

/// `opencode debug config` → the keys of its `command` object, or the error's text.
async fn debug_config_commands(options: SpawnProviderChildOptions, timeout_ms: i64) -> std::result::Result<Vec<String>, String> {
    let output = cli_output(options, "opencode debug config", timeout_ms).await?;
    let parsed = json::parse(&output).map_err(|_| "opencode debug config did not print JSON".to_owned())?;
    Ok(match parsed.get("command") {
        Some(Value::Object(command)) => command.keys().cloned().collect(),
        Some(Value::Array(command)) => (0..command.len()).map(|index| index.to_string()).collect(),
        _ => Vec::new(),
    })
}

#[cfg(test)]
#[path = "opencode_home_test.rs"]
mod opencode_home_test;
