//! Port of apps/daemon/src/agent-host/adapters/claude/skills.ts
//!
//! Claude adapter: skill discovery.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Drivers/ClaudeSkills.ts`, with T3's `yaml` dependency replaced by a
//! line-scanner over the frontmatter keys this file actually reads.
//!
//! Claude Code loads skills from `<CLAUDE_CONFIG_DIR>/skills` (user scope), `.claude/skills` of the cwd and of each ancestor up to
//! its git checkout's root and below the user's home (project scope, nearest first; see [`claude_project_dirs`]) and each enabled
//! installed plugin (`plugin:skill`), one directory per skill with a `SKILL.md` carrying YAML frontmatter. The user root wins on a name
//! collision, matching the CLI. `.agents/skills` is a Codex location and is deliberately NOT scanned: verified against the CLI, a
//! skill that lives only there is answered with `Unknown command`.
//!
//! The Agent SDK's init handshake reports a skill as a bare command name with no path, and the path is what a source badge, an enabled
//! state and the invocability flags need, which is why the snapshot scans disk instead.
use super::skill_dispatch::SKILL_MENTION_PATTERN;
use indexmap::{IndexMap, IndexSet};
use orq_agent_isolation_1::agent_isolation::claude_names::{
    claude_plugin_name_of, claude_plugin_skill_name, claude_project_dirs, read_claude_plugin_manifest, read_json_object,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{Skill, SkillScope};
use rt::json::{self, Map, Value};
use rt::path::{SEP, basename, dirname, is_absolute, join, relative, resolve};
use rt::{env, fs, intl, os, sort, str16};

struct ClaudeSkillRoot {
    directory: String,
    scope: SkillScope,
    /// A plugin root's namespace: its skills are `<prefix>:<skill>`.
    prefix: Option<String>,
}

/// Bounded so a pathological skills dir cannot stall a `send_turn` rescan.
const MAX_SKILL_DIRS_PER_ROOT: usize = 500;

/// A frontmatter block that parsed; empty for a file without one.
#[derive(Default)]
struct SkillFrontmatter {
    name: Option<String>,
    description: Option<String>,
    user_invocation_only: bool,
    /// `user-invocable` read as false.
    agent_reserved: bool,
}

/// The CLI would not load the skill.
struct Malformed;

/// Claude Code accepts the YAML 1.1 boolean spellings (`yes`/`no`, `on`/`off`, `1`/`0`). Verified against the CLI by T3: a skill
/// carrying `user-invocable: no` is absent from its published slash commands, so a strict `=== false` would offer a command the CLI
/// rejects.
pub fn parse_frontmatter_boolean(value: &str) -> Option<bool> {
    match str16::trim(value).to_lowercase().as_str() {
        "true" | "yes" | "on" | "y" | "1" => Some(true),
        "false" | "no" | "off" | "n" | "0" => Some(false),
        _ => None,
    }
}

fn unquote(value: &str) -> &str {
    let trimmed = str16::trim(value);
    let inside = |quote: char| trimmed.strip_prefix(quote)?.strip_suffix(quote);
    inside('"').or_else(|| inside('\'')).unwrap_or(trimmed)
}

/// YAML line folding: a single line break is a space, blank lines and more-indented lines keep theirs.
fn fold_lines(text: &str) -> String {
    rt::re!(r"^(\S.*)\n(\n*)(?=\S)", "gm").replace_with(text, |found| {
        let breaks = found.str(2);
        format!("{}{}", found.str(1), if breaks.is_empty() { " " } else { breaks })
    })
}

/// The text of a scalar: what follows its key on the line, and the indented lines below.
fn scalar_text(inline: &str, continuation: &[&str]) -> String {
    let Some(block) = rt::re!(r"^([|>])[-+0-9]*(?:\s+#.*)?$").exec(str16::trim(inline)) else {
        let plain = continuation.iter().copied().filter(|line| !str16::trim_start(line).starts_with('#'));
        let lines: Vec<&str> = std::iter::once(inline).chain(plain).map(str16::trim).collect();
        return unquote(&fold_lines(&lines.join("\n"))).to_owned();
    };
    let spaces = |line: &str| line.len() - line.trim_start_matches(' ').len();
    let indent = continuation.iter().find(|line| !str16::trim(line).is_empty()).map_or(0, |line| spaces(line));
    let lines: Vec<&str> = continuation.iter().map(|line| str16::trim_end(&line[indent.min(spaces(line))..])).collect();
    let text = lines.join("\n");
    str16::trim(&if block.str(1) == ">" { fold_lines(&text) } else { text }).to_owned()
}

/// Read the four frontmatter keys this adapter uses. Only top-level `key: value` lines are considered: a nested block is skipped rather
/// than guessed at. A file with no frontmatter block, or one whose opening fence never closes, has none of the keys.
fn parse_skill_frontmatter(contents: &str) -> Result<SkillFrontmatter, Malformed> {
    let mut frontmatter = SkillFrontmatter::default();
    let Some(block) = rt::re!(r"^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").exec(contents) else {
        return Ok(frontmatter);
    };

    let mut saw_key = false;
    let lines = rt::re!(r"\r?\n").split(block.str(1));
    let mut rest = lines.iter().map(|line| &**line).peekable();
    while let Some(raw_line) = rest.next() {
        if str16::trim(raw_line).is_empty() || str16::trim_start(raw_line).starts_with('#') {
            continue;
        }
        // Indented lines belong to a nested structure; this scanner reads only the top level, so they are not keys.
        if raw_line.starts_with(str16::is_whitespace) {
            continue;
        }
        // A list may sit at its key's own indentation.
        let is_list_item = rt::re!(r"^-(?:\s|$)").test(raw_line);
        if is_list_item && saw_key {
            continue;
        }
        // A frontmatter body that is not a key/value map at all is malformed: the CLI would not load the skill either.
        let (key, value) = raw_line.split_once(':').filter(|_| !is_list_item).ok_or(Malformed)?;
        saw_key = true;
        let below = |line: &&str| line.is_empty() || line.starts_with(str16::is_whitespace);
        let continuation: Vec<&str> = std::iter::from_fn(|| rest.next_if(below)).collect();
        let value = scalar_text(value, &continuation);
        let text = || Some(str16::trim(&value).to_owned()).filter(|text| !text.is_empty());
        match str16::trim(key) {
            "name" => frontmatter.name = text(),
            "description" => frontmatter.description = text(),
            "disable-model-invocation" => frontmatter.user_invocation_only = parse_frontmatter_boolean(&value) == Some(true),
            "user-invocable" => frontmatter.agent_reserved = parse_frontmatter_boolean(&value) == Some(false),
            _ => {}
        }
    }

    if saw_key { Ok(frontmatter) } else { Err(Malformed) }
}

/// Where an administrator installs the policy file whose settings outrank every user and project one. Absent on almost every machine,
/// which is why a missing file is the normal case rather than an error.
fn claude_managed_settings_path(platform: &str) -> Option<String> {
    match platform {
        "darwin" => Some("/Library/Application Support/ClaudeCode/managed-settings.json".to_owned()),
        "win32" => {
            let program_data = env::get("PROGRAMDATA")?;
            let program_data = str16::trim(&program_data);
            (!program_data.is_empty()).then(|| join(&[program_data, "ClaudeCode", "managed-settings.json"]))
        }
        _ => Some("/etc/claude-code/managed-settings.json".to_owned()),
    }
}

/// Settings files Claude Code merges for `skillOverrides`, in increasing precedence: user, project, project-local, the repository
/// root's local file when the cwd sits deeper in a checkout, then the administrator's managed policy, which wins outright.
/// `config_dir`: `None` when the session loads no user settings.
fn skill_override_settings_paths(
    config_dir: Option<&str>,
    cwd: Option<&str>,
    platform: &str,
    repository_root: Option<&str>,
) -> Vec<String> {
    let mut paths: Vec<String> = config_dir.map(|config_dir| join(&[config_dir, "settings.json"])).into_iter().collect();
    if let Some(cwd) = json::non_empty(cwd) {
        paths.push(join(&[cwd, ".claude", "settings.json"]));
        paths.push(join(&[cwd, ".claude", "settings.local.json"]));
    }
    if let Some(root) = repository_root.filter(|root| Some(*root) != cwd) {
        paths.push(join(&[root, ".claude", "settings.local.json"]));
    }
    paths.extend(claude_managed_settings_path(platform));
    paths
}

/// What one `skillOverrides` entry does to its skill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkillOverride {
    pub enabled: bool,
    pub user_invocation_only: bool,
}

