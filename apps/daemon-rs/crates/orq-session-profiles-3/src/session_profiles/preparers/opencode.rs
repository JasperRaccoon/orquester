//! Port of apps/daemon/src/session-profiles/preparers/opencode.ts
//!
//! Agent Profiles, OpenCode's preparer and launch contribution (spec §6.0, §6.4). OpenCode has no managed accounts and `opencode serve` reads
//! its config once, at start, so a profile chat runs on its own keyed server of the project (`agent_host/adapters/opencode/server.rs`) whose env
//! points at this prepared (version) directory:
//!
//! ```text
//! opencode/                 OPENCODE_CONFIG_DIR (manifest/opencode.rs has the section)
//!   opencode.json           §6.0: the Global config.json + opencode.json + opencode.jsonc merged as OpenCode merges them, minus the item keys
//!                           (opencode_runtime_config), plus the profile's mcp, skills.paths = the REPO's .claude/skills and .agents/skills
//!                           (the two disable flags drop them with the user ones) and, when built-ins are hidden, permission.skill denying
//!                           customize-opencode. SECRETS: 0600.
//!   AGENTS.md               the profile's instructions, ALWAYS written (empty without any): OpenCode takes the first existing of
//!                           <config dir>/AGENTS.md and ~/.claude/CLAUDE.md as THE global instruction file and skips an empty one, so the
//!                           user's CLAUDE.md never loads; the launch refuses a version without it
//!   skills/<name>/          the profile's skills
//!   commands/<name>.md      the profile's commands (git/pr → commands/git/pr.md)
//!   plugin/                 every top-level *.js/*.ts/*.mjs of each profile plugin's cache, plus Orquester's orquester-status.js (its only
//!                           copy this server loads: the real ~/.config/opencode is never read)
//! xdg/                      XDG_CONFIG_HOME: a symlink to every entry of the real ~/.config EXCEPT opencode (build_xdg_config_shadow), so gh,
//!                           git and the like keep their config while the global OpenCode dir is never read
//! home/                     OPENCODE_TEST_HOME: empty. OpenCode reads <home>/.opencode as a config dir whatever the two dirs above say; <home>
//!                           is this variable or else the real HOME (agent_isolation/opencode_home.rs)
//! ```
//!
//! `$HOME/.opencode`. The variable is undocumented, so preparation probes the CLI binary (`probe_opencode_test_home`, once per binary) and
//! records `testHome.verified`. Unproven, a user `~/.opencode` holding config refuses preparation AND every launch (it may appear later).
//!
//! WRITABLE CONFIG DIR. OpenCode writes `.gitignore`, `package.json`, `bun.lock` and `node_modules/` into every config dir it loads, here
//! `opencode/` and the shadow's own `xdg/opencode/`. Both are real, Orquester-owned directories inside the version dir: the PATH CONTRACT lets
//! the CLI running in a version write there, the lifecycle never hashes a version's content, and they go with the version when the GC collects
//! it. Nothing of the profile is ever written into them by OpenCode.
//!
//! SHADOW TIMING. The shadow is built at preparation (so a version is complete on its own: the host may launch the persisted `launch.json` when
//! the daemon cannot be asked) AND refreshed by [`opencode_launch_contribution`] at every launch, because the real `~/.config` gains and loses
//! entries without any profile change. The refresh only adds, retargets or removes the shadow's own symlinks (atomic per link), the one
//! launch-time write into a published version; it never touches `opencode/`, a real entry a tool created in the shadow, or the real `~/.config`.
//!
//! LAUNCH. `serverPool { key: "profile:<profileId>:<version dir>", env: {XDG_CONFIG_HOME, OPENCODE_CONFIG_DIR, OPENCODE_DISABLE_EXTERNAL_SKILLS=1,
//! OPENCODE_DISABLE_CLAUDE_CODE_SKILLS=1, OPENCODE_TEST_HOME}, unsetEnv: [OPENCODE_CONFIG] }`: a new version is a new key, so an edited profile
//! starts a new server at the thread's next start and the old one closes once idle. `XDG_DATA_HOME` (auth and the session DB, shared with
//! Global) and Orquester's `OPENCODE_CONFIG_CONTENT` (loaded LAST by OpenCode, so it still wins) are left as they are; nothing goes into the
//! thread's own `launchEnv`, which OpenCode's shared servers do not read.
//!
//! Project instructions load as in Global (verified on 1.18.34): the repo's `AGENTS.md`, else its `CLAUDE.md`. OpenCode 1.18.34 reads no project
//! `.mcp.json` in Global or here.
use crate::session_profiles::launch::{ProfileLaunchContext, ProfileLaunchContribution};
use crate::session_profiles::manifest::PreparedSections;
use crate::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareInputsContext, SessionProfilePreparer};
use async_trait::async_trait;
use orq_agent_profile_adapters_1::agent_profile::adapters::opencode::config::CONFIG_FILE_NAMES;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_root_1::agent_hooks::open_code_status_plugin_source;
use orq_session_profiles_1::session_profiles::manifest::opencode::OpenCodePreparedSection;
use rt::json::{Map, Value};
use rt::path::join;
use std::sync::LazyLock;

/// The pool key of a prepared version (lives with the manifest section: the agent host reads it too).
pub use orq_session_profiles_1::session_profiles::manifest::opencode::opencode_profile_pool_key;

/// Bump the leading number when the prepared output changes for the same inputs. The suffix follows the status plugin's source, so a new plugin
/// re-prepares every OpenCode profile.
static OPENCODE_PREPARER_VERSION: LazyLock<String> =
    LazyLock::new(|| format!("3.{}", rt::str16::slice(&rt::crypto::sha256_hex(open_code_status_plugin_source()), 0, 8)));

/// `permission` (`None`: undefined) with `skill` rules denying `hidden` added LAST (OpenCode's last matching rule wins).
pub fn with_skills_denied(permission: Option<&Value>, hidden: &[impl AsRef<str>]) -> Map<String, Value> {
    todo!()
}

/// The refusal when `<home>/.opencode` holds config a profile server would load: OpenCode reads it whatever XDG_CONFIG_HOME /
/// OPENCODE_CONFIG_DIR say, and the override is not proven.
pub fn opencode_home_leak_message(home: &str, items: &[impl AsRef<str>], reason: &str) -> String {
    todo!()
}

/// TS `opencodePreparer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct OpencodePreparer;

#[async_trait(?Send)]
impl SessionProfilePreparer for OpencodePreparer {
    fn agent(&self) -> SessionProfileAgentId {
        SessionProfileAgentId::Opencode
    }
    fn per_account(&self) -> bool {
        false
    }
    fn version(&self) -> String {
        OPENCODE_PREPARER_VERSION.clone()
    }
    fn inputs(&self, ctx: &SessionProfilePrepareInputsContext) -> Vec<String> {
        CONFIG_FILE_NAMES.iter().map(|name| join(&[&ctx.system_homes.opencode_dir, name.as_str()])).collect()
    }
    async fn prepare(&self, ctx: &SessionProfilePrepareContext) -> rt::Result<PreparedSections> {
        todo!()
    }
}

/// The launch contribution (`../launch.rs`): refresh the version's shadow of the real `~/.config` (the launcher env's `XDG_CONFIG_HOME` when it
/// names one: that is the config home a Global server of this launch reads), then name the version's keyed server. An error (→
/// `PROFILE_NOT_READY`) when the shadow cannot be refreshed.
pub async fn opencode_launch_contribution(ctx: &ProfileLaunchContext<OpenCodePreparedSection>) -> rt::Result<ProfileLaunchContribution> {
    todo!()
}
