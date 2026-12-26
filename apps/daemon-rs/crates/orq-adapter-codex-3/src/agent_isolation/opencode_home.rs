//! Port of apps/daemon/src/agent-isolation/opencode-home.ts
//!
//! Agent isolation: OpenCode's `$HOME/.opencode` (spec §6.4, §12).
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
    let _ = home;
    todo!()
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

/// What [`probe_opencode_test_home`] runs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeOpencodeTestHomeOptions {
    pub opencode_bin: String,
    /// Created, then removed.
    pub scratch_dir: String,
    /// Prepended to `debug config` (a test runs a fake through `node`).
    pub args: Vec<String>,
    /// PATH for the runs; the daemon's by default.
    pub path: Option<String>,
    /// 60 s by default.
    pub timeout_ms: Option<i64>,
}

/// Proves, against the given binary, that `OPENCODE_TEST_HOME` keeps `$HOME/.opencode` out. In `scratch_dir` a fake HOME gets
/// `.opencode/command/<canary>.md`; two `opencode debug config` runs follow, sandboxed (temp XDG dirs, no sign-in, no network
/// registry): the control (no override) must list the canary command, the override run (the variable pointed at an empty dir) must
/// not. Anything else (a failure, a deadline, output that is not JSON, a control without the canary) is `Ineffective`.
pub async fn probe_opencode_test_home(options: ProbeOpencodeTestHomeOptions) -> OpencodeTestHomeProbe {
    let _ = options;
    todo!()
}