/// One of the four states Claude Code accepts, else `None`.
fn parse_skill_override_value(value: &str) -> Option<SkillOverride> {
    match value {
        "off" => Some(SkillOverride { enabled: false, user_invocation_only: false }),
        "user-invocable-only" => Some(SkillOverride { enabled: true, user_invocation_only: true }),
        "on" | "name-only" => Some(SkillOverride { enabled: true, user_invocation_only: false }),
        _ => None,
    }
}

/// These settings files are hand-edited and Claude Code itself tolerates comments and trailing commas in them, so the read is lenient in
/// exactly those two ways and strict about everything else.
fn parse_lenient_json(contents: &str) -> Option<Value> {
    let mut errors = Vec::new();
    let options = jsonc::ParseOptions { allow_trailing_comma: true, ..Default::default() };
    let value = jsonc::parse(contents, Some(&mut errors), options).ok()?;
    if errors.is_empty() { value } else { None }
}

/// The object `key` holds in one settings file, or `None` when the file has no readable one.
fn settings_map(contents: &str, key: &str) -> Option<Map<String, Value>> {
    match json::delete(parse_lenient_json(contents)?.as_object_mut()?, key)? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// The `skillOverrides` map of one settings file, by skill name, or `None` when the file has no readable map. The CLI validates the
/// whole map, not each entry: one entry with an unknown value drops every override in that file, and so it does here.
pub fn read_skill_overrides_from_settings(contents: &str) -> Option<IndexMap<String, SkillOverride>> {
    let overrides = settings_map(contents, "skillOverrides")?;
    // One bad entry drops the whole file's overrides, as the CLI does.
    overrides.into_iter().map(|(name, value)| Some((name, parse_skill_override_value(value.as_str()?)?))).collect()
}

/// The `enabledPlugins` map of one settings file: `Some(true)`/`Some(false)` for a plugin the file switches on or off, `None` for an
/// extended value (an object), which replaces a lower-precedence value without enabling the plugin here. The whole answer is `None`
/// when the file has no readable map.
pub fn read_enabled_plugins_from_settings(contents: &str) -> Option<IndexMap<String, Option<bool>>> {
    let enabled = settings_map(contents, "enabledPlugins")?;
    Some(enabled.into_iter().map(|(key, value)| (key, value.as_bool())).collect())
}

async fn read_file_or_none(path: &str) -> Option<String> {
    fs::read_file_to_string(path).await.ok()
}

/// Nearest ancestor of `cwd` (inclusive) holding a `.git` entry, which is the boundary Claude Code walks up to for project settings.
/// `None` outside a repository.
async fn find_repository_root(cwd: &str) -> Option<String> {
    let mut current = resolve(&[cwd]);
    loop {
        if exists(&join(&[&current, ".git"])).await {
            return Some(current);
        }
        // Not a repository root; keep walking.
        let parent = dirname(&current);
        if parent == current {
            return None;
        }
        current = parent;
    }
}

#[derive(Default)]
struct SkillSettings {
    overrides: IndexMap<String, SkillOverride>,
    /// Plugin ids (`name@marketplace`) the merged settings switch on; absent or `false` = off.
    enabled_plugins: IndexMap<String, bool>,
}

async fn read_skill_settings(config_dir: Option<&str>, cwd: Option<&str>) -> SkillSettings {
    let repository_root = match cwd {
        Some(cwd) => find_repository_root(cwd).await,
        None => None,
    };
    let mut merged = SkillSettings::default();
    for settings_path in skill_override_settings_paths(config_dir, cwd, os::platform(), repository_root.as_deref()) {
        let Some(contents) = read_file_or_none(&settings_path).await else {
            continue;
        };
        merged.overrides.extend(read_skill_overrides_from_settings(&contents).unwrap_or_default());
        for (key, value) in read_enabled_plugins_from_settings(&contents).unwrap_or_default() {
            match value {
                None => merged.enabled_plugins.shift_remove(&key),
                Some(enabled) => merged.enabled_plugins.insert(key, enabled),
            };
        }
    }
    merged
}

async fn exists(path: &str) -> bool {
    fs::stat(path).await.is_ok()
}

async fn real_path_or_none(path: &str) -> Option<String> {
    fs::realpath(path).await.ok()
}

fn is_inside_directory(directory: &str, candidate: &str) -> bool {
    let relative = relative(directory, candidate);
    relative != ".." && !relative.starts_with(&format!("..{SEP}")) && !is_absolute(&relative)
}

fn expand_home_path(value: &str) -> String {
    if value == "~" {
        return os::homedir();
    }
    match value.strip_prefix("~/") {
        Some(rest) => join(&[&os::homedir(), rest]),
        None => value.to_owned(),
    }
}

/// The repository a plugin install record of `cwd` belongs to. Claude shares project-scoped plugin installs across linked worktrees,
/// so a linked worktree (a `.git` FILE pointing at `<common>/worktrees/<name>`, whose `gitdir` backlink comes back to it) answers its
/// common repository's root.
// Adapted from T3 Code (MIT): apps/server/src/provider/Drivers/ClaudeSkills.ts
async fn find_plugin_repository_root(cwd: &str) -> Option<String> {
    let root = find_repository_root(cwd).await?;
    let git_file = read_file_or_none(&join(&[&root, ".git"])).await.unwrap_or_default();
    let Some(git_directory) = str16::trim(&git_file).strip_prefix("gitdir:") else {
        return Some(root);
    };
    let git_directory = resolve(&[&root, str16::trim(git_directory)]);
    let common_file = read_file_or_none(&join(&[&git_directory, "commondir"])).await.unwrap_or_default();
    let worktree_file = read_file_or_none(&join(&[&git_directory, "gitdir"])).await.unwrap_or_default();
    let (common_file, worktree_file) = (str16::trim(&common_file), str16::trim(&worktree_file));
    if common_file.is_empty() || worktree_file.is_empty() {
        return Some(root);
    }
    let common_directory = resolve(&[&git_directory, common_file]);
    let backlink = real_path_or_none(&resolve(&[&git_directory, worktree_file])).await;
    let worktree_git = real_path_or_none(&join(&[&root, ".git"])).await;
    if dirname(&git_directory) != join(&[&common_directory, "worktrees"]) || backlink.is_none() || backlink != worktree_git {
        return Some(root);
    }
    Some(if basename(&common_directory) == ".git" { dirname(&common_directory) } else { common_directory })
}

struct InstalledPlugin<'v> {
    /// `user` or `managed`: it applies everywhere. Else `project` or `local`: only to its project.
    everywhere: bool,
    install_path: &'v str,
    project_path: Option<&'v str>,
}

