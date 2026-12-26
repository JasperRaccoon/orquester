//! Port of apps/daemon/src/agent-profile/adapters/opencode/scan.ts
//!
//! The file-backed things OpenCode 1.18 discovers, found the way it globs them (symlinks followed, at any depth):
//!
//! - skills: `{skill,skills}/**/SKILL.md` under `~/.config/opencode`, and `skills/**/SKILL.md` (dot files included) under `~/.claude` and
//!   `~/.agents`. A skill is known by its frontmatter `name`, not its folder.
//! - commands: `{command,commands}/**/*.md` (dot files included); the name is the path under that folder without `.md` (`git/pr`).
//! - plugin files: `{plugin,plugins}/*.{js,ts}` (dot files included).
use orq_agent_profile_infra_2::agent_profile::infra::{Frontmatter, FrontmatterYamlOptions, MarkdownDocument, SKILL_FILE, parse_markdown_document};
use rt::fs::{self, Dirent};
use rt::{LocalBoxFuture, path, str16};
use std::collections::HashSet;

/// How OpenCode reads a markdown file's frontmatter: gray-matter, i.e. js-yaml 3 (YAML 1.1).
pub const OPENCODE_YAML: FrontmatterYamlOptions = FrontmatterYamlOptions::V1_1;

/// OpenCode's `fallbackSanitization`: a top-level `key: value` line whose unquoted value holds another `:` becomes a `key: |-` block, so
/// `description: Use when: …` still loads.
fn sanitize_frontmatter(text: &str) -> String {
    let Some(found) = rt::re!(r"^---\r?\n([\s\S]*?)\r?\n---").exec(text) else { return text.to_owned() };
    let block = found.str(1);
    let mut lines = Vec::new();
    for line in rt::re!(r"\r?\n").split(block) {
        lines.push(sanitize_line(line).unwrap_or_else(|| line.to_owned()));
    }
    text.replacen(block, &lines.join("\n"), 1)
}

/// The two lines of the block form; `None` leaves the line as it is.
fn sanitize_line(line: &str) -> Option<String> {
    let trimmed = str16::trim(line);
    if trimmed.starts_with('#') || trimmed.is_empty() || line.starts_with(str16::is_whitespace) {
        return None;
    }
    let kv = rt::re!(r"^([a-zA-Z_][a-zA-Z0-9_]*)\s*:\s*(.*)$").exec(line)?;
    let value = str16::trim(kv.str(2));
    let kept = matches!(value, "" | ">" | "|") || value.starts_with(['"', '\'']) || !value.contains(':');
    (!kept).then(|| format!("{}: |-\n  {value}", kv.str(1)))
}

/// Deepest folder level searched below a root; far past any real layout, short of a runaway tree.
const MAX_DEPTH: usize = 8;
/// Most matches one root answers.
const MAX_MATCHES: usize = 2000;
const SKIP_DIRS: &[&str] = &["node_modules", ".git"];

/// A markdown file as OpenCode reads it: YAML 1.1 frontmatter and, when that does not parse, OpenCode's own retry after its
/// `fallbackSanitization`. Fails with the first parse's error when both fail. `yaml` is [`OPENCODE_YAML`] (TS's default) but for a file another
/// agent wrote.
pub fn parse_open_code_document(text: &str, yaml: FrontmatterYamlOptions) -> rt::Result<MarkdownDocument> {
    parse_markdown_document(text, yaml).or_else(|error| {
        let source = text.strip_prefix('\u{feff}').unwrap_or(text);
        let sanitized = sanitize_frontmatter(source);
        if sanitized == source {
            return Err(error);
        }
        parse_markdown_document(&sanitized, yaml).map_err(|_| error)
    })
}

async fn entries(dir: &str) -> Vec<Dirent> {
    let mut list = fs::readdir_types(dir).await.unwrap_or_default();
    rt::sort::sort_by(&mut list, |a, b| rt::intl::locale_compare(&a.name, &b.name));
    list
}

/// What an entry is once its link is followed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
    /// A broken link, a socket, a FIFO, a device.
    Other,
}

async fn kind_through_links(path: &str, dirent: &Dirent) -> EntryKind {
    let (dir, file) = if dirent.is_symbolic_link() {
        fs::stat(path).await.map_or((false, false), |st| (st.is_directory(), st.is_file()))
    } else {
        (dirent.is_directory(), dirent.is_file())
    };
    match (dir, file) {
        (true, _) => EntryKind::Dir,
        (_, true) => EntryKind::File,
        _ => EntryKind::Other,
    }
}

struct WalkedFile {
    path: String,
    rel: String,
}

