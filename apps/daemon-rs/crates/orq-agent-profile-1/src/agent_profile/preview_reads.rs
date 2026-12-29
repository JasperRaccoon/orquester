//! Port of apps/daemon/src/agent-profile/preview-reads.ts
//!
//! The filesystem half of the approval-card reads: a directory's files in full with their SHA-256 and flags, a git checkout's commit, and
//! what a plugin directory ships.
//!
//! - Symlinks inside a tree are never followed: listed with their target text, flagged.
//! - A file is `text` when it is valid UTF-8 without NUL; `executable` when it has an exec bit, starts with `#!`, or carries ELF / Mach-O /
//!   PE magic (its text, if any, is still shown); anything else is `binary` (listed with size and hash only).
//! - Caps: [`PREVIEW_TREE_MAX_FILES`] files, [`PREVIEW_TREE_MAX_TEXT_BYTES`] bytes of text and [`PREVIEW_TREE_MAX_BYTES`] bytes read in
//!   all; past any of them the tree is `complete: false` and the card refuses (`PREVIEW_TOO_LARGE`) rather than show part of it. `.git` is
//!   skipped.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::agent_profile::{
    ProfilePluginHook, ProfilePluginMcpServer, ProfilePluginProvides, ProfilePreviewFile, ProfilePreviewFileFlag, ProfilePreviewTree,
};
use rt::crypto::sha256_hex;
use rt::fs::{lstat, open, read_file_to_string, readdir_types, readlink, realpath};
use rt::json::{Map, Value, is_record, keys, record};
use rt::path::{is_absolute, is_inside, join, relative, resolve};
use rt::{intl, sort, str16};

const PREVIEW_TREE_MAX_FILES: usize = 2_000;
/// Above the card's 1 MiB full-preview cap: a tree this large could never be shown anyway.
const PREVIEW_TREE_MAX_TEXT_BYTES: i64 = 2 * 1024 * 1024;
/// Every file is read whole to be hashed, the binaries the card only lists included.
const PREVIEW_TREE_MAX_BYTES: i64 = 64 * 1024 * 1024;

/// What a tree may still read.
struct PreviewBudget {
    bytes: i64,
    text_bytes: i64,
}
impl PreviewBudget {
    const NEW: Self = Self { bytes: PREVIEW_TREE_MAX_BYTES, text_bytes: PREVIEW_TREE_MAX_TEXT_BYTES };
}

fn has_executable_magic(bytes: &[u8]) -> bool {
    const MACH_O: [[u8; 4]; 5] =
        [[0xfe, 0xed, 0xfa, 0xce], [0xfe, 0xed, 0xfa, 0xcf], [0xce, 0xfa, 0xed, 0xfe], [0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe]];
    bytes.starts_with(b"#!") || bytes.starts_with(b"\x7fELF") || MACH_O.iter().any(|magic| bytes.starts_with(magic)) || bytes.starts_with(b"MZ")
}

/// One regular file as a preview shows it; `None` when it does not fit in what `budget` has left.
async fn preview_file(path: &str, rel: &str, mode: i64, budget: &mut PreviewBudget) -> rt::Result<Option<ProfilePreviewFile>> {
    let handle = open(path, "r").await?;
    let read = async {
        if handle.stat().await?.size > budget.bytes {
            return Ok(None);
        }
        handle.read_file().await.map(Some)
    }
    .await;
    handle.close().await?;
    let Some(bytes) = read? else { return Ok(None) };
    let size = bytes.len() as i64;
    budget.bytes -= size;
    let sha256 = sha256_hex(&bytes);
    let executable = (mode & 0o111) != 0 || has_executable_magic(&bytes);
    // `TextDecoder` drops a leading BOM.
    let text = String::from_utf8(bytes).ok().filter(|text| !text.contains('\0'));
    let text = text.map(|text| text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text));
    if text.is_some() {
        if size > budget.text_bytes {
            return Ok(None);
        }
        budget.text_bytes -= size;
    }
    let flag = match () {
        () if executable => Some(ProfilePreviewFileFlag::Executable),
        () if text.is_none() => Some(ProfilePreviewFileFlag::Binary),
        () => None,
    };
    Ok(Some(ProfilePreviewFile { path: rel.to_owned(), size, sha256, flag, target: None, text }))
}

