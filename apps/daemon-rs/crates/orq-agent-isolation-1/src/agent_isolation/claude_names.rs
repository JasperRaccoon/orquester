//! Port of apps/daemon/src/agent-isolation/claude-names.ts
//!
//! Agent isolation: what Claude Code calls the skills, commands, plugins and project MCP servers it finds on disk. A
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
//!   user scope), up to the root of the cwd's git checkout (2.1.354). For a linked worktree whose root has no `.claude/skills`, the main
//!   checkout's is read as well; the same goes for `.claude/commands`, each on its own.
//! - Project `.mcp.json` files are read from the cwd up to `/` (the home included); the nearest definition of a name wins. In an SDK
//!   session they load without an approval prompt, minus `disabledMcpjsonServers`.
//!
//! Where the files are read: this machine by default (`fs: None`). A box project's files live in its box (the host directory is an
//! empty stub), so the project walks ([`claude_project_entry_names`], [`claude_project_mcp_servers`], and [`read_json_object`] of a
//! project file) take the box's `ProjectFs` (host paths in, mapped to box paths) for those.
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::{FrontmatterYamlOptions, parse_markdown_document};
use orq_boxes_remote_1::boxes::remote::fs::project_fs::{
    BoxProjectFs, HostProjectFs, ProjectFs, ProjectFsBoundedReadOptions, ProjectFsDirEntry, ProjectFsEntryKind, ProjectFsStat, ProjectFsStatOptions,
};
use rt::json::{self, Map, Value};
use rt::path::{SEP, basename, dirname, is_absolute, is_inside, join, resolve};
use rt::stream::Bytes;
use rt::{LocalBoxFuture, Result, intl, sort, str16};

/// TS `Record<string, unknown>`: a JSON object.
pub type Doc = Map<String, Value>;

/// The reads this module makes, against HOST paths: this machine's files, or a box project's. TS `Pick<ProjectFs, "stat" | "readdir" |
/// "read">` with an optional `resolvePointer`; a test double needs only the three reads.
#[async_trait(?Send)]
pub trait ClaudeNamesFs {
    /// `None` when nothing is there.
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>>;
    /// The entries of a directory.
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>>;
    /// At most `options.length` bytes of a file.
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes>;
    /// The host path of what a file in the host directory `dir` calls `path` (absolute, or relative to `dir`), `None` when it is outside
    /// the box's mapping. By default the names are host paths.
    fn resolve_pointer(&self, dir: &str, path: &str) -> Option<String> {
        Some(resolve(&[dir, path]))
    }
}

#[async_trait(?Send)]
impl ClaudeNamesFs for HostProjectFs {
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        HostProjectFs::stat(self, path, options).await
    }
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        HostProjectFs::readdir(self, path).await
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        HostProjectFs::read(self, path, options).await
    }
}

#[async_trait(?Send)]
impl ClaudeNamesFs for BoxProjectFs {
    async fn stat(&self, path: &str, options: ProjectFsStatOptions) -> Result<Option<ProjectFsStat>> {
        ProjectFs::stat(self, path, options).await
    }
    async fn readdir(&self, path: &str) -> Result<Vec<ProjectFsDirEntry>> {
        ProjectFs::readdir(self, path).await
    }
    async fn read(&self, path: &str, options: ProjectFsBoundedReadOptions) -> Result<Bytes> {
        ProjectFs::read(self, path, options).await
    }
    fn resolve_pointer(&self, dir: &str, path: &str) -> Option<String> {
        BoxProjectFs::resolve_pointer(self, dir, path)
    }
}

fn or_host(fs: Option<&dyn ClaudeNamesFs>) -> &dyn ClaudeNamesFs {
    fs.unwrap_or(&HostProjectFs)
}

/// Directory entries, sorted; empty when missing or not a directory.
async fn entries(dir: &str, fs: &dyn ClaudeNamesFs) -> Vec<ProjectFsDirEntry> {
    let Ok(mut list) = fs.readdir(dir).await else { return Vec::new() };
    sort::sort_by(&mut list, |a, b| intl::locale_compare(&a.name, &b.name));
    list
}