/// One `installed_plugins.json` record, or `None` for one that does not read.
fn installed_plugin_of(value: &Value) -> Option<InstalledPlugin<'_>> {
    let record = value.as_object()?;
    let text = |key: &str| json::non_empty(record.get(key).and_then(Value::as_str));
    let everywhere = match text("scope")? {
        "user" | "managed" => true,
        "project" | "local" => false,
        _ => return None,
    };
    Some(InstalledPlugin { everywhere, install_path: text("installPath")?, project_path: text("projectPath") })
}

/// `installed_plugins.json`'s `plugins` map, or `None` when the file is missing or malformed.
async fn read_installed_plugins(plugins_dir: &str) -> Option<IndexMap<String, Vec<Value>>> {
    let mut registry = read_json_object(&join(&[plugins_dir, "installed_plugins.json"]), None).await?;
    let Value::Object(plugins) = json::delete(&mut registry, "plugins")? else {
        return None;
    };
    let list = |(key, entries)| match entries {
        Value::Array(entries) => Some((key, entries)),
        _ => None,
    };
    Some(plugins.into_iter().filter_map(list).collect())
}

/// `.claude-plugin/plugin.json` as discovery reads it: the document (for the plugin's name, [`claude_plugin_name_of`]) and its `skills`
/// paths, dropped when they do not read. A malformed manifest is a plugin named by its fallback with only its default `skills/`.
struct PluginManifest {
    doc: Map<String, Value>,
    skills: Option<Vec<String>>,
}