/// Every file under `root` (a directory, or one file), sorted by path. `root` itself may be a symlink (a shared skills dir); nothing below
/// it is followed.
pub async fn read_preview_tree(root: &str) -> rt::Result<ProfilePreviewTree> {
    let base = realpath(root).await?;
    let top = lstat(&base).await?;
    let mut budget = PreviewBudget::NEW;
    if top.is_file() {
        let name = base.rsplit('/').next().unwrap_or("file");
        let file = preview_file(&base, name, top.mode, &mut budget).await?;
        return Ok(ProfilePreviewTree { complete: file.is_some(), files: file.into_iter().collect() });
    }
    let mut files: Vec<ProfilePreviewFile> = Vec::new();
    let mut stack = vec![base.clone()];
    while let Some(dir) = stack.pop() {
        let mut entries = readdir_types(&dir).await?;
        sort::sort_by(&mut entries, |a, b| intl::locale_compare(&a.name, &b.name));
        for entry in entries {
            if entry.name == ".git" {
                continue;
            }
            let path = join(&[&dir, &entry.name]);
            let rel = relative(&base, &path);
            if files.len() >= PREVIEW_TREE_MAX_FILES {
                return Ok(ProfilePreviewTree { files, complete: false });
            }
            if entry.is_directory() {
                stack.push(path);
            } else if entry.is_symbolic_link() {
                let target = readlink(&path).await?;
                files.push(ProfilePreviewFile {
                    path: rel,
                    size: target.len() as i64,
                    sha256: sha256_hex(&target),
                    flag: Some(ProfilePreviewFileFlag::Symlink),
                    target: Some(target),
                    text: None,
                });
            } else if entry.is_file() {
                let mode = lstat(&path).await?.mode;
                let Some(file) = preview_file(&path, &rel, mode, &mut budget).await? else {
                    return Ok(ProfilePreviewTree { files, complete: false });
                };
                files.push(file);
            }
        }
    }
    sort::sort_by(&mut files, |a, b| intl::locale_compare(&a.path, &b.path));
    Ok(ProfilePreviewTree { files, complete: true })
}

/// The commit a git checkout is at, read from `.git` without running git (a worktree's `.git` file, a symbolic `HEAD`, loose and packed
/// refs); `None` when `dir` is not a checkout or cannot be read.
pub async fn read_git_commit(dir: &str) -> Option<String> {
    let is_sha = |text: &str| rt::re!(r"^[0-9a-f]{40,64}$").test(text);
    let mut git_dir = join(&[dir, ".git"]);
    if lstat(&git_dir).await.ok()?.is_file() {
        let text = read_file_to_string(&git_dir).await.ok()?;
        let pointer = rt::re!(r"^gitdir:\s*(.+)\s*$", "m").exec(&text)?.str(1).to_owned();
        git_dir = if is_absolute(&pointer) { pointer } else { resolve(&[dir, &pointer]) };
    }
    let head = read_file_to_string(&join(&[&git_dir, "HEAD"])).await.ok()?;
    let head = str16::trim(&head);
    if is_sha(head) {
        return Some(head.to_owned());
    }
    let r#ref = rt::re!(r"^ref:\s*(\S+)$").exec(head)?.str(1);
    if r#ref.contains("..") {
        return None;
    }
    let common_dir = match read_file_to_string(&join(&[&git_dir, "commondir"])).await {
        Ok(text) => resolve(&[&git_dir, str16::trim(&text)]),
        Err(_) => git_dir.clone(),
    };
    for root in [&git_dir, &common_dir] {
        // An error: not a loose ref here.
        if let Ok(loose) = read_file_to_string(&join(&[root, r#ref])).await {
            let loose = str16::trim(&loose);
            if is_sha(loose) {
                return Some(loose.to_owned());
            }
        }
        // An error: no packed refs here.
        if let Ok(packed) = read_file_to_string(&join(&[root, "packed-refs"])).await {
            for line in packed.split('\n') {
                let mut words = rt::re!(r"\s+").split(str16::trim(line)).into_iter();
                let (sha, name) = (words.next(), words.next());
                if let Some(sha) = sha.filter(|sha| name == Some(r#ref) && is_sha(sha)) {
                    return Some(sha.to_owned());
                }
            }
        }
    }
    None
}

/// `./hooks/x.json` / `${CLAUDE_PLUGIN_ROOT}/hooks/x.json` → `hooks/x.json`; `./extras/` → `extras`; `.` → `""` (the tree's paths).
fn normalise_plugin_path(path: &str) -> String {
    let path = rt::re!(r"^\$\{CLAUDE_PLUGIN_ROOT\}\/").replace(path, "");
    let path = rt::re!(r"^(\.(\/+|$))+").replace(&path, "");
    let path = rt::re!(r"\/+", "g").replace(&path, "/");
    path.strip_suffix('/').map(str::to_owned).unwrap_or(path)
}

fn text_of<'t>(tree: &'t ProfilePreviewTree, path: &str) -> Option<&'t str> {
    tree.files.iter().find(|file| file.path == path)?.text.as_deref()
}

