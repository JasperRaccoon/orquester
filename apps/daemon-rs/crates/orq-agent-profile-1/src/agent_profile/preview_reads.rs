//! Port of apps/daemon/src/agent-profile/preview-reads.ts
//!
//! The filesystem half of the approval-card reads: a directory's files in full with their SHA-256 and flags, a git checkout's commit, and
//! what a plugin directory ships.
//!
//! - Symlinks inside a tree are never followed: listed with their target text, flagged.
//! - A file is `text` when it is valid UTF-8 without NUL; `executable` when it has an exec bit, starts with `#!`, or carries ELF / Mach-O /
//!   PE magic (its text, if any, is still shown); anything else is `binary` (listed with size and hash only).
//! - Caps: [`PREVIEW_TREE_MAX_FILES`] files and [`PREVIEW_TREE_MAX_BYTES`] bytes of text; past either the tree is `complete: false` and the
//!   card refuses (`PREVIEW_TOO_LARGE`) rather than show part of it. `.git` is skipped.
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::agent_profile::{
    ProfilePluginHook, ProfilePluginMcpServer, ProfilePluginProvides, ProfilePreviewFile, ProfilePreviewFileFlag, ProfilePreviewTree,
};
use rt::crypto::sha256_hex;
use rt::fs::{lstat, open, read_file_to_string, readdir_types, readlink, realpath};
use rt::json::{Map, Value, is_record, keys, record};
use rt::path::{is_absolute, join, relative, resolve};
use rt::{intl, sort, str16};

const PREVIEW_TREE_MAX_FILES: usize = 2_000;
/// Above the card's 1 MiB full-preview cap: a tree this large could never be shown anyway.
const PREVIEW_TREE_MAX_BYTES: i64 = 2 * 1024 * 1024;

fn has_executable_magic(bytes: &[u8]) -> bool {
    const MACH_O: [[u8; 4]; 5] =
        [[0xfe, 0xed, 0xfa, 0xce], [0xfe, 0xed, 0xfa, 0xcf], [0xce, 0xfa, 0xed, 0xfe], [0xcf, 0xfa, 0xed, 0xfe], [0xca, 0xfe, 0xba, 0xbe]];
    bytes.starts_with(b"#!") || bytes.starts_with(b"\x7fELF") || MACH_O.iter().any(|magic| bytes.starts_with(magic)) || bytes.starts_with(b"MZ")
}

/// One regular file as a preview shows it; `None` when it is larger than what `budget` has left.
async fn preview_file(path: &str, rel: &str, mode: i64, budget: &mut i64) -> rt::Result<Option<ProfilePreviewFile>> {
    let handle = open(path, "r").await?;
    let read = async {
        if handle.stat().await?.size > *budget {
            return Ok(None);
        }
        handle.read_file().await.map(Some)
    }
    .await;
    handle.close().await?;
    let Some(bytes) = read? else { return Ok(None) };
    let size = bytes.len() as i64;
    *budget -= size;
    let sha256 = sha256_hex(&bytes);
    let executable = (mode & 0o111) != 0 || has_executable_magic(&bytes);
    // `TextDecoder` drops a leading BOM.
    let text = String::from_utf8(bytes).ok().filter(|text| !text.contains('\0'));
    let text = text.map(|text| text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text));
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
    let mut budget = PREVIEW_TREE_MAX_BYTES;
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