/// What `path` is, symlinks followed; `None` when nothing (readable) is there.
async fn kind_of(path: &str, fs: &dyn ClaudeNamesFs) -> Option<ProjectFsEntryKind> {
    fs.stat(path, ProjectFsStatOptions::default()).await.ok().flatten().map(|st| st.kind)
}

async fn is_dir(path: &str, fs: &dyn ClaudeNamesFs) -> bool {
    kind_of(path, fs).await == Some(ProjectFsEntryKind::Dir)
}

async fn is_file(path: &str, fs: &dyn ClaudeNamesFs) -> bool {
    kind_of(path, fs).await == Some(ProjectFsEntryKind::File)
}

/// The most bytes read from one file here. These are config files (`.mcp.json`, `SKILL.md`, `~/.claude.json`), far below it; a larger
/// one is treated as unreadable.
const MAX_CLAUDE_FILE_BYTES: i64 = 64 * 1024 * 1024;

async fn read_text(file: &str, fs: &dyn ClaudeNamesFs) -> Result<String> {
    let bytes = fs.read(file, ProjectFsBoundedReadOptions::new(MAX_CLAUDE_FILE_BYTES + 1)).await?;
    if bytes.len() as i64 > MAX_CLAUDE_FILE_BYTES {
        return Err(rt::Error::new(format!("{file} is larger than {MAX_CLAUDE_FILE_BYTES} bytes")));
    }
    Ok(rt::buffer::to_utf8(&bytes))
}

/// The `name` of a markdown file's frontmatter, when it is a non-empty string.
async fn frontmatter_name(file: &str, fs: &dyn ClaudeNamesFs) -> Option<String> {
    let text = read_text(file, fs).await.ok()?;
    let document = parse_markdown_document(&text, FrontmatterYamlOptions::default()).ok()?;
    let name = str16::trim(document.frontmatter.get("name")?.as_str()?);
    (!name.is_empty()).then(|| name.to_owned())
}

/// A JSON object file, or `None` when it is missing, unreadable or not an object. `fs`: this machine's files when `None`.
pub async fn read_json_object(file: &str, fs: Option<&dyn ClaudeNamesFs>) -> Option<Doc> {
    match json::parse(&read_text(file, or_host(fs)).await.ok()?).ok()? {
        Value::Object(object) => Some(object),
        _ => None,
    }
}

/// Claude Code refuses to load a plugin whose name is empty or holds `@`, `:`, whitespace, a path separator or an invisible/control
/// character (its manifest validation). Dots are fine: `my.plugin:skill` loads and dispatches as written.
pub fn is_valid_claude_plugin_name(name: &str) -> bool {
    !name.is_empty() && !rt::re!(r"[@:\s/\\\p{Cc}\p{Cf}]", "u").test(name)
}

/// The name Claude Code loads a plugin under: its manifest's `name`, else `fallback` (the directory's name for a plugin loaded by
/// path, i.e. a profile's copy `plugins/<itemId>`; the registry id's plugin part for an installed one). `None` when that name is one
/// the CLI refuses ([`is_valid_claude_plugin_name`]): the plugin does not load, so it names nothing.
pub fn claude_plugin_name_of(manifest: Option<&Doc>, fallback: &str) -> Option<String> {
    let name = manifest.and_then(|manifest| manifest.get("name")).and_then(Value::as_str).unwrap_or(fallback);
    is_valid_claude_plugin_name(name).then(|| name.to_owned())
}

/// A plugin skill's name as Claude Code's loader gives it (2.1.278 and 2.1.307 alike), the one the `skills` allow-list matches and
/// `/name` dispatches: `<plugin>:<entry>`, where `entry` is
/// - a skill FOLDER's directory name (its frontmatter `name` is display only); or
/// - for a skill root that is itself one `SKILL.md` (a declared path, the plugin root), its frontmatter `name` (`declared_name`) minus
///   a `<plugin>:` prefix, else its directory name;
///
/// every character outside `[a-zA-Z0-9_-]` replaced by `-`. The plugin name is kept as written.
pub fn claude_plugin_skill_name(plugin_name: &str, directory_name: &str, declared_name: Option<&str>) -> String {
    let declared = str16::trim(declared_name.unwrap_or(""));
    let unprefixed = declared.strip_prefix(plugin_name).and_then(|rest| rest.strip_prefix(':')).unwrap_or(declared);
    let entry = if unprefixed.is_empty() { directory_name } else { unprefixed };
    format!("{plugin_name}:{}", rt::re!(r"[^a-zA-Z0-9_-]", "g").replace(entry, "-"))
}

