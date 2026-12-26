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
use orq_agent_isolation_1::agent_isolation::claude_names::claude_plugin_skill_name;
use orq_agent_profile_infra_1::agent_profile::infra::tree::{CopyTreeOptions, copy_tree};
use orq_api_5::api_pkg::agent_profile::{is_valid_command_name, is_valid_skill_name};
use rt::crypto::random_hex;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::stringify_pretty;
use rt::path::{dirname, join};
use rt::{Error, Result};
use serde_json::json;
use std::collections::HashSet;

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
    // Claude's plugin-name rule (no `@`, `:`, whitespace or separators), kept to a plain slug.
    if !rt::re!(r"^[A-Za-z0-9][A-Za-z0-9._-]*$").test(&input.name) {
        return Err(Error::new(format!("\"{}\" is not a valid Claude plugin name.", input.name)));
    }
    let mut ids: HashSet<String> = HashSet::new();
    let mut claim = |id: String| -> Result<String> {
        if !ids.insert(id.clone()) {
            return Err(Error::new(format!("Two items of the plugin would both be named \"{id}\".")));
        }
        Ok(id)
    };
    let mut skill_ids = Vec::new();
    for skill in &input.skills {
        if !is_valid_skill_name(&skill.name) {
            return Err(Error::new(format!("\"{}\" is not a valid skill name.", skill.name)));
        }
        skill_ids.push(claim(claude_plugin_skill_name(&input.name, &skill.name, None))?);
    }
    let mut command_ids = Vec::new();
    for command in &input.commands {
        if !is_valid_command_name(&command.name) {
            return Err(Error::new(format!("\"{}\" is not a valid command name.", command.name)));
        }
        command_ids.push(claim(format!("{}:{}", input.name, command.name.replace('/', ":")))?);
    }
    for skill in &input.skills {
        let skill_file = join(&[&skill.source_dir, "SKILL.md"]);
        if !fs::stat(&skill_file).await.is_ok_and(|st| st.is_file()) {
            return Err(Error::new(format!("The skill \"{}\" has no SKILL.md in {}.", skill.name, skill.source_dir)));
        }
    }

    let tag = random_hex(6);
    let staging = format!("{}.staging-{tag}", input.dir);
    fs::mkdir(&dirname(&input.dir), MkdirOptions::RECURSIVE).await?;
    if let Err(error) = write_plugin(input, &staging, &tag).await {
        fs::rm(&staging, RmOptions::RECURSIVE_FORCE).await?;
        return Err(error);
    }
    let allowlist = skill_ids.iter().chain(&command_ids).cloned().collect();
    Ok(ClaudeLocalPlugin { path: input.dir.clone(), name: input.name.clone(), skill_ids, command_ids, allowlist })
}

async fn write_plugin(input: &ClaudeLocalPluginInput, staging: &str, tag: &str) -> Result<()> {
    fs::mkdir(&join(&[staging, ".claude-plugin"]), MkdirOptions::RECURSIVE.mode(0o700)).await?;
    let manifest = json!({
        "name": input.name,
        "version": "1.0.0",
        "description": input.description.as_deref().unwrap_or("Generated by Orquester for an Agent Profile."),
        "author": { "name": "Orquester" }
    });
    fs::write_file(&join(&[staging, ".claude-plugin", "plugin.json"]), format!("{}\n", stringify_pretty(&manifest, 2))).await?;
    if !input.skills.is_empty() {
        fs::mkdir(&join(&[staging, "skills"]), MkdirOptions::new()).await?;
        for skill in &input.skills {
            copy_tree(&skill.source_dir, &join(&[staging, "skills", &skill.name]), CopyTreeOptions { refuse_symlinks: false }).await?;
        }
    }
    for command in &input.commands {
        let file = join(&[staging, "commands", &format!("{}.md", command.name)]);
        fs::mkdir(&dirname(&file), MkdirOptions::RECURSIVE).await?;
        fs::write_file(&file, &command.markdown).await?;
    }
    swap_into_place(staging, &input.dir, tag).await
}

/// Moves the old `dir` aside, `staging` in, then drops the old one.
async fn swap_into_place(staging: &str, dir: &str, tag: &str) -> Result<()> {
    if fs::lstat(dir).await.is_err() {
        return fs::rename(staging, dir).await;
    }
    let old = format!("{dir}.old-{tag}");
    fs::rename(dir, &old).await?;
    if let Err(error) = fs::rename(staging, dir).await {
        let _ = fs::rename(&old, dir).await;
        return Err(error);
    }
    fs::rm(&old, RmOptions::RECURSIVE_FORCE).await
}

#[cfg(test)]
#[path = "claude_plugin_test.rs"]
mod claude_plugin_test;