fn parse_json(text: Option<&str>) -> Option<Value> {
    rt::json::parse(text?).ok()
}

fn hooks_of(doc: Option<&Value>) -> Vec<ProfilePluginHook> {
    let Some(doc) = record(doc) else { return Vec::new() };
    let hooks = record(doc.get("hooks")).unwrap_or(doc);
    let mut out = Vec::new();
    for (event, groups) in hooks {
        for group in groups.as_array().into_iter().flatten() {
            let Some(fields) = record(Some(group)) else { continue };
            let handlers = fields.get("hooks").and_then(Value::as_array).map_or(std::slice::from_ref(group), Vec::as_slice);
            let matcher = fields.get("matcher").and_then(Value::as_str).filter(|matcher| !matcher.is_empty());
            for handler in handlers {
                if let Some(command) = record(Some(handler)).and_then(|handler| handler.get("command")?.as_str()) {
                    out.push(ProfilePluginHook { event: event.clone(), matcher: matcher.map(str::to_owned), command: command.to_owned() });
                }
            }
        }
    }
    out
}

fn mcp_servers_of(map: Option<&Value>) -> Vec<ProfilePluginMcpServer> {
    let Some(map) = record(map) else { return Vec::new() };
    let servers = record(map.get("mcpServers")).unwrap_or(map);
    let keys_of = |value: Option<&Value>| record(value).map(keys).unwrap_or_default().into_iter().map(str::to_owned).collect();
    let text = |def: &Map<String, Value>, key: &str| def.get(key).and_then(Value::as_str).map(str::to_owned);
    servers
        .iter()
        .filter_map(|(name, def)| {
            let def = record(Some(def))?;
            Some(ProfilePluginMcpServer {
                name: name.clone(),
                command: text(def, "command"),
                args: def.get("args").and_then(Value::as_array).map(|args| args.iter().map(rt::json::string).collect()),
                url: text(def, "url"),
                env_keys: keys_of(def.get("env")),
                header_keys: keys_of(def.get("headers")),
            })
        })
        .collect()
}

/// What a field of the manifests holds: an inline object, a path in the plugin, or a list of these.
fn values_of<'m>(manifests: &'m [Value], field: &str) -> Vec<&'m Value> {
    let values = manifests.iter().filter_map(|manifest| manifest.get(field));
    values.flat_map(|value| value.as_array().map_or(std::slice::from_ref(value), Vec::as_slice)).collect()
}
fn paths_of(manifests: &[Value], field: &str) -> Vec<String> {
    values_of(manifests, field).into_iter().filter_map(Value::as_str).map(normalise_plugin_path).collect()
}

/// What a field of the manifests declares (a path names a JSON file in the plugin), after the default file.
fn declared(tree: &ProfilePreviewTree, manifests: &[Value], field: &str, default_path: &str) -> Vec<Value> {
    let values = values_of(manifests, field);
    let mut paths = IndexSet::from([default_path.to_owned()]);
    paths.extend(paths_of(manifests, field));
    let files = paths.iter().filter_map(|path| parse_json(text_of(tree, path)));
    files.chain(values.into_iter().filter(|value| is_record(value)).cloned()).collect()
}

/// Adds to `all` what it does not hold yet.
fn add_distinct<T: PartialEq>(all: &mut Vec<T>, own: Vec<T>) {
    for item in own {
        if !all.contains(&item) {
            all.push(item);
        }
    }
}

/// Where a plugin keeps its manifest: Claude, Codex, then Grok's two places.
const PLUGIN_MANIFESTS: [&str; 4] = [".claude-plugin/plugin.json", ".codex-plugin/plugin.json", ".grok-plugin/plugin.json", "plugin.json"];

/// `path` inside the folder `dir` (`""` is the plugin's root), relative to it; `None` when it is not.
fn inside_folder<'p>(dir: &str, path: &'p str) -> Option<&'p str> {
    if dir.is_empty() { Some(path) } else { path.strip_prefix(dir)?.strip_prefix('/') }
}

