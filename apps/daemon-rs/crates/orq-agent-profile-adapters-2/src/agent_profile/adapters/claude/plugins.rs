//! Port of apps/daemon/src/agent-profile/adapters/claude/plugins.ts
//!
//! Claude's plugin bookkeeping, read-only: `plugins/installed_plugins.json` (v2), `plugins/known_marketplaces.json`, each plugin's
//! manifest and what it ships. Installing, uninstalling and marketplace changes go through the `claude plugin` CLI (the adapter), never
//! through these files.
use super::settings::parse_json_text;
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PluginFetchSource, PluginSource};
use orq_agent_profile_infra_2::agent_profile::infra::read_text_if_exists;
use orq_api_5::api_pkg::{MarketplaceSource, PluginProvidesKind, ProfileItem};
use rt::intl::locale_compare;
use rt::json::{self, Map, Value};
use rt::sort::sort_by;
use rt::{fs, path};
use serde::{Deserialize, Serialize};

/// The field when it is text.
fn text_of(record: &Map<String, Value>, field: &str) -> Option<String> {
    record.get(field)?.as_str().map(str::to_owned)
}

fn no_plugins_list() -> rt::Error {
    rt::Error::new("marketplace.json has no plugins list")
}

/// A plugin's JSON file; `None` when it is missing, unreadable or does not parse.
async fn read_json(file: &str) -> Option<Value> {
    json::parse(&read_text_if_exists(file).await.ok()??).ok()
}

/// One user-scope record of `installed_plugins.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    /// `name@marketplace`.
    pub id: String,
    pub name: String,
    /// Empty when the id names none.
    pub marketplace: String,
    pub install_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// The user-scope plugins of an `installed_plugins.json` text, sorted by id (global only: project/local records are another scope).
/// Fails when the file does not parse or is not the v2 shape.
pub fn parse_installed_plugins(text: &str) -> rt::Result<Vec<InstalledPlugin>> {
    let doc = parse_json_text(text)?;
    let Some(plugins) = json::get_object(&doc, &["plugins"]) else {
        return Err(rt::Error::new("expected {\"version\": 2, \"plugins\": {…}}"));
    };
    let mut out = Vec::new();
    for (id, records) in plugins {
        let is_user = |record: &&Value| json::get_str(record, &["scope"]) == Some("user") && json::get_str(record, &["installPath"]).is_some();
        let Some(Value::Object(record)) = records.as_array().and_then(|records| records.iter().find(is_user)) else { continue };
        let Some(install_path) = text_of(record, "installPath") else { continue };
        let (name, marketplace) = id.rsplit_once('@').filter(|(name, _)| !name.is_empty()).unwrap_or((id, ""));
        out.push(InstalledPlugin {
            id: id.clone(),
            name: name.to_owned(),
            marketplace: marketplace.to_owned(),
            install_path,
            version: text_of(record, "version"),
        });
    }
    sort_by(&mut out, |a, b| locale_compare(&a.id, &b.id));
    Ok(out)
}

/// One `known_marketplaces.json` entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KnownMarketplace {
    pub name: String,
    /// Claude's own source object (`{source: "github", repo}`, …).
    pub source: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_location: Option<String>,
}

/// The marketplaces, sorted by name. Fails when the text does not parse or is not an object.
pub fn parse_known_marketplaces(text: &str) -> rt::Result<Vec<KnownMarketplace>> {
    let Value::Object(doc) = parse_json_text(text)? else {
        return Err(rt::Error::new("the top level is not a JSON object"));
    };
    let mut out = Vec::new();
    for (name, entry) in &doc {
        let Value::Object(entry) = entry else { continue };
        out.push(KnownMarketplace {
            name: name.clone(),
            source: json::record(entry.get("source")).cloned().unwrap_or_default(),
            install_location: text_of(entry, "installLocation"),
        });
    }
    sort_by(&mut out, |a, b| locale_compare(&a.name, &b.name));
    Ok(out)
}

/// Claude's marketplace source object as the wire's `MarketplaceSource`.
pub fn to_marketplace_source(source: &Map<String, Value>) -> MarketplaceSource {
    let ref_ = text_of(source, "ref");
    let field = |name: &str| source.get(name).filter(|value| !value.is_null()).map(json::string).unwrap_or_default();
    match source.get("source").and_then(Value::as_str) {
        Some("github") => MarketplaceSource::Github { repo: field("repo"), ref_ },
        Some("directory" | "file") => MarketplaceSource::Path { path: field("path") },
        // "git" and "url" (a hosted marketplace.json) both name a URL.
        _ => MarketplaceSource::Git { url: field("url"), ref_ },
    }
}

