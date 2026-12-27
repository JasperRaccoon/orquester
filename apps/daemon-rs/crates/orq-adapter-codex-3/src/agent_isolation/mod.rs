//! Port of apps/daemon/src/agent-isolation/index.ts
//!
//! Agent isolation: per-agent, profile-agnostic primitives for preparing an Agent Profile chat (spec §6). Plain inputs and
//! outputs. `claude-names.ts` is in `orq-agent-isolation-1`.
pub mod claude_plugin;
pub mod codex_seed;
pub mod grok;
pub mod opencode_home;
pub mod runtime_settings;
pub mod xdg_shadow;

pub use claude_plugin::{ClaudeLocalPlugin, ClaudeLocalPluginInput, ClaudePluginCommand, ClaudePluginSkill, generate_claude_local_plugin};
pub use codex_seed::{CODEX_STATE_DB_FILE, SeedCodexHomeOptions, SeedCodexHomeResult, codex_state_db_present, seed_codex_home};
pub use grok::{
    GROK_AUTH_PATH_ENV, GROK_PROFILE_ENV, GROK_USER_SKILL_ROOTS, GrokDiscoveredPluginNamesOptions, GrokPluginNamesResult,
    GrokProfileConfigInput, GrokSkillIgnoreListOptions, grok_discovered_plugin_names, grok_skill_ignore_list, parse_plugin_names,
    render_grok_profile_config_toml,
};
pub use opencode_home::{
    OPENCODE_HOME_CONFIG_FILES, OPENCODE_HOME_ITEM_DIRS, OPENCODE_TEST_HOME_ENV, OpencodeTestHomeProbe, ProbeOpencodeTestHomeOptions,
    opencode_home_config_items, probe_opencode_test_home,
};
pub use runtime_settings::{claude_runtime_settings, codex_runtime_config, grok_runtime_config, opencode_runtime_config};
pub use xdg_shadow::{BuildXdgConfigShadowOptions, XdgShadowResult, build_xdg_config_shadow};