/// What a plugin ships, from its files (Claude's layout, which Codex and Grok plugins share): `skills/<n>/SKILL.md`, `commands/**.md`,
/// `agents/*.md`, `hooks/hooks.json`, `.mcp.json`, and the fields of its manifests: `hooks` / `mcpServers` are inline objects, or path
/// strings (one or a list) naming files inside the plugin; `skills`, `commands` and `agents` are such paths, or a map of commands. Each
/// agent reads another manifest first, so all of them count (as does `entry`, what the marketplace's catalogue declares:
/// `PluginSourceLocation::entry`), and every distinct definition under one server name is listed.
pub fn plugin_provides_of(tree: &ProfilePreviewTree, entry: Option<&Map<String, Value>>) -> ProfilePluginProvides {
    let mut manifests: Vec<Value> = PLUGIN_MANIFESTS.iter().filter_map(|path| parse_json(text_of(tree, path))).filter(is_record).collect();
    manifests.extend(entry.cloned().map(Value::Object));
    let mut skills: IndexSet<String> = IndexSet::new();
    let (mut commands, mut agents) = (IndexSet::new(), IndexSet::new());
    let stem = |path: &str, folder: &str| str16::slice(path, folder.len() as i64, -3).into_owned();
    for file in &tree.files {
        if let Some(skill) = rt::re!(r"^skills\/([^/]+)\/SKILL\.md$", "i").exec(&file.path) {
            skills.insert(skill.str(1).to_owned());
        } else if rt::re!(r"^commands\/.+\.md$", "i").test(&file.path) {
            commands.insert(stem(&file.path, "commands/"));
        } else if rt::re!(r"^agents\/[^/]+\.md$", "i").test(&file.path) {
            agents.insert(stem(&file.path, "agents/"));
        }
    }
    let paths = |field| paths_of(&manifests, field);
    let (skill_dirs, command_paths, agent_paths) = (paths("skills"), paths("commands"), paths("agents"));
    let mut declared_skills = IndexSet::new();
    let last = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
    let markdown = tree.files.iter().map(|file| file.path.as_str()).filter(|path| rt::re!(r"\.md$", "i").test(path));
    for path in markdown {
        for dir in &skill_dirs {
            let Some(skill) = rt::re!(r"^(?:([^/]+)\/)?SKILL\.md$", "i").exec(inside_folder(dir, path).unwrap_or_default()) else { continue };
            // A path that is itself the skill's folder names it; the plugin's root has no name.
            let own = if dir.is_empty() { "SKILL".to_owned() } else { last(dir) };
            declared_skills.insert(skill.get(1).map_or(own, str::to_owned));
        }
        for command in &command_paths {
            if command == path {
                commands.insert(stem(&last(path), ""));
            } else if let Some(inside) = inside_folder(command, path) {
                commands.insert(stem(inside, ""));
            }
        }
        if agent_paths.iter().any(|agent| agent == path) {
            agents.insert(stem(&last(path), ""));
        }
    }
    if declared_skills.is_empty() || !entry.is_some_and(|entry| entry.contains_key("onlyListedSkills")) {
        declared_skills.extend(skills);
    }
    commands.extend(values_of(&manifests, "commands").into_iter().filter_map(Value::as_object).flat_map(keys).map(str::to_owned));
    let (mut hooks, mut mcp_servers) = (Vec::new(), Vec::new());
    for doc in declared(tree, &manifests, "hooks", "hooks/hooks.json") {
        add_distinct(&mut hooks, hooks_of(Some(&doc)));
    }
    for doc in declared(tree, &manifests, "mcpServers", ".mcp.json") {
        add_distinct(&mut mcp_servers, mcp_servers_of(Some(&doc)));
    }
    let sorted = |names: IndexSet<String>| {
        let mut names: Vec<String> = names.into_iter().collect();
        sort::sort(&mut names);
        names
    };
    ProfilePluginProvides { skills: sorted(declared_skills), commands: sorted(commands), agents: sorted(agents), hooks, mcp_servers }
}

/// A directory that is itself a plugin's root (it holds a manifest).
async fn is_plugin_root(dir: &str) -> bool {
    for manifest in PLUGIN_MANIFESTS {
        // An error: not this layout.
        if lstat(&join(&[dir, manifest])).await.is_ok_and(|st| st.is_file()) {
            return true;
        }
    }
    false
}