/// The skill folders directly under `root` (symlinked directories followed), by directory name.
pub async fn claude_skill_names_in(root: &str, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    let fs = or_host(fs);
    let mut names = Vec::new();
    for dirent in entries(root, fs).await {
        if dirent.name.starts_with('.') {
            continue;
        }
        if is_file(&join(&[root, &dirent.name, "SKILL.md"]), fs).await {
            names.push(dirent.name);
        }
    }
    names
}

/// Every `*.md` under `root`, at any depth (symlinks followed), as Claude names the command. `depth_limit`: 8 when `None`.
pub async fn claude_command_names_in(root: &str, depth_limit: Option<i64>, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    let mut names = Vec::new();
    visit_commands(root, &[], 0, depth_limit.unwrap_or(8), or_host(fs), &mut names).await;
    names
}

fn visit_commands<'a>(
    dir: &'a str,
    prefix: &'a [String],
    depth: i64,
    depth_limit: i64,
    fs: &'a dyn ClaudeNamesFs,
    names: &'a mut Vec<String>,
) -> LocalBoxFuture<'a, ()> {
    Box::pin(async move {
        for dirent in entries(dir, fs).await {
            if dirent.name.starts_with('.') {
                continue;
            }
            let path = join(&[dir, &dirent.name]);
            if is_dir(&path, fs).await {
                if depth < depth_limit {
                    let prefix = [prefix, &[dirent.name]].concat();
                    visit_commands(&path, &prefix, depth + 1, depth_limit, fs, names).await;
                }
                continue;
            }
            // A bare `.md` starts with a dot and was skipped above.
            if let Some(stem) = dirent.name.strip_suffix(".md")
                && !stem.is_empty()
                && is_file(&path, fs).await
            {
                names.push([prefix, &[stem.to_owned()]].concat().join(":"));
            }
        }
    })
}