async fn read_plugin_manifest(install_path: &str) -> PluginManifest {
    let doc = read_claude_plugin_manifest(install_path).await;
    let skills = match doc.get("skills") {
        Some(Value::String(path)) => Some(vec![path.clone()]),
        Some(Value::Array(paths)) => paths.iter().map(|path| path.as_str().map(str::to_owned)).collect(),
        _ => None,
    };
    PluginManifest { doc, skills }
}

/// The skill roots of the plugin at `install_path` named `prefix`: its `skills/` dir; the plugin itself when it is one root `SKILL.md`
/// and declares no skills; and each `skills` path its manifest declares, kept only inside the plugin, through symlinks too (the CLI's
/// loader rejects the rest).
async fn plugin_skill_roots(install_path: &str, prefix: &str, declared: Option<&[String]>) -> Vec<ClaudeSkillRoot> {
    let root = |directory: String| ClaudeSkillRoot { directory, scope: SkillScope::Plugin, prefix: Some(prefix.to_owned()) };
    let mut roots = Vec::new();
    let default_directory = join(&[install_path, "skills"]);
    let has_default_directory = exists(&default_directory).await;
    if has_default_directory {
        roots.push(root(default_directory));
    }
    if declared.is_none() && !has_default_directory && exists(&join(&[install_path, "SKILL.md"])).await {
        roots.push(root(install_path.to_owned()));
    }
    let canonical_install_path = real_path_or_none(install_path).await;
    for relative in declared.unwrap_or_default() {
        let directory = resolve(&[install_path, relative]);
        let Some(canonical_install_path) =
            canonical_install_path.as_deref().filter(|_| is_inside_directory(install_path, &directory))
        else {
            continue;
        };
        if real_path_or_none(&directory).await.is_some_and(|canonical| is_inside_directory(canonical_install_path, &canonical)) {
            roots.push(root(directory));
        }
    }
    roots
}

