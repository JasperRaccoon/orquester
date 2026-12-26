//! Port of apps/daemon/src/agent-host/adapters/claude/skills.ts
//!
//! Claude adapter: skill discovery (spec §4.6.2, §4.6.4, §4.6.8).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Drivers/ClaudeSkills.ts`, with T3's `yaml` dependency replaced by a
//! line-scanner over the frontmatter keys this file actually reads.
//!
//! Claude Code loads skills from `<CLAUDE_CONFIG_DIR>/skills` (user scope), `<cwd>/.claude/skills` (project scope) and each enabled
//! installed plugin (`plugin:skill`), one directory per skill with a `SKILL.md` carrying YAML frontmatter. The user root wins on a name
//! collision, matching the CLI. `.agents/skills` is a Codex location and is deliberately NOT scanned: verified against the CLI, a
//! skill that lives only there is answered with `Unknown command`.
//!
//! The Agent SDK's init handshake reports a skill as a bare command name with no path, and the path is what a source badge, an enabled
//! state and the invocability flags need, which is why the snapshot scans disk instead.
use indexmap::{IndexMap, IndexSet};
use orq_api_agent_chat_13::api_pkg::agent_chat::Skill;

/// Claude Code accepts the YAML 1.1 boolean spellings (`yes`/`no`, `on`/`off`, `1`/`0`). Verified against the CLI by T3: a skill
/// carrying `user-invocable: no` is absent from its published slash commands, so a strict `=== false` would offer a command the CLI
/// rejects.
pub fn parse_frontmatter_boolean(value: &str) -> Option<bool> {
    todo!()
}

/// What one `skillOverrides` entry does to its skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkillOverride {
    pub enabled: bool,
    pub user_invocation_only: bool,
}

/// The `skillOverrides` map of one settings file, by skill name, or `None` when the file has no readable map. The CLI validates the
/// whole map, not each entry: one entry with an unknown value drops every override in that file, and so it does here.
pub fn read_skill_overrides_from_settings(contents: &str) -> Option<IndexMap<String, SkillOverride>> {
    todo!()
}

/// The `enabledPlugins` map of one settings file: `Some(true)`/`Some(false)` for a plugin the file switches on or off, `None` for an
/// extended value (an object), which replaces a lower-precedence value without enabling the plugin here. The whole answer is `None`
/// when the file has no readable map.
pub fn read_enabled_plugins_from_settings(contents: &str) -> Option<IndexMap<String, Option<bool>>> {
    todo!()
}

/// What [`discover_claude_skills`] scans.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiscoverClaudeSkillsInput {
    /// The absolute `CLAUDE_CONFIG_DIR` the spawned CLI will see.
    pub config_dir: String,
    pub cwd: Option<String>,
    /// The `CLAUDE_CODE_PLUGIN_CACHE_DIR` the spawned CLI will see, when set.
    pub plugin_cache_dir: Option<String>,
    /// The plugins whose skills are listed. `None`: the account's installed plugins its settings enable (a Global chat). A list:
    /// exactly the plugins at these directories, as an Agent Profile chat loads its own plugins by path and switches every installed
    /// one off.
    pub plugin_dirs: Option<Vec<String>>,
}

/// Enumerate Claude Code skills from the config dir, the workspace `.claude/skills` and the enabled plugins, sorted by name. Discovery
/// is best-effort and never fails: unreadable roots, malformed plugin registries or manifests and malformed skill entries are skipped
/// so a broken skill never degrades the snapshot. Roots are listed highest precedence first and the first hit for a name wins,
/// matching Claude Code. A skill's identity is its **directory name**, not the frontmatter `name`: the CLI publishes `probe-alias/` as
/// `probe-alias` even when its frontmatter says otherwise, and only `skillOverrides["probe-alias"]` switches it off. A plugin's skills
/// are `<plugin>:<directory>`.
pub async fn discover_claude_skills(input: DiscoverClaudeSkillsInput) -> Vec<Skill> {
    todo!()
}

/// The skills of plugins at these directories alone: an Agent Profile's Claude plugins, for its composer before a session reports its
/// own. Never fails, as [`discover_claude_skills`].
pub async fn discover_claude_plugin_skills(plugin_dirs: &[String]) -> Vec<Skill> {
    todo!()
}

/// The set handed to the dispatcher (§4.6.4): disabled and agent-reserved skills are excluded, so a rewritten `/name` can never be one
/// the CLI would answer with a notice.
pub fn dispatchable_skill_names(skills: &[Skill]) -> IndexSet<String> {
    skills.iter().filter(|skill| skill.enabled && skill.user_invocable != Some(false)).map(|skill| skill.name.clone()).collect()
}