/// `string | string[]` manifest paths, relative to `root` and kept inside it.
fn manifest_paths(root: &str, value: Option<&Value>) -> Vec<String> {
    let list: Vec<&str> = match value {
        Some(Value::String(path)) => vec![path],
        Some(Value::Array(paths)) => paths.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    let relative = list.into_iter().filter(|entry| !is_absolute(entry));
    relative.map(|entry| resolve(&[root, entry])).filter(|path| is_inside(root, path)).collect()
}

/// `path.slice(path.lastIndexOf(sep) + 1)`.
fn last_segment(path: &str) -> &str {
    path.rsplit(SEP).next().unwrap_or(path)
}

/// A plugin's `.claude-plugin/plugin.json` (empty when missing or unreadable).
pub async fn read_claude_plugin_manifest(root: &str) -> Doc {
    read_json_object(&join(&[root, ".claude-plugin", "plugin.json"]), None).await.unwrap_or_default()
}

/// Every skill and command id of the plugin at `root` (`<plugin>:<entry>`), in the order Claude lists them: commands, then skills.
/// What the `skills` allow-list must carry for the plugin to keep them. `manifest`: read from `root` when `None`.
pub async fn claude_plugin_entry_ids(root: &str, plugin_name: &str, manifest: Option<&Doc>) -> Vec<String> {
    let read;
    let plugin = match manifest {
        Some(manifest) => manifest,
        None => {
            read = read_claude_plugin_manifest(root).await;
            &read
        }
    };
    let host = or_host(None);
    let mut command_names: Vec<String> = Vec::new();
    let commands = plugin.get("commands");
    let mut command_paths = manifest_paths(root, commands);
    if command_paths.is_empty() && commands.is_none() {
        command_paths.push(join(&[root, "commands"]));
    }
    for path in &command_paths {
        if is_dir(path, host).await {
            command_names.extend(claude_command_names_in(path, None, None).await);
        } else if let Some(stem) = path.strip_suffix(".md")
            && is_file(path, host).await
        {
            command_names.push(last_segment(stem).to_owned());
        }
    }
    if let Some(Value::Object(commands)) = commands {
        // The object form names its commands itself.
        command_names.extend(json::keys(commands).into_iter().map(str::to_owned));
    }
    let mut skill_ids: Vec<String> = Vec::new();
    let skills = plugin.get("skills");
    let default_dir = join(&[root, "skills"]);
    let mut skill_roots: Vec<String> = Vec::new();
    if is_dir(&default_dir, host).await {
        skill_roots.push(default_dir.clone());
    }
    skill_roots.extend(manifest_paths(root, skills));
    // A plugin that is itself one skill and declares none (as `skills.rs` lists it).
    if skills.is_none() && !is_dir(&default_dir, host).await {
        skill_roots.push(root.to_owned());
    }
    for path in &skill_roots {
        let file = join(&[path, "SKILL.md"]);
        if is_file(&file, host).await {
            let declared = frontmatter_name(&file, host).await;
            skill_ids.push(claude_plugin_skill_name(plugin_name, last_segment(path), declared.as_deref()));
        } else {
            let folders = claude_skill_names_in(path, None).await;
            skill_ids.extend(folders.iter().map(|folder| claude_plugin_skill_name(plugin_name, folder, None)));
        }
    }
    unique(command_names.iter().map(|name| format!("{plugin_name}:{name}")).chain(skill_ids))
}

/// `cwd` and each ancestor, nearest first, up to the root of its git checkout and always stopping BELOW `home` (whose `.claude` is the
/// user scope).
async fn claude_project_dirs(cwd: &str, home: &str, fs: &dyn ClaudeNamesFs) -> Vec<String> {
    let mut dirs = Vec::new();
    let stop = resolve(&[home]);
    let mut dir = resolve(&[cwd]);
    while dir != stop {
        let parent = dirname(&dir);
        let is_last = parent == dir || kind_of(&join(&[&dir, ".git"]), fs).await.is_some();
        dirs.push(std::mem::replace(&mut dir, parent));
        if is_last {
            break;
        }
    }
    dirs
}

/// A small file's trimmed text; empty when it does not read.
async fn trimmed_text(file: &str, fs: &dyn ClaudeNamesFs) -> String {
    str16::trim(&read_text(file, fs).await.unwrap_or_default()).to_owned()
}

/// Whether both paths lead to one existing file: by identity, by name where the box tells none.
async fn is_same_file(a: &str, b: &str, fs: &dyn ClaudeNamesFs) -> bool {
    let stat = async |path| fs.stat(path, ProjectFsStatOptions::default()).await.ok().flatten();
    let (Some(one), Some(other)) = (stat(a).await, stat(b).await) else { return false };
    match (one.identity, other.identity) {
        (Some(one), Some(other)) => one == other,
        _ => a == b,
    }
}

/// The main checkout of the git checkout at `root`: `root` itself, unless it is a linked worktree (a `.git` FILE pointing at
/// `<common>/worktrees/<name>`, whose `gitdir` backlink comes back to it). `fs`: where the checkout is (a box project's box).
// Adapted from T3 Code (MIT): apps/server/src/provider/Drivers/ClaudeSkills.ts
pub async fn claude_main_checkout(root: &str, fs: Option<&dyn ClaudeNamesFs>) -> String {
    linked_main_checkout(root, or_host(fs)).await.unwrap_or_else(|| root.to_owned())
}

async fn linked_main_checkout(root: &str, fs: &dyn ClaudeNamesFs) -> Option<String> {
    let git_file = trimmed_text(&join(&[root, ".git"]), fs).await;
    let git_directory = fs.resolve_pointer(root, str16::trim(git_file.strip_prefix("gitdir:")?))?;
    let common_file = trimmed_text(&join(&[&git_directory, "commondir"]), fs).await;
    let worktree_file = trimmed_text(&join(&[&git_directory, "gitdir"]), fs).await;
    if common_file.is_empty() || worktree_file.is_empty() {
        return None;
    }
    let common_directory = fs.resolve_pointer(&git_directory, &common_file)?;
    let backlink = fs.resolve_pointer(&git_directory, &worktree_file)?;
    if dirname(&git_directory) != join(&[&common_directory, "worktrees"]) || !is_same_file(&backlink, &join(&[root, ".git"]), fs).await {
        return None;
    }
    Some(if basename(&common_directory) == ".git" { dirname(&common_directory) } else { common_directory })
}

/// The `.claude/<kind>` directories (`skills` or `commands`) a session in `cwd` loads as project scope, nearest first: those of its
/// `claude_project_dirs`, then the main checkout's when the cwd's checkout is a linked worktree whose root has none.
pub async fn claude_project_entry_dirs(cwd: &str, home: &str, kind: &str, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    let fs = or_host(fs);
    let mut dirs = claude_project_dirs(cwd, home, fs).await;
    if let Some(root) = dirs.last()
        && !is_dir(&join(&[root, ".claude", kind]), fs).await
    {
        dirs.extend(linked_main_checkout(root, fs).await);
    }
    dirs.iter().map(|dir| join(&[dir, ".claude", kind])).collect()
}

/// The project's own skill and command names, as Claude would list them for a session in `cwd`: those of its
/// [`claude_project_entry_dirs`]. `fs`: where the project's files are (a box project's box).
pub async fn claude_project_entry_names(cwd: &str, home: &str, fs: Option<&dyn ClaudeNamesFs>) -> Vec<String> {
    let mut names = Vec::new();
    for dir in claude_project_entry_dirs(cwd, home, "commands", fs).await {
        names.extend(claude_command_names_in(&dir, None, fs).await);
    }
    for dir in claude_project_entry_dirs(cwd, home, "skills", fs).await {
        names.extend(claude_skill_names_in(&dir, fs).await);
    }
    unique(names)
}

/// The object-valued entries of `map`.
fn objects_of(map: Doc) -> IndexMap<String, Doc> {
    let object = |(name, value)| match value {
        Value::Object(def) => Some((name, def)),
        _ => None,
    };
    map.into_iter().filter_map(object).collect()
}

/// The servers of every `.mcp.json` from `cwd` up to `/`, the nearest definition of a name winning: what a Global chat loads as
/// project scope. `fs`: where the project's files are (a box project's box).
pub async fn claude_project_mcp_servers(cwd: &str, fs: Option<&dyn ClaudeNamesFs>) -> IndexMap<String, Doc> {
    let mut found = Doc::new();
    let mut dir = resolve(&[cwd]);
    loop {
        let doc = read_json_object(&join(&[&dir, ".mcp.json"]), fs).await;
        for (name, def) in mcp_servers_of(doc.as_ref()) {
            if !found.contains_key(&name) {
                found.insert(name, Value::Object(def));
            }
        }
        let parent = dirname(&dir);
        if parent == dir {
            break;
        }
        dir = parent;
    }
    json::order_keys(&mut found);
    objects_of(found)
}

/// `{ mcpServers: { … } }` (or a bare map) → its object-valued entries.
pub fn mcp_servers_of(doc: Option<&Doc>) -> IndexMap<String, Doc> {
    let Some(doc) = doc else { return IndexMap::new() };
    let mut map = json::record(doc.get("mcpServers")).unwrap_or(doc).clone();
    json::order_keys(&mut map);
    // `__proto__` never becomes an own key of the plain object TS fills.
    json::delete(&mut map, "__proto__");
    objects_of(map)
}

/// `installed_plugins.json`'s plugin ids (`name@marketplace`) under a Claude config dir.
pub async fn claude_installed_plugin_ids(config_dir: &str) -> Vec<String> {
    let Some(doc) = read_json_object(&join(&[config_dir, "plugins", "installed_plugins.json"]), None).await else { return Vec::new() };
    let plugins = json::record(doc.get("plugins")).unwrap_or(&doc);
    json::keys(plugins).into_iter().filter(|id| id.contains('@')).map(str::to_owned).collect()
}

fn unique(values: impl IntoIterator<Item = String>) -> Vec<String> {
    values.into_iter().collect::<IndexSet<_>>().into_iter().collect()
}

#[cfg(test)]
#[path = "claude_names_test.rs"]
mod claude_names_test;