struct Walk<'a> {
    dot: bool,
    max_depth: usize,
    accept: &'a dyn Fn(&str) -> bool,
    found: Vec<WalkedFile>,
    seen: HashSet<String>,
}
impl Walk<'_> {
    fn visit<'a>(&'a mut self, dir: &'a str, rel: &'a str, depth: usize) -> LocalBoxFuture<'a, ()> {
        Box::pin(async move {
            let Ok(real) = fs::realpath(dir).await else { return };
            if !self.seen.insert(real) {
                return;
            }
            for dirent in entries(dir).await {
                if self.found.len() >= MAX_MATCHES {
                    return;
                }
                if !self.dot && dirent.name.starts_with('.') {
                    continue;
                }
                let path = path::join(&[dir, &dirent.name]);
                let child_rel = if rel.is_empty() { dirent.name.clone() } else { format!("{rel}/{}", dirent.name) };
                match kind_through_links(&path, &dirent).await {
                    EntryKind::Dir if depth < self.max_depth && !SKIP_DIRS.contains(&dirent.name.as_str()) => {
                        self.visit(&path, &child_rel, depth + 1).await;
                    }
                    EntryKind::File if (self.accept)(&dirent.name) => self.found.push(WalkedFile { path, rel: child_rel }),
                    _ => {}
                }
            }
        })
    }
}

/// Every file under `root` whose name `accept` takes; symlinked directories followed once.
async fn walk(root: &str, dot: bool, max_depth: usize, accept: &dyn Fn(&str) -> bool) -> Vec<WalkedFile> {
    let mut walk = Walk { dot, max_depth, accept, found: Vec::new(), seen: HashSet::new() };
    walk.visit(root, "", 0).await;
    walk.found
}

/// The frontmatter's `description`, trimmed, when it is a non-empty string.
fn description_of(frontmatter: &Frontmatter) -> Option<String> {
    let value = str16::trim(frontmatter.get("description")?.as_str()?);
    (!value.is_empty()).then(|| value.to_owned())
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

fn folder_name(rel: &str, root: &str) -> String {
    let path = if rel.is_empty() { root } else { rel };
    path.rsplit('/').next().unwrap_or(rel).to_owned()
}

/// The skills under one root, in path order; `dot`: hidden files and folders too. A missing root answers `[]`; an unreadable skill carries its
/// `error`.
pub async fn find_skills(root: &str, dot: bool) -> Vec<FoundSkill> {
    let mut skills = Vec::new();
    for file in walk(root, dot, MAX_DEPTH, &|name| name == SKILL_FILE).await {
        let rel = file.rel.strip_suffix(SKILL_FILE).unwrap_or(&file.rel);
        let rel = rel.strip_suffix('/').unwrap_or(rel).to_owned();
        let dir = if rel.is_empty() { root.to_owned() } else { path::join(&[root, &rel]) };
        let base = FoundSkill { name: folder_name(&rel, root), dir, skill_file: file.path, rel, ..Default::default() };
        let text = match fs::read_file_to_string(&base.skill_file).await {
            Ok(text) => text,
            Err(error) => {
                skills.push(FoundSkill { error: Some(error.message().to_owned()), ..base });
                continue;
            }
        };
        skills.push(match parse_open_code_document(&text, OPENCODE_YAML) {
            Ok(doc) => {
                let name = doc.frontmatter.get("name").and_then(|name| name.as_str()).filter(|name| !name.is_empty()).map(str::to_owned);
                FoundSkill {
                    named: name.is_some(),
                    name: name.unwrap_or(base.name),
                    text,
                    description: description_of(&doc.frontmatter),
                    frontmatter: doc.frontmatter,
                    body: doc.body,
                    ..base
                }
            }
            Err(error) => FoundSkill { body: text.clone(), text, error: Some(error.message().to_owned()), ..base },
        });
    }
    skills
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
    let mut commands = Vec::new();
    for file in walk(root, true, MAX_DEPTH, &|name| name.ends_with(".md")).await {
        let name = file.rel.strip_suffix(".md").unwrap_or(&file.rel).to_owned();
        let base = FoundCommand { name, file: file.path, ..Default::default() };
        let text = match fs::read_file_to_string(&base.file).await {
            Ok(text) => text,
            Err(error) => {
                commands.push(FoundCommand { error: Some(error.to_string()), ..base });
                continue;
            }
        };
        commands.push(match parse_open_code_document(&text, OPENCODE_YAML) {
            Ok(doc) => FoundCommand {
                invoked_as: doc.frontmatter.get("name").and_then(|own| own.as_str()).filter(|own| *own != base.name).map(str::to_owned),
                text,
                description: description_of(&doc.frontmatter),
                frontmatter: doc.frontmatter,
                body: doc.body,
                ..base
            },
            Err(error) => FoundCommand { body: text.clone(), text, error: Some(error.message().to_owned()), ..base },
        });
    }
    commands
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
    let files = walk(root, true, 0, &|name| name.ends_with(".js") || name.ends_with(".ts")).await;
    files.into_iter().map(|file| FoundPluginFile { file: file.path, name: file.rel }).collect()
}
