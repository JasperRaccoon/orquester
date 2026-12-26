//! Port of apps/daemon/src/agent-profile/adapters/opencode/scan.ts
//!
//! The file-backed things OpenCode 1.18 discovers, found the way it globs them (symlinks followed, at any depth):
//!
//! - skills: `{skill,skills}/**/SKILL.md` under `~/.config/opencode`, and `skills/**/SKILL.md` (dot files included) under `~/.claude` and
//!   `~/.agents`. A skill is known by its frontmatter `name`, not its folder.
//! - commands: `{command,commands}/**/*.md` (dot files included); the name is the path under that folder without `.md` (`git/pr`).
//! - plugin files: `{plugin,plugins}/*.{js,ts}` (dot files included).
use orq_agent_profile_infra_2::agent_profile::infra::{Frontmatter, FrontmatterYamlOptions, MarkdownDocument};

/// How OpenCode reads a markdown file's frontmatter: gray-matter, i.e. js-yaml 3 (YAML 1.1).
pub const OPENCODE_YAML: FrontmatterYamlOptions = FrontmatterYamlOptions::V1_1;

/// Deepest folder level searched below a root; far past any real layout, short of a runaway tree.
const MAX_DEPTH: usize = 8;
/// Most matches one root answers.
const MAX_MATCHES: usize = 2000;
const SKIP_DIRS: &[&str] = &["node_modules", ".git"];

/// A markdown file as OpenCode reads it: YAML 1.1 frontmatter and, when that does not parse, OpenCode's own retry after its
/// `fallbackSanitization`. Fails with the first parse's error when both fail. `yaml` is [`OPENCODE_YAML`] (TS's default) but for a file another
/// agent wrote.
pub fn parse_open_code_document(text: &str, yaml: FrontmatterYamlOptions) -> rt::Result<MarkdownDocument> {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct FoundSkill {
    /// The frontmatter `name` (OpenCode's key), else the folder name.
    pub name: String,
    /// Whether the frontmatter carries a string `name` (OpenCode skips a skill without one).
    pub named: bool,
    pub dir: String,
    pub skill_file: String,
    /// The folder path under the root (`review`, `synced/abc/pdf`; `""` for a `SKILL.md` at the root).
    pub rel: String,
    pub text: String,
    pub frontmatter: Frontmatter,
    pub body: String,
    pub description: Option<String>,
    pub error: Option<String>,
}

/// The skills under one root, in path order; `dot`: hidden files and folders too. A missing root answers `[]`; an unreadable skill carries its
/// `error`.
pub async fn find_skills(root: &str, dot: bool) -> Vec<FoundSkill> {
    todo!()
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct FoundCommand {
    /// `review`, `git/pr`.
    pub name: String,
    /// The name OpenCode registers it under when the frontmatter's own `name` (a string) differs from the path: OpenCode spreads the
    /// frontmatter over `{name: <path>}`, so that key wins.
    pub invoked_as: Option<String>,
    pub file: String,
    pub text: String,
    pub frontmatter: Frontmatter,
    pub body: String,
    pub description: Option<String>,
    pub error: Option<String>,
}

/// The commands under one `command/` or `commands/` root.
pub async fn find_commands(root: &str) -> Vec<FoundCommand> {
    todo!()
}

/// One of [`find_plugin_files`]' answers.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct FoundPluginFile {
    pub file: String,
    /// The file name.
    pub name: String,
}

/// The plugin files directly in one `plugin/` or `plugins/` folder.
pub async fn find_plugin_files(root: &str) -> Vec<FoundPluginFile> {
    todo!()
}