/// The skill roots of the account's installed plugins that its settings enable (`enabledPlugins[id] === true`). Installs are read from
/// `<CLAUDE_CONFIG_DIR>/plugins/installed_plugins.json`, or from `CLAUDE_CODE_PLUGIN_CACHE_DIR` when the CLI is told to use another
/// cache. A `user`/`managed` install applies everywhere; a `project`/`local` one only to its project, or to another worktree of the
/// same repository. The first install whose directory exists wins, in registry order, as the CLI's loader does. A missing or malformed
/// registry is no plugins.
// Adapted from T3 Code (MIT): apps/server/src/provider/Drivers/ClaudeSkills.ts
async fn discover_plugin_skill_roots(
    input: &DiscoverClaudeSkillsInput,
    enabled_plugins: &IndexMap<String, bool>,
) -> Vec<ClaudeSkillRoot> {
    let cwd = input.cwd.as_deref();
    let base = cwd.unwrap_or(".");
    let plugins_dir = match json::non_empty(input.plugin_cache_dir.as_deref().map(str16::trim)) {
        Some(plugin_cache_dir) => resolve(&[base, &expand_home_path(plugin_cache_dir)]),
        None => join(&[&input.config_dir, "plugins"]),
    };
    let Some(installed) = read_installed_plugins(&plugins_dir).await else {
        return Vec::new();
    };
    // The CLI's cwd resolves symlinks; registry `projectPath` values stay lexical.
    let workspace = match cwd {
        Some(cwd) => Some(real_path_or_none(cwd).await.unwrap_or_else(|| resolve(&[cwd]))),
        None => None,
    };
    let repository_root = match &workspace {
        Some(workspace) => find_plugin_repository_root(workspace).await,
        None => None,
    };

    let mut roots = Vec::new();
    let mut keys: Vec<&String> = installed.keys().collect();
    sort::sort(&mut keys);
    for key in keys {
        if enabled_plugins.get(key) != Some(&true) {
            continue;
        }
        let mut applicable: Vec<InstalledPlugin<'_>> = Vec::new();
        for record in installed[key].iter().filter_map(installed_plugin_of) {
            if record.everywhere {
                applicable.push(record);
            } else if let (Some(project_path), Some(workspace)) = (record.project_path, &workspace)
                && (resolve(&[project_path]) == *workspace
                    || (repository_root.is_some() && find_plugin_repository_root(project_path).await == repository_root))
            {
                applicable.push(record);
            }
        }
        let Some(first) = applicable.first() else {
            continue;
        };
        let mut install = first;
        for record in &applicable {
            if exists(&resolve(&[base, record.install_path])).await {
                install = record;
                break;
            }
        }
        let install_path = resolve(&[base, install.install_path]);
        let manifest = read_plugin_manifest(&install_path).await;
        let fallback = key.split('@').next().unwrap_or("");
        let Some(prefix) = claude_plugin_name_of(Some(&manifest.doc), fallback) else {
            continue;
        };
        roots.extend(plugin_skill_roots(&install_path, &prefix, manifest.skills.as_deref()).await);
    }
    roots
}