/// The source argument `claude plugin marketplace add` parses (2.1.280): `owner/repo[#ref]`, a git URL `[#ref]`, or an absolute path.
pub fn marketplace_source_arg(source: &MarketplaceSource) -> String {
    let with_ref = |place: &str, ref_: &Option<String>| match json::non_empty(ref_.as_deref()) {
        Some(ref_) => format!("{place}#{ref_}"),
        None => place.to_owned(),
    };
    match source {
        MarketplaceSource::Github { repo, ref_ } => with_ref(repo, ref_),
        MarketplaceSource::Git { url, ref_ } => with_ref(url, ref_),
        MarketplaceSource::Path { path } => path.clone(),
    }
}

/// One plugin of a marketplace's catalogue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MarketplaceCatalogEntry {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// A marketplace's catalogue: `<install_location>/.claude-plugin/marketplace.json` `plugins[]`.
pub async fn read_marketplace_catalog(install_location: &str) -> rt::Result<Vec<MarketplaceCatalogEntry>> {
    let text = fs::read_file_to_string(&path::join(&[install_location, CATALOG_FILES[0]])).await?;
    let doc = json::parse(&text)?;
    let plugins = json::get_array(&doc, &["plugins"]).ok_or_else(no_plugins_list)?;
    let entry_of = |entry: &Value| {
        let entry = entry.as_object()?;
        Some(MarketplaceCatalogEntry { name: text_of(entry, "name")?, description: text_of(entry, "description"), version: text_of(entry, "version") })
    };
    Ok(plugins.iter().filter_map(entry_of).collect())
}

/// `<install_path>/.claude-plugin/plugin.json`; `None` when missing or unreadable.
pub async fn read_plugin_manifest(install_path: &str) -> Option<Map<String, Value>> {
    match read_json(&path::join(&[install_path, ".claude-plugin", "plugin.json"])).await {
        Some(Value::Object(doc)) => Some(doc),
        _ => None,
    }
}

/// The MCP servers a plugin ships: `<install_path>/.mcp.json` (either `{mcpServers: {…}}` or the servers map itself) plus an inline
/// `mcpServers` object in the manifest. Unreadable files contribute nothing.
pub async fn read_plugin_mcp_servers(install_path: &str, manifest: Option<&Map<String, Value>>) -> IndexMap<String, Map<String, Value>> {
    let mut servers = IndexMap::new();
    let mut add = |map: Option<&Value>| {
        for (name, def) in json::record(map).into_iter().flatten() {
            let Value::Object(def) = def else { continue };
            if text_of(def, "command").is_some() || text_of(def, "url").is_some() {
                servers.insert(name.clone(), def.clone());
            }
        }
    };
    // A plugin's broken file is the plugin's problem; nothing to list.
    if let Some(doc) = read_json(&path::join(&[install_path, ".mcp.json"])).await {
        add(doc.get("mcpServers").filter(|servers| servers.is_object()).or(Some(&doc)));
    }
    add(manifest.and_then(|manifest| manifest.get("mcpServers")));
    servers
}

async fn count_markdown(dir: &str) -> i64 {
    fs::readdir(dir).await.unwrap_or_default().iter().filter(|name| name.ends_with(".md")).count() as i64
}

async fn count_hook_handlers(install_path: &str) -> i64 {
    let doc = read_json(&path::join(&[install_path, "hooks", "hooks.json"])).await.unwrap_or_default();
    let events = json::get_object(&doc, &["hooks"]).into_iter().flat_map(Map::values);
    let groups = events.filter_map(Value::as_array).flatten();
    groups.filter_map(|group| json::record(Some(group))?.get("hooks")?.as_array()).map(|handlers| handlers.len() as i64).sum()
}

/// How many of each kind a plugin ships: `PluginView.provides`.
pub type PluginProvides = IndexMap<PluginProvidesKind, i64>;

/// The counts [`plugin_provides`]'s caller already scanned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ScannedPluginCounts {
    pub skills: i64,
    pub commands: i64,
    pub mcp_servers: i64,
}

/// What a plugin ships: the counts the caller already scanned, plus its agents and hook handlers counted from its directory. Zero counts
/// are left out.
pub async fn plugin_provides(install_path: &str, scanned: ScannedPluginCounts) -> PluginProvides {
    let agents = count_markdown(&path::join(&[install_path, "agents"])).await;
    let hooks = count_hook_handlers(install_path).await;
    let counts = [
        (PluginProvidesKind::Skills, scanned.skills),
        (PluginProvidesKind::Commands, scanned.commands),
        (PluginProvidesKind::McpServers, scanned.mcp_servers),
        (PluginProvidesKind::Agents, agents),
        (PluginProvidesKind::Hooks, hooks),
    ];
    counts.into_iter().filter(|(_, count)| *count != 0).collect()
}

