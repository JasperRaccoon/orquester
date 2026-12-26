//! Port of apps/daemon/src/agent-isolation/claude-names.ts
//!
//! Agent isolation: what Claude Code calls the skills, commands, plugins and project MCP servers it finds on disk (spec §6.1). A
//! profile chat passes the SDK `skills` allow-list, which hides every skill or command NOT on it from the model, so the launcher must
//! name everything a profile chat is meant to keep: the profile's plugins' entries and the project's own `.claude/` skills and
//! commands. And it runs with `strictMcpConfig`, which drops the project's `.mcp.json` and every plugin's MCP servers, so those are
//! read here and passed back explicitly.
//!
//! Rules observed on Claude Code 2.1.285 with no model call (SDK `getContextUsage()` / `supportedCommands()` / `mcpServerStatus()`),
//! the skill names re-checked on 2.1.307 against the `skills` allow-list itself:
//! - A skill folder's name (what the allow-list matches) is its DIRECTORY name; its frontmatter `name` is only what
//!   `getContextUsage()` and `supportedCommands()` display (an allow-list naming it hides the skill). A plugin's skills follow
//!   [`claude_plugin_skill_name`], under the plugin's name ([`claude_plugin_name_of`]).
//! - A command is its file stem, subdirectories joined by `:` (`git/x.md` → `git:x`); a plugin's is `<plugin>:<that>`.
//! - A plugin's `plugin.json` `skills` paths ADD to `skills/`; its `commands` paths REPLACE `commands/` (a file path is one command
//!   named by its stem).
//! - Project skills and commands come from `.claude/` of the cwd and every ancestor below the user's home (the home itself is the
//!   user scope).
//! - Project `.mcp.json` files are read from the cwd up to `/` (the home included); the nearest definition of a name wins. In an SDK
//!   session they load without an approval prompt, minus `disabledMcpjsonServers`.
//!
//! Where the files are read: this machine by default (`fs: None`). A box project's files live in its box (the host directory is an
//! empty stub), so the project walks ([`claude_project_entry_names`], [`claude_project_mcp_servers`], and [`read_json_object`] of a
//! project file) take the box's `ProjectFs` (host paths in, mapped to box paths) for those.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    ProjectFs, ProjectFsBoundedReadOptions, ProjectFsDirEntry, ProjectFsStat, ProjectFsStatOptions,
};
use rt::Result;
use rt::json::{Map, Value};
use rt::stream::Bytes;

/// TS `Record<string, unknown>`: a JSON object.
pub type Doc = Map<String, Value>;

/// The reads this module makes, against HOST paths: this machine's files, or a box project's. TS `Pick<ProjectFs, "stat" | "readdir" |
/// "read">`: every [`ProjectFs`] is one, and a test double needs only these three.
#[async_trait(?Send)]
pub trait ClaudeNamesFs {
    /// `None` when nothing is there.
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>>;
    /// The entries of a directory.
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>>;
    /// At most `options.length` bytes of a file.
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes>;
}

#[async_trait(?Send)]
impl<T: ProjectFs + ?Sized> ClaudeNamesFs for T {
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        ProjectFs::stat(self, path, options).await
    }
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        ProjectFs::readdir(self, path).await
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        ProjectFs::read(self, path, options).await
    }
}

/// A JSON object file, or `None` when it is missing, unreadable or not an object. `fs`: this machine's files when `None`.
pub async fn read_json_object(file: &str, fs: Option<&dyn ClaudeNamesFs>) -> Option<Doc> {
    todo!()
}

/// Whether `value` is a JSON object; [`Value::as_object`] is the narrowing the TS type guard gives.
pub fn is_plain_object(value: &Value) -> bool {
    value.is_object()
}

/// Claude Code refuses to load a plugin whose name is empty or holds `@`, `:`, whitespace, a path separator or an invisible/control
/// character (its manifest validation). Dots are fine: `my.plugin:skill` loads and dispatches as written.
pub fn is_valid_claude_plugin_name(name: &str) -> bool {
    todo!()
}

/// The name Claude Code loads a plugin under: its manifest's `name`, else `fallback` (the directory's name for a plugin loaded by
/// path, i.e. a profile's copy `plugins/<itemId>`; the registry id's plugin part for an installed one). `None` when that name is one
/// the CLI refuses ([`is_valid_claude_plugin_name`]): the plugin does not load, so it names nothing.
pub fn claude_plugin_name_of(manifest: Option<&Doc>, fallback: &str) -> Option<String> {
    todo!()
}

/// A plugin skill's name as Claude Code's loader gives it (2.1.278 and 2.1.307 alike), the one the `skills` allow-list matches and
/// `/name` dispatches: `<plugin>:<entry>`, where `entry` is
/// - a skill FOLDER's directory name (its frontmatter `name` is display only); or
/// - for a skill root that is itself one `SKILL.md` (a declared path, the plugin root), its frontmatter `name` (`declared_name`) minus
///   a `<plugin>:` prefix, else its directory name;
///
/// every character outside `[a-zA-Z0-9_-]` replaced by `-`. The plugin name is kept as written.
pub fn claude_plugin_skill_name(plugin_name: &str, directory_name: &str, declared_name: Option<&str>) -> String {
    todo!()
}

/// The skill folders directly under `root` (symlinked directories followed), by directory name.
pub async fn claude_skill_names_in(root: &str, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    todo!()
}

/// Every `*.md` under `root`, at any depth (symlinks followed), as Claude names the command. `depth_limit`: 8 when `None`.
pub async fn claude_command_names_in(root: &str, depth_limit: Option<i64>, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    todo!()
}

/// A plugin's `.claude-plugin/plugin.json` (empty when missing or unreadable).
pub async fn read_claude_plugin_manifest(root: &str) -> Doc {
    todo!()
}

/// Every skill and command id of the plugin at `root` (`<plugin>:<entry>`), in the order Claude lists them: commands, then skills.
/// What the `skills` allow-list must carry for the plugin to keep them. `manifest`: read from `root` when `None`.
pub async fn claude_plugin_entry_ids(root: &str, plugin_name: &str, manifest: Option<&Doc>) -> Vec<String> {
    todo!()
}

/// The project's own skill and command names, as Claude would list them for a session in `cwd`: `.claude/skills` and
/// `.claude/commands` of `cwd` and each ancestor, stopping BELOW `home` (whose `.claude` is the user scope). `fs`: where the project's
/// files are (a box project's box).
pub async fn claude_project_entry_names(cwd: &str, home: &str, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    todo!()
}

/// The servers of every `.mcp.json` from `cwd` up to `/`, the nearest definition of a name winning: what a Global chat loads as
/// project scope. `fs`: where the project's files are (a box project's box).
pub async fn claude_project_mcp_servers(cwd: &str, fs: Option<&dyn ClaudeNamesFs>) -> IndexMap<String, Doc> {
    todo!()
}

/// `{ mcpServers: { … } }` (or a bare map) → its object-valued entries.
pub fn mcp_servers_of(doc: Option<&Doc>) -> IndexMap<String, Doc> {
    todo!()
}

/// `installed_plugins.json`'s plugin ids (`name@marketplace`) under a Claude config dir.
pub async fn claude_installed_plugin_ids(config_dir: &str) -> Vec<String> {
    todo!()
}
