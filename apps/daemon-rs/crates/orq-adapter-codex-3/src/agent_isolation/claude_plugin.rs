//! Port of apps/daemon/src/agent-isolation/claude-plugin.ts
//!
//! Agent isolation: the Orquester-generated local Claude Code plugin that carries a profile's skills and commands (spec §6.1).
//!
//! A profile chat runs with `settingSources: ["project", "local"]`, so the user's `~/.claude/skills` and `commands` are not
//! loaded; the profile's own come in through the SDK `plugins` option as one local plugin:
//!
//! ```text
//! <dir>/.claude-plugin/plugin.json   { "name": <name>, … }
//! <dir>/skills/<skill>/SKILL.md      (+ the skill's other files)
//! <dir>/commands/<cmd>.md            (`git/pr` → commands/git/pr.md)
//! ```
//!
//! Claude Code 2.1.285 names a plugin skill `<plugin>:<skill directory>` and a plugin command `<plugin>:<sub>:<file stem>`
//! (subdirectories joined by `:`), read from the binary. The SDK `skills` allow-list matches an entry against a name exactly or as
//! a `:<entry>` suffix; the launcher passes the qualified ids returned here, which matter for commands: without them they vanish
//! from the model's listing.
use rt::Result;

/// A skill of [`ClaudeLocalPluginInput`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudePluginSkill {
    pub name: String,
    /// Holds a `SKILL.md`; it may itself be a symlink (followed). Symlinks inside are skipped.
    pub source_dir: String,
}

/// A command of [`ClaudeLocalPluginInput`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudePluginCommand {
    /// May carry one folder level (`git/pr`).
    pub name: String,
    /// The whole file, frontmatter included.
    pub markdown: String,
}

/// What [`generate_claude_local_plugin`] writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeLocalPluginInput {
    /// Where the plugin is written; replaced as a whole. Its parent is created.
    pub dir: String,
    /// The plugin name (and so the id prefix).
    pub name: String,
    pub description: Option<String>,
    pub skills: Vec<ClaudePluginSkill>,
    pub commands: Vec<ClaudePluginCommand>,
}

/// A written plugin.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeLocalPlugin {
    /// The plugin directory, for the SDK `plugins: [{ type: "local", path }]`.
    pub path: String,
    pub name: String,
    /// `<plugin>:<skill>`, in input order.
    pub skill_ids: Vec<String>,
    /// `<plugin>:<cmd>` (`git/pr` → `<plugin>:git:pr`), in input order.
    pub command_ids: Vec<String>,
    /// `skill_ids` then `command_ids`: what the launcher puts in the SDK `skills` list.
    pub allowlist: Vec<String>,
}

/// Writes the plugin (see the module header) into a staging directory beside `dir`, then swaps it into place, so a launch never
/// sees a half-written plugin. Fails on an invalid plugin, skill or command name, two items with the same id, or a skill source
/// without `SKILL.md`; nothing is replaced then.
pub async fn generate_claude_local_plugin(input: &ClaudeLocalPluginInput) -> Result<ClaudeLocalPlugin> {
    let _ = input;
    todo!()
}