/// `superpowers@claude-plugins-official` → `superpowers` (Claude lists plugins by id).
pub fn plugin_name(item: &ProfileItem) -> &str {
    let marketplace = item.meta.as_ref().and_then(|meta| meta.get("marketplace")).filter(|marketplace| !marketplace.is_empty());
    marketplace.and_then(|marketplace| item.name.strip_suffix(marketplace.as_str())?.strip_suffix('@')).unwrap_or(&item.name)
}

/// The `plugin.json` fields of a catalogue entry that change what the plugin does.
const ENTRY_FIELDS: [&str; 10] = ["commands", "agents", "skills", "hooks", "mcpServers", "lspServers", "outputStyles", "workflows", "userConfig", "channels"];

/// Whether only the skills a catalogue entry lists load, and not the plugin's other `skills/`: so it is for a plugin that is the
/// marketplace's root, whose `skills/` several entries share.
fn lists_its_skills(entry: &Map<String, Value>) -> bool {
    let source = entry.get("source").and_then(Value::as_str);
    let skills: Vec<String> = paths_of(entry.get("skills")).iter().map(|skill| path::normalize(&format!("{skill}/"))).collect();
    source.is_some_and(|source| source.split(['/', '\\']).all(|part| part.is_empty() || part == "."))
        && !skills.is_empty()
        && !skills.iter().any(|skill| skill == "./" || skill == "skills/")
}

/// [`ENTRY_FIELDS`] of a catalogue entry with its `strict` and [`lists_its_skills`]; `None` when it declares none.
fn entry_manifest(entry: &Map<String, Value>) -> Option<Map<String, Value>> {
    let field = |field: &str| Some((field.to_owned(), entry.get(field).filter(|value| !value.is_null())?.clone()));
    let mut declared: Map<String, Value> = ENTRY_FIELDS.into_iter().filter_map(field).collect();
    if declared.is_empty() {
        return None;
    }
    declared.extend(field("strict").filter(|(_, strict)| strict.is_boolean()));
    if lists_its_skills(entry) {
        declared.insert("onlyListedSkills".to_owned(), true.into());
    }
    Some(declared)
}

/// What Claude loads for a path field its manifest leaves out, as that field would name it (`skills/` is always scanned).
async fn default_paths(dir: &str, field: &str) -> Vec<Value> {
    let folder = if field == "outputStyles" { "output-styles" } else { field };
    let mut names = if field == "skills" { Vec::new() } else { fs::readdir(&path::join(&[dir, folder])).await.unwrap_or_default() };
    if field == "agents" {
        // Files only.
        names.retain(|name| name.ends_with(".md"));
        rt::sort::sort(&mut names);
        return names.iter().map(|name| format!("./agents/{name}").into()).collect();
    }
    if names.is_empty() { Vec::new() } else { vec![format!("./{folder}/").into()] }
}