/// The plugin cache (`…/plugins/cache`) when `path`, as the agent names it, is Codex's unversioned `…/plugins/cache/<marketplace>/<name>`,
/// whose children are installed versions; else `None`: any other plugin directory (Claude's versioned `installPath`, Grok's) is the plugin
/// itself.
fn versioned_plugin_cache(path: &str) -> Option<String> {
    let dir = resolve(&[path]);
    let cache = dir.rsplitn(3, '/').nth(2)?;
    cache.ends_with("/plugins/cache").then(|| cache.to_owned())
}

/// Why a path cannot be read, in words: ENOENT is "cache missing"; anything else is its code.
fn unreadable_reason(error: &rt::Error) -> String {
    match error.code() {
        Some("ENOENT" | "ENOTDIR") => "cache missing".to_owned(),
        code => code.unwrap_or(error.message()).to_owned(),
    }
}

/// What [`read_installed_plugin`] returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPluginRead {
    pub tree: ProfilePreviewTree,
    /// `None` for a plugin that is one file: its text says what it does.
    pub provides: Option<ProfilePluginProvides>,
    /// Why the files cannot be read; `tree` is then empty and `complete`.
    pub unreadable: Option<String>,
}
impl InstalledPluginRead {
    fn of(tree: ProfilePreviewTree, entry: Option<&Map<String, Value>>) -> Self {
        Self { provides: Some(plugin_provides_of(&tree, entry)), tree, unreadable: None }
    }
    fn unreadable(reason: &str) -> Self {
        let tree = ProfilePreviewTree { files: Vec::new(), complete: true };
        Self { tree, provides: Some(ProfilePluginProvides::default()), unreadable: Some(format!("contents not readable ({reason})")) }
    }
}

/// What [`version_dirs`] returns.
struct VersionDirs {
    /// By name; a symlink that stays inside the plugin cache is resolved.
    children: IndexMap<String, String>,
    /// The names of the symlinks that lead out of the plugin cache: never followed.
    outside: Vec<String>,
}

/// The version directories in the plugin directory `real`. `cache` is resolved here: an account home that reaches the cache through a
/// symlink still finds its own sibling versions inside it.
async fn version_dirs(real: &str, cache: &str) -> rt::Result<VersionDirs> {
    let cache_root = realpath(cache).await.unwrap_or_else(|_| real.to_owned());
    let mut dirs = VersionDirs { children: IndexMap::new(), outside: Vec::new() };
    for entry in readdir_types(real).await? {
        if entry.name.starts_with('.') {
            continue;
        }
        let child = join(&[real, &entry.name]);
        if entry.is_directory() {
            dirs.children.insert(entry.name, child);
        } else if entry.is_symbolic_link() {
            let Ok(target) = realpath(&child).await else { continue };
            if !lstat(&target).await?.is_directory() {
                continue;
            }
            if is_inside(&cache_root, &target) {
                dirs.children.insert(entry.name, target);
            } else {
                dirs.outside.push(entry.name);
            }
        }
    }
    Ok(dirs)
}

/// An installed plugin's files and what it ships. `path` is where the agent keeps the plugin: its directory (Claude's versioned
/// `installPath`, with or without a manifest), one module file (OpenCode), or (Codex) the unversioned `plugins/cache/<marketplace>/<name>`
/// whose children are its installed versions. Then the version the agent reports is read, else the only child, else every child (each under
/// `<version>/`). A version directory that is a symlink is followed only when its realpath stays inside the plugin cache. An unreadable
/// plugin is never an error: a missing cache, a permission error, a symlink leading out or a directory with nothing of a plugin in it is
/// `unreadable` (empty files), and enabling such a plugin still cards. `entry`: see [`plugin_provides_of`].
pub async fn read_installed_plugin(path: &str, version: Option<&str>, entry: Option<&Map<String, Value>>) -> InstalledPluginRead {
    try_read_installed_plugin(path, version, entry).await.unwrap_or_else(|error| InstalledPluginRead::unreadable(&unreadable_reason(&error)))
}