/// `./hooks/x.json` / `${CLAUDE_PLUGIN_ROOT}/hooks/x.json` → `hooks/x.json` (the tree's paths).
fn normalise_plugin_path(path: &str) -> String {
    let path = rt::re!(r"^\$\{CLAUDE_PLUGIN_ROOT\}\/").replace(path, "");
    let path = rt::re!(r"^(\.\/)+").replace(&path, "");
    rt::re!(r"\/+", "g").replace(&path, "/")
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

/// What a manifest field declares: an inline object, or a path (or list of paths) to a JSON file in the plugin; and the default file.
fn declared(tree: &ProfilePreviewTree, value: Option<&Value>, default_path: &str) -> Vec<Option<Value>> {
    let mut docs = Vec::new();
    let paths: Vec<&str> = match value {
        Some(Value::String(path)) => vec![path],
        Some(Value::Array(entries)) => entries.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !paths.iter().any(|path| *path == default_path || normalise_plugin_path(path) == default_path) {
        docs.push(parse_json(text_of(tree, default_path)));
    }
    docs.extend(paths.iter().map(|path| parse_json(text_of(tree, &normalise_plugin_path(path)))));
    if let Some(value) = value.filter(|value| is_record(value)) {
        docs.push(Some(value.clone()));
    }
    docs
}

/// What a plugin ships, from its files (Claude's layout, which Codex and Grok plugins share): `skills/<n>/SKILL.md`, `commands/**.md`,
/// `agents/*.md`, `hooks/hooks.json`, `.mcp.json`, and the manifest's `hooks` / `mcpServers`: inline objects, or path strings (one or a
/// list) naming files inside the plugin. Every file is listed in the tree anyway; this is the summary the card leads with.
pub fn plugin_provides_of(tree: &ProfilePreviewTree) -> ProfilePluginProvides {
    let manifest = parse_json(text_of(tree, ".claude-plugin/plugin.json").or_else(|| text_of(tree, ".codex-plugin/plugin.json")));
    let mut skills: IndexSet<&str> = IndexSet::new();
    let (mut commands, mut agents) = (Vec::new(), Vec::new());
    let stem = |path: &str, folder: &str| str16::slice(path, folder.len() as i64, -3).into_owned();
    for file in &tree.files {
        if let Some(skill) = rt::re!(r"^skills\/([^/]+)\/SKILL\.md$", "i").exec(&file.path) {
            skills.insert(skill.str(1));
        } else if rt::re!(r"^commands\/.+\.md$", "i").test(&file.path) {
            commands.push(stem(&file.path, "commands/"));
        } else if rt::re!(r"^agents\/[^/]+\.md$", "i").test(&file.path) {
            agents.push(stem(&file.path, "agents/"));
        }
    }
    let field = |name: &str| record(manifest.as_ref()).and_then(|manifest| manifest.get(name));
    let hooks = declared(tree, field("hooks"), "hooks/hooks.json").iter().flat_map(|doc| hooks_of(doc.as_ref())).collect();
    let mut servers: IndexMap<String, ProfilePluginMcpServer> = IndexMap::new();
    for doc in declared(tree, field("mcpServers"), ".mcp.json") {
        for server in mcp_servers_of(doc.as_ref()) {
            servers.insert(server.name.clone(), server);
        }
    }
    let mut skills: Vec<String> = skills.into_iter().map(str::to_owned).collect();
    sort::sort(&mut skills);
    sort::sort(&mut commands);
    sort::sort(&mut agents);
    ProfilePluginProvides { skills, commands, agents, hooks, mcp_servers: servers.into_values().collect() }
}

/// A directory that is itself a plugin's root (it holds a manifest).
async fn is_plugin_root(dir: &str) -> bool {
    for manifest in [".claude-plugin/plugin.json", ".codex-plugin/plugin.json"] {
        // An error: not this layout.
        if lstat(&join(&[dir, manifest])).await.is_ok_and(|st| st.is_file()) {
            return true;
        }
    }
    false
}

/// The plugin cache a plugin directory lives in: the `…/plugins/cache` ancestor both Claude (`plugins/cache/<mkt>/<name>/<version>`) and
/// Codex (`plugins/cache/<mkt>/<name>`) use, else the directory itself. A symlinked version directory is followed only into it.
fn plugin_cache_root(dir: &str) -> String {
    let parts: Vec<&str> = dir.split('/').collect();
    match parts.windows(2).rposition(|pair| pair == ["plugins", "cache"]) {
        Some(i) => parts.iter().take(i + 2).copied().collect::<Vec<_>>().join("/"),
        None => dir.to_owned(),
    }
}

fn inside_dir(root: &str, path: &str) -> bool {
    path == root || if root.ends_with('/') { path.starts_with(root) } else { path.starts_with(&format!("{root}/")) }
}

/// Why a path cannot be read, in words: ENOENT is "cache missing"; anything else names its code.
fn unreadable_reason(error: &rt::Error) -> String {
    match error.code() {
        Some("ENOENT" | "ENOTDIR") => "contents not readable (cache missing)".to_owned(),
        code => format!("contents not readable ({})", code.unwrap_or(error.message())),
    }
}

/// What [`read_installed_plugin`] returns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPluginRead {
    pub tree: ProfilePreviewTree,
    pub provides: ProfilePluginProvides,
    /// Why the files cannot be read; `tree` is then empty and `complete`.
    pub unreadable: Option<String>,
}
impl InstalledPluginRead {
    fn of(tree: ProfilePreviewTree) -> Self {
        Self { provides: plugin_provides_of(&tree), tree, unreadable: None }
    }
    fn unreadable(reason: impl Into<String>) -> Self {
        let tree = ProfilePreviewTree { files: Vec::new(), complete: true };
        Self { tree, provides: ProfilePluginProvides::default(), unreadable: Some(reason.into()) }
    }
}

/// An installed plugin's files and what it ships. `path` is the plugin's install directory as the agent reports it: a plugin root (Claude's
/// versioned `installPath`), or (Codex) the unversioned `plugins/cache/<marketplace>/<name>` whose children are its installed versions. Then
/// the version the agent reports is read, else the only child, else every child (each under `<version>/`). A version directory that is a
/// symlink is followed only when its realpath stays inside the plugin cache. An unreadable plugin is never an error: a missing cache, a
/// permission error or a symlink leading out is `unreadable` (empty files), and enabling such a plugin still cards.
pub async fn read_installed_plugin(path: &str, version: Option<&str>) -> InstalledPluginRead {
    try_read_installed_plugin(path, version).await.unwrap_or_else(|error| InstalledPluginRead::unreadable(unreadable_reason(&error)))
}

async fn try_read_installed_plugin(path: &str, version: Option<&str>) -> rt::Result<InstalledPluginRead> {
    let real = realpath(path).await?;
    if !lstat(&real).await?.is_directory() {
        return Ok(InstalledPluginRead::unreadable("contents not readable (cache missing)"));
    }
    if is_plugin_root(&real).await {
        return Ok(InstalledPluginRead::of(read_preview_tree(&real).await?));
    }
    // The cache root as the agent names it (`…/plugins/cache` on the unresolved path), then resolved: an account home that reaches the cache
    // through a symlink still finds its own sibling versions inside it.
    let cache_root = realpath(&plugin_cache_root(&resolve(&[path]))).await.unwrap_or_else(|_| real.clone());
    // Version directories, and symlinks to one that stay inside the plugin cache.
    let mut children: IndexMap<String, String> = IndexMap::new();
    for entry in readdir_types(&real).await? {
        if entry.name.starts_with('.') {
            continue;
        }
        let child = join(&[&real, &entry.name]);
        if entry.is_directory() {
            children.insert(entry.name, child);
        } else if entry.is_symbolic_link() {
            let Ok(target) = realpath(&child).await else { continue };
            if !lstat(&target).await?.is_directory() {
                continue;
            }
            if !inside_dir(&cache_root, &target) {
                let reason = format!("contents not readable (the version directory \"{}\" leads outside the plugin cache)", entry.name);
                return Ok(InstalledPluginRead::unreadable(reason));
            }
            children.insert(entry.name, target);
        }
    }
    // The version the agent reports, else every child there is (one, usually).
    let mut chosen: Vec<(&str, &str)> = children.iter().map(|(name, dir)| (name.as_str(), dir.as_str())).collect();
    sort::sort_by(&mut chosen, |a, b| str16::compare(a.0, b.0));
    if let Some((name, dir)) = version.and_then(|version| children.get_key_value(version)) {
        chosen = vec![(name, dir)];
    }
    match chosen.as_slice() {
        [] => Ok(InstalledPluginRead::unreadable("contents not readable (cache empty)")),
        [(_, dir)] => Ok(InstalledPluginRead::of(read_preview_tree(dir).await?)),
        _ => read_versions(&chosen).await,
    }
}

/// The ONE directory holding an installed plugin's files (Agent Profiles copy it into a profile): `path` itself when it is a plugin root or
/// has no version directories, else (Codex's unversioned `plugins/cache/<marketplace>/<name>`) the version the agent reports, else its only
/// version. A realpath; a version reached through a symlink must stay inside the plugin cache. Fails with a plain `Error` saying why there is
/// no single directory.
pub async fn installed_plugin_root(path: &str, version: Option<&str>) -> rt::Result<String> {
    let real = realpath(path).await?;
    if !lstat(&real).await?.is_directory() || is_plugin_root(&real).await {
        return Ok(real);
    }
    // Only an agent's plugin cache (`…/plugins/cache/…`) holds version directories.
    let named = resolve(&[path]);
    let named_cache = plugin_cache_root(&named);
    if named_cache == named {
        return Ok(real);
    }
    let cache_root = realpath(&named_cache).await.unwrap_or_else(|_| real.clone());
    let mut children: IndexMap<String, String> = IndexMap::new();
    for entry in readdir_types(&real).await? {
        if entry.name.starts_with('.') {
            continue;
        }
        let child = join(&[&real, &entry.name]);
        if entry.is_directory() {
            children.insert(entry.name, child);
        } else if entry.is_symbolic_link() {
            let Ok(target) = realpath(&child).await else { continue };
            if lstat(&target).await?.is_directory() && inside_dir(&cache_root, &target) {
                children.insert(entry.name, target);
            }
        }
    }
    if let Some(dir) = version.and_then(|version| children.get(version)) {
        return Ok(dir.clone());
    }
    match children.len() {
        0 => Ok(real),
        1 => Ok(children.into_values().next().unwrap_or(real)),
        many => Err(rt::Error::new(format!("it has {many} installed versions and none is reported"))),
    }
}

/// Several versions and none reported: every one, each under `<version>/`. `chosen`: names and directories.
async fn read_versions(chosen: &[(&str, &str)]) -> rt::Result<InstalledPluginRead> {
    fn add<T: PartialEq>(all: &mut Vec<T>, own: Vec<T>) {
        let new: Vec<T> = own.into_iter().filter(|item| !all.contains(item)).collect();
        all.extend(new);
    }
    let mut tree = ProfilePreviewTree { files: Vec::new(), complete: true };
    let mut provides = ProfilePluginProvides::default();
    for (child, dir) in chosen {
        let own_tree = read_preview_tree(dir).await?;
        let own = plugin_provides_of(&own_tree);
        tree.complete &= own_tree.complete;
        tree.files.extend(own_tree.files.into_iter().map(|file| ProfilePreviewFile { path: format!("{child}/{}", file.path), ..file }));
        add(&mut provides.skills, own.skills);
        add(&mut provides.commands, own.commands);
        add(&mut provides.agents, own.agents);
        provides.hooks.extend(own.hooks);
        // Each distinct definition is kept: two versions may run different command lines under one name.
        add(&mut provides.mcp_servers, own.mcp_servers);
    }
    Ok(InstalledPluginRead { tree, provides, unreadable: None })
}

#[cfg(test)]
#[path = "preview_reads_test.rs"]
mod preview_reads_test;