fn list_of(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_else(|| vec![value.clone()])
}
fn paths_of(value: Option<&Value>) -> Vec<String> {
    value.map(list_of).unwrap_or_default().iter().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// `hooks` (by event) without the events of `replaced`.
fn without_events(hooks: &Map<String, Value>, replaced: &Map<String, Value>) -> Map<String, Value> {
    hooks.iter().filter(|(event, _)| !replaced.contains_key(*event)).map(|(event, groups)| (event.clone(), groups.clone())).collect()
}

/// The manifest of the plugin in `dir` with its catalogue `entry`, as Claude combines them: the entry is the manifest when the plugin has
/// none; else its paths are added to the manifest's and its hooks replace the manifest's of the same event. `None` when the plugin's own
/// `manifest` stands: the entry declares nothing Claude adds, or is `strict: false` (Claude refuses the two together).
pub async fn merge_entry_manifest(dir: &str, manifest: Option<&Map<String, Value>>, entry: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
    let mut fields = entry.cloned().unwrap_or_default();
    let strict = fields.shift_remove("strict");
    let only_listed = fields.shift_remove("onlyListedSkills").is_some();
    let Some(manifest) = manifest else { return Some(fields) };
    if strict == Some(Value::Bool(false)) {
        return None;
    }
    let mut merged = manifest.clone();
    for field in ["commands", "agents", "skills", "outputStyles"] {
        let Some(added) = fields.get(field) else { continue };
        let own = manifest.get(field).filter(|_| field != "skills" || !only_listed);
        if let (Some(Value::Object(own)), Value::Object(added)) = (own, added) {
            let both = own.iter().chain(added).map(|(name, command)| (name.clone(), command.clone()));
            merged.insert(field.to_owned(), Value::Object(both.collect()));
            continue;
        }
        let mut kept = match own {
            Some(own) => list_of(own),
            None => default_paths(dir, field).await,
        };
        // A map of commands cannot stand in a list with paths: the plugin's own stay.
        if kept.is_empty() {
            merged.insert(field.to_owned(), added.clone());
        } else if !own.is_some_and(Value::is_object) && !added.is_object() {
            for path in list_of(added) {
                if !kept.contains(&path) {
                    kept.push(path);
                }
            }
            merged.insert(field.to_owned(), kept.into());
        }
    }
    let entry_hooks = fields.get("hooks").and_then(Value::as_object);
    if let Some(hooks) = entry_hooks {
        let hooks = match manifest.get("hooks") {
            None => Value::Object(hooks.clone()),
            Some(Value::Object(own)) => {
                let both = own.iter().chain(hooks).map(|(event, groups)| (event.clone(), groups.clone()));
                Value::Object(both.collect())
            }
            Some(own) => {
                let kept = list_of(own).into_iter().map(|part| match part {
                    Value::Object(part) => Value::Object(without_events(&part, hooks)),
                    part => part,
                });
                kept.chain([Value::Object(hooks.clone())]).collect()
            }
        };
        merged.insert("hooks".to_owned(), hooks);
    }
    (only_listed || entry_hooks.is_some() || merged != *manifest).then_some(merged)
}

/// Takes the skills an `onlyListedSkills` entry does not list out of `skills/` in `dir`, a copy of its plugin: Claude always scans that
/// folder of a plugin directory. The skills' other files stay, as a listed skill may use them. With no listed path that exists, Claude
/// loads the folder as it is.
pub async fn remove_unlisted_skills(dir: &str, entry: Option<&Map<String, Value>>) -> rt::Result<()> {
    let Some(entry) = entry.filter(|entry| entry.contains_key("onlyListedSkills")) else { return Ok(()) };
    let listed: Vec<String> = paths_of(entry.get("skills")).iter().map(|skill| path::resolve(&[dir, skill])).collect();
    let mut found = false;
    for skill in &listed {
        found |= fs::exists(skill).await;
    }
    if !found {
        return Ok(());
    }
    for name in fs::readdir(&path::join(&[dir, "skills"])).await.unwrap_or_default() {
        let skill = path::resolve(&[dir, "skills", &name]);
        let file = path::join(&[&skill, "SKILL.md"]);
        if !listed.contains(&skill) && fs::exists(&file).await {
            fs::rm(&file, fs::RmOptions::default()).await?;
        }
    }
    Ok(())
}

/// Takes the events a catalogue `entry` declares hooks for out of the hook files of `dir`, a copy of its plugin: `hooks/hooks.json` and
/// those the plugin's own `manifest` names. Claude runs only the entry's for them. Without a `manifest` the entry is the manifest, and
/// Claude runs both.
pub async fn remove_replaced_hooks(dir: &str, manifest: Option<&Map<String, Value>>, entry: Option<&Map<String, Value>>) -> rt::Result<()> {
    let (Some(manifest), Some(replaced)) = (manifest, entry.and_then(|entry| entry.get("hooks")?.as_object())) else { return Ok(()) };
    let named = paths_of(manifest.get("hooks"));
    let files: IndexSet<String> = ["hooks/hooks.json"].into_iter().chain(named.iter().map(String::as_str)).map(|file| path::resolve(&[dir, file])).collect();
    for file in files.iter().filter(|file| path::is_inside(&path::resolve(&[dir]), file)) {
        // Claude loads no hooks from a file that is missing or does not parse.
        let Some(mut doc) = read_json(file).await else { continue };
        let Some(own) = doc.get("hooks").and_then(Value::as_object) else { continue };
        let hooks = without_events(own, replaced);
        if hooks.len() == own.len() {
            continue;
        }
        doc["hooks"] = Value::Object(hooks);
        fs::write_file(file, format!("{}\n", json::stringify_pretty(&doc, 2))).await?;
    }
    Ok(())
}

/// [`claude_plugin_source`]'s answer: a `PluginSourceLocation` without the marketplace's checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudePluginSource {
    pub version: Option<String>,
    pub entry: Option<Map<String, Value>>,
    pub source: PluginSource,
}