async fn try_read_installed_plugin(path: &str, version: Option<&str>, entry: Option<&Map<String, Value>>) -> rt::Result<InstalledPluginRead> {
    let real = realpath(path).await?;
    if !lstat(&real).await?.is_directory() {
        // Any other file is the agent's config that lists the plugin (it may hold secrets), not the plugin.
        if !is_plugin_module(path) {
            return Ok(InstalledPluginRead::unreadable("cache missing"));
        }
        return Ok(InstalledPluginRead { tree: read_preview_tree(&real).await?, provides: None, unreadable: None });
    }
    let is_root = is_plugin_root(&real).await;
    let Some(cache) = versioned_plugin_cache(path).filter(|_| !is_root) else {
        let read = InstalledPluginRead::of(read_preview_tree(&real).await?, entry);
        if !is_root && read.tree.complete && read.provides == Some(ProfilePluginProvides::default()) {
            return Ok(InstalledPluginRead::unreadable(if read.tree.files.is_empty() { "cache empty" } else { "no plugin manifest" }));
        }
        return Ok(read);
    };
    let VersionDirs { children, outside } = version_dirs(&real, &cache).await?;
    // The version the agent reports, else every child there is (one, usually).
    if let Some(dir) = version.and_then(|version| children.get(version)) {
        return Ok(InstalledPluginRead::of(read_preview_tree(dir).await?, None));
    }
    if let Some(name) = outside.iter().find(|name| version == Some(name.as_str())).or(outside.first()) {
        return Ok(InstalledPluginRead::unreadable(&format!("the version directory \"{name}\" leads outside the plugin cache")));
    }
    let mut versions: Vec<(&str, &str)> = children.iter().map(|(name, dir)| (name.as_str(), dir.as_str())).collect();
    sort::sort_by(&mut versions, |a, b| str16::compare(a.0, b.0));
    match versions.as_slice() {
        [] => Ok(InstalledPluginRead::unreadable("cache empty")),
        [(_, dir)] => Ok(InstalledPluginRead::of(read_preview_tree(dir).await?, None)),
        _ => read_versions(&versions).await,
    }
}

/// An OpenCode plugin's module file, or the copy of one the stash keeps (`payload`) while it is off.
fn is_plugin_module(path: &str) -> bool {
    [".js", ".ts", "/payload"].iter().any(|end| path.ends_with(end))
}

/// The ONE directory holding an installed plugin's files (Agent Profiles copy it into a profile): `path` itself when it is a plugin root or
/// has no version directories, else (Codex's unversioned `plugins/cache/<marketplace>/<name>`) the version the agent reports, else its only
/// version. A realpath; a version reached through a symlink must stay inside the plugin cache. Fails with a plain `Error` saying why there is
/// no single directory.
pub async fn installed_plugin_root(path: &str, version: Option<&str>) -> rt::Result<String> {
    let real = realpath(path).await?;
    let Some(cache) = versioned_plugin_cache(path) else { return Ok(real) };
    if !lstat(&real).await?.is_directory() || is_plugin_root(&real).await {
        return Ok(real);
    }
    let VersionDirs { children, .. } = version_dirs(&real, &cache).await?;
    if let Some(dir) = version.and_then(|version| children.get(version)) {
        return Ok(dir.clone());
    }
    match children.len() {
        0 => Ok(real),
        1 => Ok(children.into_values().next().unwrap_or(real)),
        many => Err(rt::Error::new(format!("it has {many} installed versions and none is reported"))),
    }
}

/// Several versions and none reported: every one, each under `<version>/`. `versions`: names and directories.
async fn read_versions(versions: &[(&str, &str)]) -> rt::Result<InstalledPluginRead> {
    let mut tree = ProfilePreviewTree { files: Vec::new(), complete: true };
    let mut provides = ProfilePluginProvides::default();
    for (child, dir) in versions {
        let own_tree = read_preview_tree(dir).await?;
        let own = plugin_provides_of(&own_tree, None);
        tree.complete &= own_tree.complete;
        tree.files.extend(own_tree.files.into_iter().map(|file| ProfilePreviewFile { path: format!("{child}/{}", file.path), ..file }));
        add_distinct(&mut provides.skills, own.skills);
        add_distinct(&mut provides.commands, own.commands);
        add_distinct(&mut provides.agents, own.agents);
        provides.hooks.extend(own.hooks);
        // Two versions may run different command lines under one name.
        add_distinct(&mut provides.mcp_servers, own.mcp_servers);
    }
    Ok(InstalledPluginRead { tree, provides: Some(provides), unreadable: None })
}

#[cfg(test)]
#[path = "preview_reads_test.rs"]
mod preview_reads_test;