/// The skill roots of plugins loaded by path (an Agent Profile's), each named by its manifest, else its directory.
async fn plugin_dir_skill_roots(plugin_dirs: &[String]) -> Vec<ClaudeSkillRoot> {
    let mut roots = Vec::new();
    for dir in plugin_dirs {
        let install_path = resolve(&[dir]);
        let manifest = read_plugin_manifest(&install_path).await;
        let Some(prefix) = claude_plugin_name_of(Some(&manifest.doc), &basename(&install_path)) else {
            continue;
        };
        roots.extend(plugin_skill_roots(&install_path, &prefix, manifest.skills.as_deref()).await);
    }
    roots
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
    /// exactly the plugins at these directories, as an Agent Profile chat loads its own plugins by path, switches every installed one
    /// off, and reads neither the user's skills nor the user's settings.
    pub plugin_dirs: Option<Vec<String>>,
}

/// Enumerate Claude Code skills from the config dir, the project's `.claude/skills` and the enabled plugins, sorted by name. Discovery
/// is best-effort and never fails: unreadable roots, malformed plugin registries or manifests and malformed skill entries are skipped
/// so a broken skill never degrades the snapshot. Roots are listed highest precedence first and the first hit for a name wins,
/// matching Claude Code. A skill's identity is its **directory name**, not the frontmatter `name`: the CLI publishes `probe-alias/` as
/// `probe-alias` even when its frontmatter says otherwise, and only `skillOverrides["probe-alias"]` switches it off. A plugin's skills
/// are `<plugin>:<directory>`.
pub async fn discover_claude_skills(input: DiscoverClaudeSkillsInput) -> Vec<Skill> {
    let user_dir = input.plugin_dirs.is_none().then_some(input.config_dir.as_str());
    let settings = read_skill_settings(user_dir, input.cwd.as_deref()).await;
    let root = |directory, scope| ClaudeSkillRoot { directory, scope, prefix: None };
    let mut roots: Vec<ClaudeSkillRoot> =
        user_dir.map(|dir| root(join(&[dir, "skills"]), SkillScope::User)).into_iter().collect();
    if let Some(cwd) = json::non_empty(input.cwd.as_deref()) {
        let project_dirs = claude_project_dirs(cwd, &os::homedir(), None).await;
        roots.extend(project_dirs.iter().map(|dir| root(join(&[dir, ".claude", "skills"]), SkillScope::Project)));
    }
    roots.extend(match &input.plugin_dirs {
        Some(plugin_dirs) => plugin_dir_skill_roots(plugin_dirs).await,
        None => discover_plugin_skill_roots(&input, &settings.enabled_plugins).await,
    });
    collect_skills(&roots, &settings.overrides).await
}

/// The skills of plugins at these directories alone: an Agent Profile's Claude plugins, for its composer before a session reports its
/// own. Never fails, as [`discover_claude_skills`].
pub async fn discover_claude_plugin_skills(plugin_dirs: &[String]) -> Vec<Skill> {
    collect_skills(&plugin_dir_skill_roots(plugin_dirs).await, &IndexMap::new()).await
}