/// Where `plugin` of a known marketplace lives before it is installed (approval-card previews): the catalogue entry's `source`, a path
/// inside the checkout (`./plugins/x`, or a bare name under `metadata.pluginRoot`), else a source the CLI fetches at install (`github`,
/// `url`, `git-subdir`, …), with what the entry declares of the plugin itself. `catalog_file` defaults to
/// `.claude-plugin/marketplace.json`. Fails when the catalogue cannot be read or does not list it, or when a path leaves the checkout.
pub async fn claude_plugin_source(install_location: &str, plugin: &str, catalog_file: Option<&str>) -> rt::Result<ClaudePluginSource> {
    let doc = json::parse(&fs::read_file_to_string(&path::join(&[install_location, catalog_file.unwrap_or(CATALOG_FILES[0])])).await?)?;
    let plugins = json::get_array(&doc, &["plugins"]).ok_or_else(no_plugins_list)?;
    let entry = plugins.iter().find(|candidate| json::get_str(candidate, &["name"]) == Some(plugin)).and_then(Value::as_object);
    let entry = entry.ok_or_else(|| rt::Error::new(format!("the marketplace does not list {plugin}")))?;
    let (version, declared) = (text_of(entry, "version"), entry_manifest(entry));
    match entry.get("source") {
        Some(Value::String(source)) => {
            let plugin_root = json::get_str(&doc, &["metadata", "pluginRoot"]).unwrap_or_default();
            let relative = if source.starts_with("./") || source.starts_with("../") || plugin_root.is_empty() {
                source.clone()
            } else {
                path::join(&[plugin_root, source])
            };
            let root = path::resolve(&[install_location]);
            let dir = path::resolve(&[&root, &relative]);
            if !path::is_inside(&root, &dir) {
                return Err(rt::Error::new("the plugin's source lies outside the marketplace"));
            }
            Ok(ClaudePluginSource { version, entry: declared, source: PluginSource::Local { dir } })
        }
        Some(Value::Object(source)) => {
            let kind = text_of(source, "source").unwrap_or_else(|| "unknown".to_owned());
            let place: Vec<String> = ["repo", "url", "path", "ref"].iter().filter_map(|field| text_of(source, field)).collect();
            let place = place.join(" ");
            let description = if place.is_empty() { kind } else { format!("{kind} {place}") };
            let source = PluginSource::Remote { description, fetch: claude_plugin_fetch(source) };
            Ok(ClaudePluginSource { version, entry: declared, source })
        }
        _ => Err(rt::Error::new("the plugin has no source")),
    }
}

/// A catalogue entry's object `source` as something a git clone fetches: `github` (`repo`), `url` / `git` (a repository URL), `git-subdir`
/// (`url` + `path`), each with an optional `ref`. Anything else (`npm`, `pip`, …) is not a repository: `None`. The URL is checked by the
/// clone's own URL rules, not here.
pub fn claude_plugin_fetch(source: &Map<String, Value>) -> Option<PluginFetchSource> {
    let ref_ = text_of(source, "ref").filter(|ref_| !ref_.is_empty());
    let url = text_of(source, "url");
    match source.get("source")?.as_str()? {
        "github" => {
            let repo = text_of(source, "repo")?;
            let named = rt::re!(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*\/[A-Za-z0-9_][A-Za-z0-9_.-]*$").test(&repo);
            named.then(|| PluginFetchSource { url: format!("https://github.com/{repo}.git"), ref_, ..Default::default() })
        }
        "url" | "git" => Some(PluginFetchSource { url: url?, ref_, ..Default::default() }),
        "git-subdir" => {
            let path = text_of(source, "path").filter(|path| !path.is_empty());
            let path = path.map(|path| rt::re!(r"\/+$").replace(&rt::re!(r"^\.\/+").replace(&path, ""), ""));
            Some(PluginFetchSource { url: url?, ref_, path, ..Default::default() })
        }
        _ => None,
    }
}

/// The catalogue files a marketplace checkout may carry, in the order they are tried (Claude's, then Grok's).
const CATALOG_FILES: [&str; 2] = [".claude-plugin/marketplace.json", ".grok-plugin/marketplace.json"];

/// [`claude_plugin_source`] over whichever catalogue the checkout carries ([`CATALOG_FILES`], same format). Fails when there is none or
/// it does not list the plugin.
pub async fn catalog_plugin_source(root: &str, plugin: &str) -> rt::Result<ClaudePluginSource> {
    for file in CATALOG_FILES {
        if let Ok(Some(_)) = read_text_if_exists(&path::join(&[root, file])).await {
            return claude_plugin_source(root, plugin, Some(file)).await;
        }
    }
    Err(rt::Error::new("the marketplace has no catalogue (.claude-plugin/marketplace.json)"))
}