async fn collect_skills(roots: &[ClaudeSkillRoot], overrides: &IndexMap<String, SkillOverride>) -> Vec<Skill> {
    let mut by_name: IndexMap<String, Skill> = IndexMap::new();
    for root in roots {
        let own_skill = join(&[&root.directory, "SKILL.md"]);
        // A plugin that is itself one skill: its root `SKILL.md`, named by its directory.
        let single_skill = root.prefix.is_some() && exists(&own_skill).await;
        let mut entries = if single_skill {
            vec![basename(&root.directory)]
        } else {
            match fs::readdir(&root.directory).await {
                Ok(entries) => entries,
                Err(_) => continue,
            }
        };

        sort::sort(&mut entries);
        for entry in entries.iter().take(MAX_SKILL_DIRS_PER_ROOT) {
            let directory_name = str16::trim(entry);
            if directory_name.is_empty() {
                continue;
            }
            let skill_path = if single_skill { own_skill.clone() } else { join(&[&root.directory, entry, "SKILL.md"]) };
            let (name, frontmatter) = match &root.prefix {
                Some(prefix) => {
                    let Some(frontmatter) = read_frontmatter(&skill_path).await else {
                        continue;
                    };
                    // Folder skills use their folder; only a single root SKILL.md uses its `name` field.
                    let declared = frontmatter.name.as_deref().filter(|_| single_skill);
                    let name = claude_plugin_skill_name(prefix, entry, declared);
                    // Only a name the composer's `$name` grammar reads whole can be offered and dispatched.
                    let mention = format!("${name}");
                    if SKILL_MENTION_PATTERN.match_all(&mention).next().and_then(|found| found.get(2)) != Some(&name) {
                        continue;
                    }
                    (name, Some(frontmatter))
                }
                None => (directory_name.to_owned(), None),
            };
            if by_name.contains_key(&name) {
                continue;
            }
            // Malformed frontmatter means the skill will not load in Claude Code either: skip it rather than surfacing a broken entry.
            let frontmatter = match frontmatter {
                Some(frontmatter) => frontmatter,
                None => match read_frontmatter(&skill_path).await {
                    Some(frontmatter) => frontmatter,
                    None => continue,
                },
            };
            // `skillOverrides` name user and project skills; a plugin's are switched with the plugin.
            let skill_override = if root.prefix.is_some() { None } else { overrides.get(&name) };
            let user_invocation_only = frontmatter.user_invocation_only
                || skill_override.is_some_and(|skill_override| skill_override.user_invocation_only);
            let skill = Skill {
                name: name.clone(),
                path: skill_path,
                enabled: skill_override.is_none_or(|skill_override| skill_override.enabled),
                description: frontmatter.description,
                scope: Some(root.scope.clone()),
                user_invocation_only: user_invocation_only.then_some(true),
                user_invocable: frontmatter.agent_reserved.then_some(false),
                origin: rt::Origin::ordered(&["name", "path", "enabled", "scope", "description"]),
                ..Default::default()
            };
            by_name.insert(name, skill);
        }
    }

    let mut skills: Vec<Skill> = by_name.into_values().collect();
    sort::sort_by(&mut skills, |left, right| intl::locale_compare(&left.name, &right.name));
    skills
}

/// `None` when the file does not read or its frontmatter is malformed.
async fn read_frontmatter(skill_path: &str) -> Option<SkillFrontmatter> {
    parse_skill_frontmatter(&read_file_or_none(skill_path).await?).ok()
}

/// The set handed to the dispatcher: disabled and agent-reserved skills are excluded, so a rewritten `/name` can never be one
/// the CLI would answer with a notice.
pub fn dispatchable_skill_names(skills: &[Skill]) -> IndexSet<String> {
    skills.iter().filter(|skill| skill.enabled && skill.user_invocable != Some(false)).map(|skill| skill.name.clone()).collect()
}

#[cfg(test)]
#[path = "skills_test.rs"]
mod skills_test;
