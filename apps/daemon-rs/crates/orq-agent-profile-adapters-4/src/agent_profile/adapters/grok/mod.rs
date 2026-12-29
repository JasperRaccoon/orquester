//! Port of apps/daemon/src/agent-profile/adapters/grok/index.ts
//!
//! Agent profile: Grok Build (1.0.34) adapter: every read and write of `~/.grok` the profile makes.
//!
//! What lives where, and how "off" works:
//!
//! | Kind | Own items | Inherited (listed, not editable here) | Off |
//! |---|---|---|---|
//! | instructions | `AGENTS.md`; a dead `GROK.md` (Grok never reads it) is offered for migration | none | none |
//! | mcp | `[mcp_servers.<n>]` in `config.toml` | `~/.claude.json` `mcpServers`, Cursor, trusted plugins' `.mcp.json`, from `grok inspect --json` | `disabled_mcp_servers` (+ `enabled = false` on an own entry), as `grok mcp disable` writes it; works for inherited servers too and affects Grok only |
//! | skill | `skills/<n>/SKILL.md` | `~/.claude/skills`, `~/.agents/skills`, plugin skills, `bundled/skills` | `[skills] disabled` (by name) |
//! | command | `commands/<n>.md` (flat) | `~/.claude/commands`, `~/.agents/commands`, plugin commands | `[skills] disabled`: Grok loads commands as skills (verified: `grok inspect` marks a command named there `disabled`) |
//! | plugin | installed plugins, `plugins/*` | plugins found under `~/.claude` | `[plugins] enabled` / `disabled` (plugins are off unless listed in `enabled`: verified) |
//! | marketplace | `[[marketplace.sources]]` | `extraKnownMarketplaces` in `settings.json` (read-only) | none |
//! | hook | handlers in `hooks/*.json`; new ones in `hooks/profile.json` | none | stash (Grok has no per-hook off in its files) |
//!
//! Deliberately not done through `grok …`, each observed against the real CLI on a temp `GROK_HOME`:
//! - MCP create/edit/delete and every on/off write `config.toml` through `toml_patch.rs`, never `grok mcp add|remove|enable|disable`:
//!   `grok mcp add` takes env values and headers on argv (credentials must stay out of process arguments), and every `grok` config write
//!   rewrites the whole file, dropping its comments. Plugin on/off is the same `[plugins]` list edit `grok plugin enable|disable` makes,
//!   done comment-preserving.
//! - Plugin install/uninstall and marketplace add/remove do run `grok plugin …` (they clone, fetch and keep
//!   `installed-plugins/registry.json`); the file is backed up first and a note says so when Grok's rewrite dropped comments. Uninstall
//!   never passes `--confirm`: Grok removes a whole install, so with it deleting one of several plugins installed from one source silently
//!   uninstalls the others too. Such plugins are listed not deletable.
//! - `[[hooks.<Event>]]` tables in `config.toml` are listed read-only: they run, but Grok's own inspect flags `hooks` as an unknown config
//!   key, so the profile does not write them.
//!
//! `grok inspect --json` runs with `GROK_HOME`/`HOME` = the daemon user's own and `cwd` = `~/.grok` (so no project layer joins in); it
//! never starts an MCP server. Its answer is cached 10 s and dropped after every write. When it fails, inherited MCP servers are read from
//! `~/.claude.json` alone and those items, and every plugin, carry an `inspect-failed` warning (the snapshot has no file to blame, so no
//! `file_errors` entry).
//!
//! `[compat.claude] hooks` (kept `false` by the host: Claude's hooks would double-report status) and the per-thread `GROK_CONFIG_PATH`
//! overlay are never touched.
pub mod hooks;
pub mod inspect;
pub mod toml_patch;

use async_trait::async_trait;
use hooks::{
    HookLocation, JsonObject, hook_id, insert_handler, list_handlers, normalize_matcher, parse_hook_file, remove_handler, replace_handler,
    serialize_hook_file,
};
use indexmap::{IndexMap, IndexSet};
use inspect::{GrokInspect, InspectPlugin, InspectPluginProvides, parse_grok_inspect};
use orq_agent_profile_adapters_2::agent_profile::adapters::claude::plugins::catalog_plugin_source;
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PluginFetchSource, PluginSource, PluginSourceLocation,
    PortableItem, PortableMcpServer, ProfileAdapter, ProfileAdapterContext, item_source, meta, open_file_warning, user_source, warning,
};
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_2::agent_profile::infra::{
    AgentCliResult, AgentCliRun, CopyTreeOptions, Frontmatter, FrontmatterYamlOptions, MarkdownDocument, MarkdownItemDraft, MarkdownWriteOptions,
    ProfileBackups, ProfileStash, ProfileWriteOptions, RedactCliOutputOptions, RunAgentCliFn, ScanCommandsOptions, ScannedCommand, ScannedSkill,
    SecretDigester, StashOriginal, assert_command_name, assert_mcp_server_name, assert_safe_segment, assert_skill_name, content_hash, copy_tree,
    frontmatter_from_json, frontmatter_to_json, hashable_toml, is_valid_mcp_server_name, is_valid_skill_name, item_id, keep_both_taken_sets,
    line_count, parse_markdown_document, path_kind, read_skill_files, read_text_if_exists, remove_profile_path, resolve_write_target,
    run_agent_cli_or_throw, scan_commands, scan_skills, write_command, write_profile_file, write_profile_file_verified, write_skill,
};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, AgentProfileErrorCode, HookDraft, HookView, MCP_ADVANCED_FIELDS, MCP_TRANSPORTS, MarkdownDocumentDraft,
    MarkdownDocumentView, MarketplaceDraft, MarketplacePluginEntry, MarketplaceSource, MarketplaceView, McpServerDraft, McpServerView, McpTransport,
    PROFILE_HOOK_EVENTS, PROFILE_HOOK_EVENTS_WITHOUT_MATCHER, PROFILE_MCP_NAME_MAX, PROFILE_SKILL_NAME_MAX, PluginInstallDraft,
    PluginProvidesKind, PluginView, ProfileConflictPolicy, ProfileCopyableKind, ProfileFieldType, ProfileFileError, ProfileInstructionsInfo,
    ProfileInstructionsResponse, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind, ProfileItemSource, ProfileItemSourceType,
    ProfileItemWarning, SecretEntryDraft, SecretEntryView,
};
use orq_config_3::config_pkg::agent_profile_imports_dir;
use rt::date::Date;
use rt::json::{self, Value};
use rt::path::{SEP, basename, dirname, join};
use rt::{Promise, Regex, Result, fs, num, os, str16};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};
use toml_patch::{TomlEdit, TomlTable, TomlValue, edit_toml, get_toml_path, parse_toml};

const AGENT: &str = "grok";
/// How long one `grok inspect --json` answer is reused (dropped after every write).
const GROK_INSPECT_TTL_MS: i64 = 10_000;

/// Deadlines of the `grok` runs, in ms.
mod timeouts {
    pub const INSPECT: i64 = 30_000;
    pub const LIST: i64 = 60_000;
    pub const INSTALL: i64 = 180_000;
    pub const UNINSTALL: i64 = 60_000;
    pub const MARKETPLACE_ADD: i64 = 180_000;
    pub const MARKETPLACE_REMOVE: i64 = 120_000;
}

/// Orquester's own status hooks: listed, locked, never written.
const GROK_ORQUESTER_HOOK_FILE: &str = "orquester.json";
/// Where hooks created from the panel go.
const GROK_PROFILE_HOOK_FILE: &str = "profile.json";
const CONFIG_TOML: &str = "config.toml";

fn env_key() -> &'static Regex {
    rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$")
}
fn header_key() -> &'static Regex {
    rt::re!(r"^[!#$%&'*+.^_`|~0-9A-Za-z-]+$")
}

fn from_claude() -> ProfileItemSource {
    ProfileItemSource { owner_agent: Some(AgentProfileAgentId::Claude), ..item_source(ProfileItemSourceType::Inherited, "From Claude") }
}
fn shared_agents() -> ProfileItemSource {
    item_source(ProfileItemSourceType::Inherited, "Shared · ~/.agents")
}
fn bundled() -> ProfileItemSource {
    item_source(ProfileItemSourceType::Bundled, "Bundled")
}
fn plugin_item_source(plugin: &str) -> ProfileItemSource {
    ProfileItemSource { plugin_id: Some(plugin.to_owned()), ..item_source(ProfileItemSourceType::Plugin, format!("Plugin · {plugin}")) }
}

/// Where a skill or command lives.
#[derive(Clone, Copy, PartialEq)]
enum MarkdownScope {
    User,
    Agents,
    Claude,
    Bundled,
    Plugin,
}
impl MarkdownScope {
    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agents => "agents",
            Self::Claude => "claude",
            Self::Bundled => "bundled",
            Self::Plugin => "plugin",
        }
    }
}

rt::string_enum! {
    enum PluginWhere { Installed = "installed", PluginsDir = "plugins-dir", Claude = "claude", Other = "other" }
}

rt::string_enum! {
    enum McpOrigin { Claude = "claude", Cursor = "cursor", Plugin = "plugin", Other = "other" }
}

/// An MCP server Grok takes from elsewhere.
struct InheritedMcp {
    name: String,
    origin: McpOrigin,
    source_path: Option<String>,
    plugin_name: Option<String>,
    transport: Option<String>,
}

struct SkillRef {
    scope: MarkdownScope,
    name: String,
    dir_name: String,
    dir: String,
    file: String,
}

struct CommandRef {
    scope: MarkdownScope,
    name: String,
    file: String,
}

struct PluginRef {
    name: String,
    path: Option<String>,
    r#where: PluginWhere,
    version: Option<String>,
    marketplace: Option<String>,
    description: Option<String>,
    provides: Option<InspectPluginProvides>,
}

/// What an item is on disk.
enum Ref {
    McpOwn { name: String, table: TomlTable },
    McpInherited(InheritedMcp),
    Skill(SkillRef),
    Command(CommandRef),
    HookFile(HookLocation),
    HookStash(HookLocation),
    HookToml(HookLocation),
    Plugin(PluginRef),
    Marketplace { name: String, source: MarketplaceSource, in_config: bool },
}

struct Entry {
    item: ProfileItem,
    r#ref: Ref,
}

#[derive(Default)]
struct ConfigState {
    path: String,
    /// `None` when the file does not exist (or could not be read: see `error`).
    text: Option<String>,
    doc: TomlTable,
    error: Option<String>,
}
impl ConfigState {
    fn require_readable(&self) -> Result<()> {
        match &self.error {
            Some(error) => Err(profile_errors::unreadable(&self.path, error).into()),
            None => Ok(()),
        }
    }
}

struct HookFileState {
    path: String,
    text: String,
    data: Option<JsonObject>,
    error: Option<String>,
}

struct Model {
    config: ConfigState,
    hook_files: IndexMap<String, HookFileState>,
    inspect: InspectResult,
    entries: Vec<Entry>,
    file_errors: Vec<ProfileFileError>,
}
impl Model {
    fn find(&self, id: &str, revision: Option<&str>) -> Result<&Entry> {
        let entry = self.entries.iter().find(|entry| entry.item.id == id).ok_or_else(|| profile_errors::not_found(id))?;
        if revision.is_some_and(|revision| entry.item.revision != revision) {
            return Err(profile_errors::conflict().into());
        }
        Ok(entry)
    }

    fn has(&self, id: &str) -> bool {
        self.entries.iter().any(|entry| entry.item.id == id)
    }

    /// Whether another skill or command than item `id` has this name: they share their entry in `[skills] disabled`.
    fn is_name_shared(&self, name: &str, id: &str) -> bool {
        self.entries.iter().any(|entry| {
            let (Ref::Skill(SkillRef { name: other, .. }) | Ref::Command(CommandRef { name: other, .. })) = &entry.r#ref else { return false };
            other == name && entry.item.id != id
        })
    }

    /// The parsed hook file, when it exists and parses.
    fn hook_data(&self, file: &str) -> Option<&JsonObject> {
        self.hook_files.get(file)?.data.as_ref()
    }
}

/// A plugin of `installed-plugins/registry.json`: its install, and the other plugins installed from the same source.
struct RegistryPlugin {
    path: Option<String>,
    version: Option<String>,
    marketplace: Option<String>,
    siblings: Vec<String>,
}

#[derive(Default)]
struct PluginManifest {
    name: Option<String>,
    version: Option<String>,
    description: Option<String>,
}

// Helpers

fn text_of(value: &JsonObject, field: &str) -> Option<String> {
    value.get(field)?.as_str().map(str::to_owned)
}

/// [`toml_patch::error_text`](::toml_patch::error_text) for a JSON parse, whose errors quote the text around the fault too.
fn json_error_text(error: &rt::Error) -> String {
    let text = error.message();
    if let Some(at) = rt::re!(r"line (\d+) column (\d+)", "i").exec(text) {
        return format!("Not valid JSON (line {}, column {}).", at.str(1), at.str(2));
    }
    match rt::re!(r"position (\d+)").exec(text) {
        Some(position) => format!("Not valid JSON (at character {}).", position.str(1)),
        None => "Not valid JSON.".to_owned(),
    }
}

/// [`json_error_text`] of a JSON syntax error; any other error's own message.
fn json_error(error: &rt::Error) -> String {
    if error.name() == "SyntaxError" { json_error_text(error) } else { error.message().to_owned() }
}

fn verify_toml(text: &str) -> Result<()> {
    parse_toml(text).map(drop).map_err(|error| rt::Error::new(::toml_patch::error_text(&error)))
}

fn verify_hook_file(text: &str) -> Result<()> {
    parse_hook_file(text).map(drop).map_err(|error| rt::Error::new(json_error_text(&error)))
}

/// `{ …entries }` without the undefined ones.
fn object<const N: usize>(entries: [(&str, Option<Value>); N]) -> Value {
    Value::Object(entries.into_iter().filter_map(|(key, value)| Some((key.to_owned(), value?))).collect())
}
fn text_value(text: &Option<String>) -> Option<Value> {
    text.as_deref().map(Value::from)
}

/// `item` with the revision of its content and on/off state, last as TS writes it.
fn make_item(item: ProfileItem, content: Value) -> ProfileItem {
    let revision = content_hash(object([("content", Some(content)), ("enabled", Some(item.enabled.into()))]));
    let keys = ["id", "kind", "name", "description", "enabled", "toggleable", "editable", "deletable", "locked", "source", "path", "stashed", "warnings", "meta"];
    ProfileItem { revision, origin: rt::Origin::ordered(&keys), ..item }
}

fn mutated(kind: ProfileItemKind, name: &str, notes: Vec<String>) -> AdapterMutationResult {
    changed(item_id(kind, name), notes)
}
fn changed(id: impl Into<String>, notes: Vec<String>) -> AdapterMutationResult {
    AdapterMutationResult { item_ids: vec![id.into()], notes }
}

fn strings_in(value: Option<&TomlValue>) -> Vec<&str> {
    value.and_then(TomlValue::as_array).into_iter().flatten().filter_map(TomlValue::as_str).collect()
}

fn table_at<'a>(doc: &'a TomlTable, path: &[&str]) -> Option<&'a TomlTable> {
    get_toml_path(doc, path)?.as_table()
}

/// A TOML table as the JSON the panel and the hashes see.
fn json_table(table: &TomlTable) -> JsonObject {
    table.iter().map(|(key, value)| (key.clone(), hashable_toml(value))).collect()
}

/// An own server's `[mcp_servers.<name>]` table as [`mcp_view`] and [`portable_mcp`] read it. Its dates are no text, as TS's `typeof`
/// has them (an unquoted `DAY = 2024-01-02` is not copied as a value), save in an advanced setting, which is passed on as it is.
fn own_definition(table: &TomlTable) -> JsonObject {
    fn without_dates(value: &TomlValue) -> Value {
        match value {
            TomlValue::Date(_) => Value::Null,
            TomlValue::Array(entries) => entries.iter().map(without_dates).collect(),
            TomlValue::Table(table) => Value::Object(table.iter().map(|(key, entry)| (key.clone(), without_dates(entry))).collect()),
            scalar => hashable_toml(scalar),
        }
    }
    let read = |key: &str, value: &TomlValue| if is_advanced_key(key) { hashable_toml(value) } else { without_dates(value) };
    table.iter().map(|(key, value)| (key.clone(), read(key, value))).collect()
}

/// Whether a `[plugins]` entry names the plugin: they are plain names or full ids `<scope>/<hash>/<name>`.
fn names_plugin(entry: &str, name: &str) -> bool {
    entry == name || entry.strip_suffix(name).is_some_and(|rest| rest.ends_with('/'))
}

/// The edit that adds `add` to and removes what `remove` matches from the list at `path` (entries that are not strings are kept); `None`
/// when nothing changes.
fn list_edit(
    doc: &TomlTable,
    path: &[&str],
    add: &[&str],
    remove: Option<&dyn Fn(&str) -> bool>,
    drop_when_empty: bool,
) -> Result<Option<TomlEdit>> {
    let current = match get_toml_path(doc, path) {
        None => &[],
        Some(TomlValue::Array(list)) => list.as_slice(),
        Some(_) => {
            let message = format!("{} in config.toml is not a list; fix it by hand first.", path.join("."));
            return Err(profile_errors::invalid_item(message).into());
        }
    };
    let removed = |entry: &TomlValue| entry.as_str().zip(remove).is_some_and(|(entry, remove)| remove(entry));
    let mut next: Vec<TomlValue> = current.iter().filter(|entry| !removed(entry)).cloned().collect();
    for &add in add {
        if !next.iter().any(|entry| entry.as_str() == Some(add)) {
            next.push(add.into());
        }
    }
    if next == current {
        return Ok(None);
    }
    if next.is_empty() && drop_when_empty {
        return Ok(Some(TomlEdit::delete(path)));
    }
    Ok(Some(TomlEdit::set(path, next)))
}

/// [`list_edit`] turning `name` on (off the list at `path`) or off (onto it).
fn off_list_edit(doc: &TomlTable, path: &[&str], name: &str, enabled: bool) -> Result<Option<TomlEdit>> {
    if enabled { list_edit(doc, path, &[], Some(&|entry| entry == name), true) } else { list_edit(doc, path, &[name], None, true) }
}

fn transport_of(def: &JsonObject) -> McpTransport {
    let text = |field: &str| def.get(field).and_then(Value::as_str);
    match text("type").unwrap_or_default().to_lowercase().as_str() {
        "sse" => McpTransport::Sse,
        "http" | "streamable-http" | "streamable_http" => McpTransport::Http,
        _ if text("url").is_some() && text("command").is_none() => McpTransport::Http,
        _ => McpTransport::Stdio,
    }
}

fn is_advanced_key(key: &str) -> bool {
    MCP_ADVANCED_FIELDS.grok.iter().any(|field| field.key == key)
}

/// The entries of `values` that are Grok's advanced MCP settings, in the catalogue's order.
fn advanced_of(values: Option<&JsonObject>) -> Option<JsonObject> {
    let known = |field: &'static str| Some((field.to_owned(), values?.get(field)?.clone()));
    let advanced: JsonObject = MCP_ADVANCED_FIELDS.grok.iter().filter_map(|field| known(field.key)).collect();
    (!advanced.is_empty()).then_some(advanced)
}

/// An MCP definition (Grok TOML or Claude JSON) as the panel sees it: secret values replaced by `{set: true}`.
fn mcp_view(name: &str, def: &JsonObject) -> McpServerView {
    let keys = |field: &str| {
        let entries = json::record(def.get(field))?;
        Some(entries.keys().cloned().map(SecretEntryView::new).collect())
    };
    McpServerView {
        name: name.to_owned(),
        transport: transport_of(def),
        command: text_of(def, "command"),
        args: def.get("args").and_then(Value::as_array).map(|args| args.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
        cwd: text_of(def, "cwd"),
        url: text_of(def, "url"),
        env: keys("env"),
        headers: keys("headers"),
        advanced: advanced_of(Some(def)),
        run_in_box: None,
    }
}

/// Assigning text to this key of a JS object does nothing: such an env entry or header is never carried.
const PROTO: &str = "__proto__";

fn portable_mcp(name: &str, def: &JsonObject) -> PortableMcpServer {
    let secrets = |field: &str| {
        let entries = json::record(def.get(field))?;
        let carried = entries.iter().filter(|(key, _)| *key != PROTO);
        Some(carried.filter_map(|(key, entry)| Some((key.clone(), entry.as_str()?.to_owned()))).collect())
    };
    let McpServerView { name, transport, command, args, cwd, url, advanced, .. } = mcp_view(name, def);
    PortableMcpServer { name, transport, command, args, cwd, url, env: secrets("env"), headers: secrets("headers"), advanced }
}

/// Grok's skill name: the frontmatter `name` (spaces and `_` become `-`), else the directory name.
fn grok_skill_name(frontmatter: &Frontmatter, fallback: &str) -> String {
    let raw = frontmatter.get("name").and_then(|name| name.as_str()).map(str16::trim);
    match json::non_empty(raw) {
        Some(name) => rt::re!(r"[\s_]+", "g").replace(name, "-"),
        None => fallback.to_owned(),
    }
}

fn is_command_path(path: &str) -> bool {
    rt::re!(r"[\\/]commands[\\/][^\\/]+\.md$").test(path)
}

/// Next free `<base>-2`, `<base>-3`, … that passes `valid` and fits `max`.
fn next_free_name(base: &str, taken: impl Fn(&str) -> bool, max: usize, valid: fn(&str) -> bool) -> Result<String> {
    for n in 2..1000 {
        let suffix = format!("-{n}");
        let candidate = format!("{}{suffix}", str16::slice(base, 0, (max - suffix.len()) as i64));
        if valid(&candidate) && !taken(&candidate) {
            return Ok(candidate);
        }
    }
    Err(profile_errors::exists(base).into())
}

fn has_line_break_or_nul(text: &str) -> bool {
    text.contains(['\0', '\r', '\n'])
}

/// A client-supplied CLI argument: never empty, never read as a flag, one line.
fn cli_argument(value: &str, what: &str) -> Result<String> {
    let trimmed = str16::trim(value);
    if trimmed.is_empty() {
        return Err(profile_errors::invalid_item(format!("{what} is required.")).into());
    }
    if trimmed.starts_with('-') || has_line_break_or_nul(trimmed) || str16::len(trimmed) > 2000 {
        return Err(profile_errors::invalid_item(format!("{what} is not valid: {}.", json::quote(&str16::slice(trimmed, 0, 80)))).into());
    }
    Ok(trimmed.to_owned())
}

/// Credentials must stay out of process arguments (AGENTS.md): no `scheme://user:secret@host` sources. Only an ssh URL may name a user: it
/// is the login name, while an https one may be a token.
fn refuse_url_credentials(value: &str) -> Result<()> {
    let has_userinfo = rt::re!(r"^[a-z][a-z0-9+.-]*:\/\/[^/@]*@", "i").test(value);
    if has_userinfo && !rt::re!(r"^ssh:\/\/[^/@:-][^/@:]*@[^/@]*(?:\/|$)", "i").test(value) {
        return Err(profile_errors::invalid_item("Put git credentials in a credential helper, not in the URL.").into());
    }
    Ok(())
}

fn count_comments(text: &str) -> usize {
    rt::re!(r"(^|[ \t])#", "gm").match_all(text).count()
}

fn no_nul(value: &str, what: &str) -> Result<String> {
    if value.contains('\0') {
        return Err(profile_errors::invalid_item(format!("{what} contains a NUL byte.")).into());
    }
    Ok(value.to_owned())
}

/// Env or header entries with `keep` resolved against the values on disk; never echoes a value in an error.
fn resolve_secrets(entries: Option<&[SecretEntryDraft]>, current: Option<&TomlValue>, key_pattern: &Regex, what: &str) -> Result<TomlTable> {
    let mut out = TomlTable::new();
    let refusal = |message: String| Err(profile_errors::invalid_item(message).into());
    for entry in entries.into_iter().flatten() {
        let key = entry.key();
        if !key_pattern.test(key) {
            return refusal(format!("{} is not a valid {what} name.", json::quote(key)));
        }
        if out.contains_key(key) {
            return refusal(format!("The {what} {key} is listed twice."));
        }
        let value = match entry {
            SecretEntryDraft::Keep { keep: true, .. } => match current.and_then(|current| current.get(key)?.as_str()) {
                Some(value) => value,
                None => return refusal(format!("The {what} {key} has no saved value to keep.")),
            },
            SecretEntryDraft::Value { value, .. } if value.contains('\0') => return refusal(format!("The {what} {key} contains a NUL byte.")),
            SecretEntryDraft::Value { value, .. } => value,
            SecretEntryDraft::Keep { .. } => return refusal(format!("The {what} {key} needs a value or keep.")),
        };
        if key != PROTO {
            out.insert(key, value);
        }
    }
    Ok(out)
}

/// The `[mcp_servers.<name>]` table for a draft. `existing` resolves `keep` secrets; with `preserve` its keys the draft does not describe
/// (`enabled`, `tool_timeouts`, `oauth`, …) survive, and advanced fields the draft does not mention keep their value.
fn build_mcp_table(draft: &McpServerDraft, existing: Option<&TomlTable>, preserve: bool) -> Result<TomlTable> {
    let refusal = |message: String| Err(profile_errors::invalid_item(message).into());
    let transports = MCP_TRANSPORTS.grok;
    if !transports.contains(&draft.transport) {
        let names: Vec<&str> = transports.iter().map(|transport| transport.as_str()).collect();
        return refusal(format!("Grok MCP servers use {}; not \"{}\".", names.join(", "), draft.transport));
    }
    let trimmed = |text: &Option<String>| json::non_empty(text.as_deref().map(str16::trim)).map(str::to_owned);
    let mut table = TomlTable::new();
    if draft.transport == McpTransport::Stdio {
        let Some(command) = trimmed(&draft.command) else { return refusal("A stdio MCP server needs a command.".to_owned()) };
        table.insert("command", no_nul(&command, "The command")?);
        if let Some(args) = draft.args.as_deref().filter(|args| !args.is_empty()) {
            table.insert("args", args.iter().map(|arg| no_nul(arg, "An argument")).collect::<Result<Vec<_>>>()?);
        }
        if let Some(cwd) = trimmed(&draft.cwd) {
            table.insert("cwd", no_nul(&cwd, "The working directory")?);
        }
    } else {
        let url = trimmed(&draft.url).filter(|url| !rt::re!(r"\s").test(url));
        let Some(url) = url else { return refusal("An http or sse MCP server needs a URL (no spaces).".to_owned()) };
        table.insert("url", no_nul(&url, "The URL")?);
        if draft.transport == McpTransport::Sse {
            table.insert("type", "sse");
        }
    }
    let saved = |field: &str| existing.and_then(|existing| existing.get(field));
    let env = resolve_secrets(draft.env.as_deref(), saved("env"), env_key(), "environment variable")?;
    if !env.is_empty() {
        table.insert("env", env);
    }
    if draft.headers.as_ref().is_some_and(|headers| !headers.is_empty()) && draft.transport == McpTransport::Stdio {
        return refusal("Headers apply to http and sse servers only.".to_owned());
    }
    let headers = resolve_secrets(draft.headers.as_deref(), saved("headers"), header_key(), "header")?;
    if !headers.is_empty() {
        table.insert("headers", headers);
    }

    if let Some(key) = draft.advanced.iter().flat_map(JsonObject::keys).find(|key| !is_advanced_key(key)) {
        return refusal(format!("Grok has no MCP setting \"{key}\"."));
    }
    for field in MCP_ADVANCED_FIELDS.grok {
        let value = match draft.advanced.as_ref().and_then(|advanced| advanced.get(field.key)) {
            Some(mentioned) => Some(TomlValue::from(mentioned)),
            None if preserve => saved(field.key).cloned(),
            None => None,
        };
        let Some(value) = value.filter(|value| *value != TomlValue::Null && value.as_str() != Some("")) else { continue };
        if field.r#type == ProfileFieldType::Number {
            if !value.as_f64().is_some_and(|value| value.is_finite() && value > 0.0) {
                return refusal(format!("{} must be a positive number.", field.label));
            }
        } else if !value.as_str().is_some_and(|value| env_key().test(value)) {
            return refusal(format!("{} must be an environment variable name.", field.label));
        }
        table.insert(field.key, value);
    }
    let Some(existing) = existing.filter(|_| preserve) else { return Ok(table) };
    // Keys the draft does not describe keep their place and value.
    let is_known = |key: &str| matches!(key, "command" | "args" | "cwd" | "env" | "url" | "type" | "headers") || is_advanced_key(key);
    let mut merged = TomlTable::new();
    for (key, value) in existing {
        if !is_known(key) {
            merged.insert(key, value.clone());
        } else if let Some(value) = table.remove(key) {
            merged.insert(key, value);
        }
    }
    merged.extend(table);
    Ok(merged)
}

fn assert_flat_command(name: &str) -> Result<()> {
    assert_command_name(name)?;
    if name.contains('/') {
        let message = format!("Grok loads commands only from the top of ~/.grok/commands: \"{name}\" cannot have a folder.");
        return Err(profile_errors::invalid_name(message).into());
    }
    Ok(())
}

/// A hook draft as Grok's handler JSON; `base` keeps a handler's other fields on edit.
fn hook_from_draft(draft: &HookDraft, file: &str, base: Option<&JsonObject>) -> Result<HookLocation> {
    let refusal = |message: String| Err(profile_errors::invalid_item(message).into());
    let events = PROFILE_HOOK_EVENTS.grok;
    let event = draft.event.as_str();
    if !events.contains(&event) {
        return refusal(format!("\"{event}\" is not a Grok hook event ({}).", events.join(", ")));
    }
    let command = str16::trim(&draft.command);
    if command.is_empty() || draft.command.contains('\0') {
        return refusal("A hook needs a command.".to_owned());
    }
    if draft.timeout_sec.is_some_and(|timeout| !timeout.is_finite() || timeout <= 0.0 || timeout > 86_400.0) {
        return refusal("The timeout must be between 0 and 86400 seconds.".to_owned());
    }
    if draft.matcher.as_deref().is_some_and(has_line_break_or_nul) {
        return refusal("The matcher must be one line of text.".to_owned());
    }
    let takes_matcher = !PROFILE_HOOK_EVENTS_WITHOUT_MATCHER.contains(&event);
    let matcher = json::non_empty(draft.matcher.as_deref().map(str16::trim)).filter(|_| takes_matcher).map(str::to_owned);
    let mut handler = base.cloned().unwrap_or_default();
    handler.insert("type".to_owned(), "command".into());
    handler.insert("command".to_owned(), command.into());
    match draft.timeout_sec {
        Some(timeout) => handler.insert("timeout".to_owned(), json::number(timeout)),
        None => handler.shift_remove("timeout"),
    };
    json::order_keys(&mut handler);
    Ok(HookLocation { file: file.to_owned(), event: event.to_owned(), matcher, handler })
}

/// A hook's location as it is hashed and stashed.
fn location_json(location: &HookLocation) -> Value {
    let HookLocation { file, event, matcher, handler } = location;
    object([
        ("file", Some(file.as_str().into())),
        ("event", Some(event.as_str().into())),
        ("matcher", text_value(matcher)),
        ("handler", Some(handler.clone().into())),
    ])
}

/// A stash fragment as [`location_json`] wrote it; `None` when it is not one.
fn fragment_location(data: &Value) -> Option<HookLocation> {
    let data = data.as_object()?;
    let (file, event) = (text_of(data, "file")?, text_of(data, "event")?);
    let handler = data.get("handler")?.as_object()?.clone();
    if !file.ends_with(".json") || file.contains(['/', '\\']) || file.starts_with('.') {
        return None;
    }
    Some(HookLocation { file, event, matcher: normalize_matcher(data.get("matcher")).map(str::to_owned), handler })
}

/// `~/.grok/hooks/orquester.json`'s hooks are `locked`; a hook of config.toml is `read_only`.
#[derive(Default)]
struct HookItemOptions {
    locked: bool,
    stashed: bool,
    read_only: bool,
    path: String,
    warnings: Vec<ProfileItemWarning>,
}

fn hook_item(location: &HookLocation, options: HookItemOptions) -> ProfileItem {
    let HookItemOptions { locked, stashed, read_only, path, warnings } = options;
    let HookLocation { file, event, matcher, handler } = location;
    let command = text_of(handler, "command");
    let is_command = command.is_some() && handler.get("type").is_none_or(|kind| kind.as_str() == Some("command"));
    let source = match file.as_str() {
        _ if locked => item_source(ProfileItemSourceType::Orquester, "Orquester"),
        CONFIG_TOML => item_source(ProfileItemSourceType::User, CONFIG_TOML),
        _ => user_source(),
    };
    let timeout = handler.get("timeout").and_then(json::num).map(|timeout| format!("{} s", num::to_string(timeout)));
    let item = ProfileItem {
        id: hook_id(location),
        kind: ProfileItemKind::Hook,
        name: command.or_else(|| text_of(handler, "url")).unwrap_or_else(|| "(hook)".to_owned()),
        description: Some(matcher.as_ref().map_or_else(|| event.clone(), |matcher| format!("{event} · {matcher}"))),
        enabled: !stashed,
        toggleable: !locked && !read_only,
        editable: !locked && !read_only && is_command,
        deletable: !locked && !read_only,
        locked,
        source,
        path: Some(path),
        stashed: stashed.then_some(true),
        warnings,
        meta: meta([("event", Some(event.clone())), ("file", Some(file.clone())), ("matcher", matcher.clone()), ("timeout", timeout)]),
        ..Default::default()
    };
    make_item(item, location_json(location))
}

fn plugin_on(doc: &TomlTable, name: &str) -> bool {
    let listed = |list: &str| strings_in(get_toml_path(doc, &["plugins", list])).iter().any(|entry| names_plugin(entry, name));
    !listed("disabled") && listed("enabled")
}

fn inspect_warning(inspect: &InspectResult) -> Vec<ProfileItemWarning> {
    if inspect.data.is_some() {
        return Vec::new();
    }
    let detail = str16::slice(inspect.error.as_deref().unwrap_or("unknown error"), 0, 300);
    let message = format!(
        "Grok's own listing (grok inspect) failed, so servers, skills and commands from plugins and Cursor may be missing: {detail}"
    );
    vec![warning("inspect-failed", message)]
}

/// The names of what an MCP create must not reuse: a server Grok already lists (own or inherited) or `config.toml` holds.
fn taken_mcp_names(model: &Model) -> HashSet<String> {
    let listed = model.entries.iter().filter(|entry| entry.item.kind == ProfileItemKind::Mcp).map(|entry| entry.item.name.clone());
    let held = table_at(&model.config.doc, &["mcp_servers"]).into_iter().flat_map(|servers| servers.keys().cloned());
    listed.chain(held).collect()
}

fn marketplace_source_of(raw: &TomlTable) -> Option<MarketplaceSource> {
    let text = |field: &str| raw.get(field).and_then(TomlValue::as_str).map(str::to_owned);
    let ref_ = text("branch");
    let Some(url) = text("git") else { return text("path").map(|path| MarketplaceSource::Path { path }) };
    let github = rt::re!(r"^https:\/\/github\.com\/([A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+?)(?:\.git)?\/?$");
    if let Some(github) = github.exec(&url) {
        return Some(MarketplaceSource::Github { repo: github.str(1).to_owned(), ref_ });
    }
    Some(MarketplaceSource::Git { url, ref_ })
}

/// How a marketplace is listed. `path`: the file that declares it.
struct MarketplaceItemOptions {
    in_config: bool,
    source: ProfileItemSource,
    warnings: Vec<ProfileItemWarning>,
    content: Value,
    path: String,
}

fn marketplace_entry(name: &str, source: MarketplaceSource, options: MarketplaceItemOptions) -> Entry {
    let MarketplaceItemOptions { in_config, source: item_source, warnings, content, path } = options;
    let (place, branch) = match &source {
        MarketplaceSource::Github { repo, ref_ } => (repo.clone(), ref_.clone()),
        MarketplaceSource::Git { url, ref_ } => (url.clone(), ref_.clone()),
        MarketplaceSource::Path { path } => (path.clone(), None),
    };
    let item = ProfileItem {
        id: item_id(ProfileItemKind::Marketplace, name),
        kind: ProfileItemKind::Marketplace,
        name: name.to_owned(),
        description: Some(place.clone()),
        enabled: true,
        deletable: in_config,
        source: item_source,
        path: Some(path),
        warnings,
        meta: meta([("source", Some(place)), ("branch", branch)]),
        ..Default::default()
    };
    Entry { item: make_item(item, content), r#ref: Ref::Marketplace { name: name.to_owned(), source, in_config } }
}

async fn read_document(file: &str) -> Result<MarkdownDocument> {
    let parsed = match fs::read_file_to_string(file).await {
        Ok(text) => parse_markdown_document(&text, FrontmatterYamlOptions::default()),
        Err(error) => Err(error),
    };
    parsed.map_err(|error| profile_errors::unreadable(file, error.message()).into())
}

async fn read_document_view(file: &str) -> Result<MarkdownDocumentView> {
    let MarkdownDocument { frontmatter, body, .. } = read_document(file).await?;
    Ok(MarkdownDocumentView { frontmatter: frontmatter_to_json(&frontmatter), body })
}

async fn read_plugin_manifest(path: Option<&str>) -> PluginManifest {
    let Some(path) = path else { return PluginManifest::default() };
    for candidate in [".grok-plugin/plugin.json", ".claude-plugin/plugin.json", "plugin.json"] {
        let Ok(text) = fs::read_file_to_string(&join(&[path, candidate])).await else { continue };
        if let Ok(Value::Object(parsed)) = json::parse(&text) {
            let field = |field: &str| text_of(&parsed, field);
            return PluginManifest { name: field("name"), version: field("version"), description: field("description") };
        }
    }
    PluginManifest::default()
}

/// A skill or command found in one of the user-level roots.
struct FoundMarkdown {
    kind: ProfileItemKind,
    /// The directory or file name: the id's.
    file_name: String,
    /// The name Grok loads it under.
    name: String,
    description: Option<String>,
    frontmatter: Frontmatter,
    error: Option<String>,
    /// The item's path: a skill's directory, a command's file.
    path: String,
    file: String,
}
impl From<ScannedSkill> for FoundMarkdown {
    fn from(skill: ScannedSkill) -> Self {
        let name = grok_skill_name(&skill.frontmatter, &skill.name);
        let ScannedSkill { name: file_name, dir: path, skill_file: file, frontmatter, description, error, .. } = skill;
        Self { kind: ProfileItemKind::Skill, file_name, name, description, frontmatter, error, path, file }
    }
}
impl From<ScannedCommand> for FoundMarkdown {
    fn from(command: ScannedCommand) -> Self {
        let ScannedCommand { name, file, frontmatter, description, error, .. } = command;
        Self { kind: ProfileItemKind::Command, file_name: name.clone(), name, description, frontmatter, error, path: file.clone(), file }
    }
}

/// The skills and commands listed so far. Grok loads the first of a name, by priority.
struct MarkdownEntries<'a> {
    /// `[skills] disabled`.
    disabled: HashSet<&'a str>,
    /// Grok name to the label of the source Grok loads it from.
    winners: IndexMap<String, String>,
    entries: Vec<Entry>,
    /// Takes a directory that cannot be listed; the others are still shown.
    file_errors: &'a mut Vec<ProfileFileError>,
}
impl MarkdownEntries<'_> {
    async fn add(&mut self, found: impl Into<FoundMarkdown>, scope: MarkdownScope, source: ProfileItemSource) {
        let FoundMarkdown { kind, file_name, name, description, frontmatter, error, path, file } = found.into();
        let own = scope == MarkdownScope::User;
        let is_readable = error.is_none();
        let text = if own && is_readable { fs::read_file_to_string(&file).await.ok() } else { None };
        let content = text.map_or_else(
            || object([("path", Some(file.as_str().into())), ("frontmatter", Some(frontmatter_to_json(&frontmatter).into()))]),
            Value::String,
        );
        let mut warnings: Vec<_> = error.map(|error| warning("unreadable", error)).into_iter().collect();
        let winner = self.winners.get(&name);
        let is_shadowed = winner.is_some();
        if let Some(winner) = winner {
            let what = if kind == ProfileItemKind::Skill { "skill named" } else { "one named" };
            warnings.push(warning("shadowed", format!("Grok loads the {winner} {what} \"{name}\" instead.")));
        } else {
            self.winners.insert(name.clone(), source.label.clone());
        }
        let item = ProfileItem {
            id: if own { item_id(kind, &file_name) } else { item_id(kind, &format!("{}/{file_name}", scope.as_str())) },
            kind,
            name: name.clone(),
            description,
            enabled: !self.disabled.contains(name.as_str()),
            toggleable: !is_shadowed,
            editable: own && is_readable,
            deletable: own,
            source,
            path: Some(path.clone()),
            warnings,
            ..Default::default()
        };
        let r#ref = if kind == ProfileItemKind::Skill {
            Ref::Skill(SkillRef { scope, name, dir_name: file_name, dir: path, file })
        } else {
            Ref::Command(CommandRef { scope, name, file })
        };
        self.entries.push(Entry { item: make_item(item, content), r#ref });
    }

    async fn add_skills(&mut self, root: &str, scope: MarkdownScope, source: fn() -> ProfileItemSource) {
        for skill in self.listed(root, scan_skills(root).await) {
            self.add(skill, scope, source()).await;
        }
    }

    async fn add_commands(&mut self, root: &str, scope: MarkdownScope, source: fn() -> ProfileItemSource) {
        for command in self.listed(root, scan_commands(root, ScanCommandsOptions { nested: false }).await) {
            self.add(command, scope, source()).await;
        }
    }

    fn listed<T>(&mut self, root: &str, scanned: Result<Vec<T>>) -> Vec<T> {
        scanned.unwrap_or_else(|error| {
            self.file_errors.push(ProfileFileError { path: root.to_owned(), message: error.message().to_owned() });
            Vec::new()
        })
    }
}

/// One `grok inspect --json` run: no `data` means `error` says why.
#[derive(Clone, Debug, Default)]
struct InspectResult {
    data: Option<GrokInspect>,
    error: Option<String>,
}

/// An inspect answer and when it was asked for (ms).
#[derive(Clone, Debug)]
struct InspectCache {
    at: i64,
    result: InspectResult,
}

/// What [`GrokProfileAdapter::new`] takes next to the context.
#[derive(Clone)]
pub struct GrokProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
    /// Default: [`run_agent_cli_or_throw`].
    pub run_cli: Option<RunAgentCliFn>,
    /// The CLI's binary as the registry resolves it NOW, asked where TS reads `this.ctx.bin` (a getter there, a value in the Rust
    /// context). Default: the context's `bin`.
    pub bin: Option<Rc<dyn Fn() -> Option<String>>>,
}
impl GrokProfileAdapterDeps {
    /// `{ backups, stash }`.
    pub fn new(backups: Rc<ProfileBackups>, stash: Rc<ProfileStash>) -> Self {
        Self { backups, stash, run_cli: None, bin: None }
    }
}

/// Grok's [`ProfileAdapter`], used as `Rc<dyn ProfileAdapter>`. Between calls it keeps only the last inspect answer.
pub struct GrokProfileAdapter {
    /// Itself, for the inspect run that outlives the call that started it.
    this: Weak<Self>,
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
    run_cli: RunAgentCliFn,
    bin: Rc<dyn Fn() -> Option<String>>,
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    inspect_cache: RefCell<Option<InspectCache>>,
    inspect_in_flight: RefCell<Option<rt::Promise<InspectResult>>>,
    /// Bumped by every write: an inspect started before it never answers or caches for after it.
    inspect_generation: Cell<u64>,
}

impl GrokProfileAdapter {
    /// `new GrokProfileAdapter(ctx, deps)`: reads and runs nothing yet.
    pub fn new(ctx: ProfileAdapterContext, deps: GrokProfileAdapterDeps) -> Rc<Self> {
        let fixed_bin = ctx.bin.clone();
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ctx,
            backups: deps.backups,
            stash: deps.stash,
            run_cli: deps.run_cli.unwrap_or_else(|| Rc::new(|run| Box::pin(run_agent_cli_or_throw(run)))),
            bin: deps.bin.unwrap_or_else(|| Rc::new(move || fixed_bin.clone())),
            secrets: SecretDigester::new(),
            inspect_cache: RefCell::default(),
            inspect_in_flight: RefCell::default(),
            inspect_generation: Cell::new(0),
        })
    }
}

// Paths and writes
impl GrokProfileAdapter {
    fn grok_home(&self) -> &str {
        &self.ctx.homes.grok_home
    }
    fn home_path(&self, relative: &str) -> String {
        join(&[self.grok_home(), relative])
    }
    fn config_path(&self) -> String {
        self.home_path(CONFIG_TOML)
    }
    fn hooks_dir(&self) -> String {
        self.home_path("hooks")
    }
    fn skills_dir(&self) -> String {
        self.home_path("skills")
    }
    fn skill_dir(&self, name: &str) -> String {
        join(&[&self.skills_dir(), name])
    }
    fn commands_dir(&self) -> String {
        self.home_path("commands")
    }
    fn command_file(&self, name: &str) -> String {
        join(&[&self.commands_dir(), &format!("{name}.md")])
    }
    fn agents_path(&self) -> String {
        self.home_path("AGENTS.md")
    }
    fn legacy_path(&self) -> String {
        self.home_path("GROK.md")
    }
    fn agents_commands_dir(&self) -> String {
        join(&[&dirname(&self.ctx.homes.agents_skills_dir), "commands"])
    }
    fn write_options(&self) -> ProfileWriteOptions {
        ProfileWriteOptions::new(self.backups.clone(), AGENT)
    }
    fn markdown_options(&self, merge_existing: bool) -> MarkdownWriteOptions {
        MarkdownWriteOptions::new(self.backups.clone(), AGENT).with_merge_existing(merge_existing)
    }
}

// Reading
impl GrokProfileAdapter {
    async fn load(&self) -> Result<Model> {
        let mut file_errors = Vec::new();
        let config = self.read_config().await;
        if let Some(message) = &config.error {
            file_errors.push(ProfileFileError { path: config.path.clone(), message: message.clone() });
        }
        let hook_files = self.read_hook_files().await;
        for state in hook_files.values() {
            if let Some(message) = &state.error {
                file_errors.push(ProfileFileError { path: state.path.clone(), message: message.clone() });
            }
        }
        let inspect = self.inspect().await;
        let mut entries = self.mcp_entries(&config.doc, &inspect, &mut file_errors).await;
        entries.extend(self.markdown_entries(&config.doc, &inspect, &mut file_errors).await);
        entries.extend(self.hook_entries(&config.doc, &hook_files).await?);
        entries.extend(self.plugin_entries(&config.doc, &inspect).await);
        entries.extend(self.marketplace_entries(&config.doc, &mut file_errors).await);
        Ok(Model { config, hook_files, inspect, entries, file_errors })
    }

    async fn read_config(&self) -> ConfigState {
        let path = self.config_path();
        let text = match read_text_if_exists(&path).await {
            Ok(text) => text,
            Err(error) => return ConfigState { path, error: Some(error.message().to_owned()), ..Default::default() },
        };
        match text.as_deref().map(parse_toml) {
            None => ConfigState { path, ..Default::default() },
            Some(Ok(doc)) => ConfigState { path, text, doc, error: None },
            Some(Err(error)) => ConfigState { path, text, error: Some(::toml_patch::error_text(&error)), ..Default::default() },
        }
    }

    async fn read_hook_files(&self) -> IndexMap<String, HookFileState> {
        let mut states = IndexMap::new();
        let Ok(mut names) = fs::readdir(&self.hooks_dir()).await else { return states };
        names.retain(|name| name.ends_with(".json") && !name.starts_with('.'));
        rt::sort::sort(&mut names);
        for name in names {
            let path = join(&[&self.hooks_dir(), &name]);
            let state = match fs::read_file_to_string(&path).await {
                Err(error) if error.code() == Some("EISDIR") => continue,
                Err(error) => HookFileState { path, text: String::new(), data: None, error: Some(error.message().to_owned()) },
                Ok(text) => match parse_hook_file(&text) {
                    Ok(data) => HookFileState { path, text, data: Some(data), error: None },
                    Err(error) => HookFileState { path, text, data: None, error: Some(json_error(&error)) },
                },
            };
            states.insert(name, state);
        }
        states
    }

    fn inspect(&self) -> Promise<InspectResult> {
        let now = (self.ctx.now)().get_time() as i64;
        if let Some(cached) = &*self.inspect_cache.borrow()
            && now >= cached.at
            && now - cached.at < GROK_INSPECT_TTL_MS
        {
            return Promise::resolved(cached.result.clone());
        }
        if let Some(in_flight) = &*self.inspect_in_flight.borrow() {
            return in_flight.clone();
        }
        // Only ever `None` while the adapter is being dropped.
        let Some(this) = self.this.upgrade() else { return Promise::resolved(InspectResult::default()) };
        let generation = self.inspect_generation.get();
        let in_flight = rt::spawn(async move {
            let result = this.run_inspect().await;
            // A write landed while this ran: its answer may predate the write, so it is not kept (and it is no longer the one in flight).
            if generation == this.inspect_generation.get() {
                this.inspect_cache.replace(Some(InspectCache { at: now, result: result.clone() }));
                this.inspect_in_flight.replace(None);
            }
            result
        });
        if !in_flight.is_settled() {
            self.inspect_in_flight.replace(Some(in_flight.clone()));
        }
        in_flight
    }

    async fn run_inspect(&self) -> InspectResult {
        let failed = |error: String| InspectResult { data: None, error: Some(error) };
        if (self.bin)().is_none() {
            return failed("Grok is not installed.".to_owned());
        }
        match self.grok(&["inspect", "--json"], timeouts::INSPECT).await {
            Ok(output) => match parse_grok_inspect(&output.stdout) {
                Some(data) => InspectResult { data: Some(data), error: None },
                None => failed("`grok inspect --json` did not print an inspect report.".to_owned()),
            },
            Err(error) => {
                self.ctx.logger.warn(&format!("agent-profile grok: grok inspect failed: {}", error.message()));
                failed(error.message().to_owned())
            }
        }
    }

    /// Drops the cached inspect answer, and any run already under way, after every write.
    fn invalidate(&self) {
        self.inspect_cache.replace(None);
        self.inspect_in_flight.replace(None);
        self.inspect_generation.set(self.inspect_generation.get() + 1);
    }

    async fn mcp_entries(&self, doc: &TomlTable, inspect: &InspectResult, file_errors: &mut Vec<ProfileFileError>) -> Vec<Entry> {
        let mut entries = Vec::new();
        let disabled: HashSet<&str> = strings_in(get_toml_path(doc, &["disabled_mcp_servers"])).into_iter().collect();
        let mut taken: HashSet<String> = HashSet::new();
        for (name, value) in table_at(doc, &["mcp_servers"]).into_iter().flatten() {
            taken.insert(name.clone());
            let Some(table) = value.as_table() else { continue };
            let def = own_definition(table);
            let invalid_name = (!is_valid_mcp_server_name(name)).then(|| {
                let message = "Grok skips the tools of a server whose name does not start with a letter or \"_\", or ends in \"_\".";
                warning("invalid-name", message)
            });
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Mcp, name),
                kind: ProfileItemKind::Mcp,
                name: name.clone(),
                enabled: table.get("enabled").and_then(TomlValue::as_bool) != Some(false) && !disabled.contains(name.as_str()),
                toggleable: true,
                editable: true,
                deletable: true,
                source: user_source(),
                path: Some(self.config_path()),
                warnings: invalid_name.into_iter().collect(),
                meta: meta([("transport", Some(transport_of(&def).to_string()))]),
                ..Default::default()
            };
            // Keyed digests of env/header values: the revision reaches clients and must not be brute-forceable into a secret.
            let item = make_item(item, self.secrets.masked(&json_table(table)).into());
            entries.push(Entry { item, r#ref: Ref::McpOwn { name: name.clone(), table: table.clone() } });
        }
        let inherited = |server: InheritedMcp, warnings: Vec<ProfileItemWarning>| {
            let source = match (server.origin, &server.plugin_name) {
                (McpOrigin::Claude, _) => from_claude(),
                (McpOrigin::Plugin, Some(plugin)) => plugin_item_source(plugin),
                (McpOrigin::Cursor, _) => item_source(ProfileItemSourceType::Inherited, "From Cursor"),
                _ => item_source(ProfileItemSourceType::Inherited, "Inherited"),
            };
            let content = object([
                ("origin", Some(server.origin.as_str().into())),
                ("sourcePath", text_value(&server.source_path)),
                ("pluginName", text_value(&server.plugin_name)),
                ("transport", text_value(&server.transport)),
            ]);
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Mcp, &server.name),
                kind: ProfileItemKind::Mcp,
                name: server.name.clone(),
                enabled: !disabled.contains(server.name.as_str()),
                toggleable: true,
                source,
                path: server.source_path.clone(),
                warnings,
                meta: server.transport.clone().and_then(|transport| meta([("transport", Some(transport))])),
                ..Default::default()
            };
            Entry { item: make_item(item, content), r#ref: Ref::McpInherited(server) }
        };
        if let Some(data) = &inspect.data {
            for server in &data.mcp_servers {
                if server.source_type == "configToml" || !taken.insert(server.name.clone()) {
                    continue;
                }
                let kind = server.source_type.to_lowercase();
                let origin = match kind.as_str() {
                    kind if kind.contains("claude") => McpOrigin::Claude,
                    kind if kind.contains("cursor") => McpOrigin::Cursor,
                    "plugin" => McpOrigin::Plugin,
                    _ => McpOrigin::Other,
                };
                let server = InheritedMcp {
                    name: server.name.clone(),
                    origin,
                    source_path: server.source_path.clone(),
                    plugin_name: server.plugin_name.clone(),
                    transport: server.transport.clone(),
                };
                entries.push(inherited(server, Vec::new()));
            }
        } else if get_toml_path(doc, &["compat", "claude", "mcps"]).and_then(TomlValue::as_bool) != Some(false) {
            let warnings = inspect_warning(inspect);
            for (name, def) in self.read_mcp_servers(&self.ctx.homes.claude_json, false, Some(file_errors)).await {
                if !taken.insert(name.clone()) {
                    continue;
                }
                let server = InheritedMcp {
                    name,
                    origin: McpOrigin::Claude,
                    source_path: Some(self.ctx.homes.claude_json.clone()),
                    plugin_name: None,
                    transport: Some(transport_of(&def).to_string()),
                };
                entries.push(inherited(server, warnings.clone()));
            }
        }
        entries
    }

    /// The top-level `mcpServers` of another tool's JSON file; a plugin's may also be the whole file (`bare`).
    async fn read_mcp_servers(
        &self,
        path: &str,
        bare: bool,
        file_errors: Option<&mut Vec<ProfileFileError>>,
    ) -> IndexMap<String, JsonObject> {
        let parsed = match read_text_if_exists(path).await {
            Ok(None) => return IndexMap::new(),
            Ok(Some(text)) => json::parse(&text).map_err(|error| json_error_text(&error)),
            Err(error) => Err(error.message().to_owned()),
        };
        match parsed {
            Ok(parsed) => {
                let whole = parsed.as_object().filter(|_| bare);
                let servers = json::get_object(&parsed, &["mcpServers"]).or(whole).into_iter().flatten();
                servers.filter_map(|(name, def)| Some((name.clone(), def.as_object()?.clone()))).collect()
            }
            Err(message) => {
                if let Some(file_errors) = file_errors {
                    file_errors.push(ProfileFileError { path: path.to_owned(), message });
                }
                IndexMap::new()
            }
        }
    }

    async fn inherited_mcp_definition(&self, server: &InheritedMcp) -> Option<JsonObject> {
        match (server.origin, &server.source_path) {
            (McpOrigin::Claude, _) => self.read_mcp_servers(&self.ctx.homes.claude_json, false, None).await.shift_remove(&server.name),
            (McpOrigin::Plugin, Some(path)) => {
                self.read_mcp_servers(&join(&[path, ".mcp.json"]), true, None).await.shift_remove(&server.name)
            }
            _ => None,
        }
    }

    /// Whether removing the user's own server `name` must leave the name in `disabled_mcp_servers`: it is off, and Claude, Cursor or a
    /// plugin has one of that name (`grok inspect` does not list those behind an own one) or may have one.
    async fn keeps_mcp_name_off(&self, model: &Model, name: &str, table: &TomlTable) -> bool {
        let is_listed = || strings_in(get_toml_path(&model.config.doc, &["disabled_mcp_servers"])).contains(&name);
        if table.get("enabled").and_then(TomlValue::as_bool) != Some(false) && !is_listed() {
            return false;
        }
        let Some(inspect) = &model.inspect.data else { return true };
        let homes = &self.ctx.homes;
        let mut file_errors = Vec::new();
        for path in [homes.claude_json.clone(), join(&[&homes.home, ".cursor", "mcp.json"])] {
            if self.read_mcp_servers(&path, false, Some(&mut file_errors)).await.contains_key(name) {
                return true;
            }
        }
        for plugin in &inspect.plugins {
            let servers = match &plugin.path {
                Some(path) => self.read_mcp_servers(&join(&[path, ".mcp.json"]), true, Some(&mut file_errors)).await,
                None => IndexMap::new(),
            };
            let provided = plugin.provides.as_ref().and_then(|provides| provides.mcp_servers).unwrap_or(0);
            // Provided servers that are not in the file are declared somewhere else.
            if servers.contains_key(name) || servers.is_empty() && provided > 0 {
                return true;
            }
        }
        !file_errors.is_empty()
    }

    async fn markdown_entries(&self, doc: &TomlTable, inspect: &InspectResult, file_errors: &mut Vec<ProfileFileError>) -> Vec<Entry> {
        let disabled = strings_in(get_toml_path(doc, &["skills", "disabled"])).into_iter().collect();
        let claude_compat = get_toml_path(doc, &["compat", "claude", "skills"]).and_then(TomlValue::as_bool) != Some(false);
        let claude_dir = &self.ctx.homes.claude_dir;
        let mut found = MarkdownEntries { disabled, winners: IndexMap::new(), entries: Vec::new(), file_errors };
        found.add_skills(&self.skills_dir(), MarkdownScope::User, user_source).await;
        found.add_commands(&self.commands_dir(), MarkdownScope::User, user_source).await;
        found.add_skills(&self.ctx.homes.agents_skills_dir, MarkdownScope::Agents, shared_agents).await;
        found.add_commands(&self.agents_commands_dir(), MarkdownScope::Agents, shared_agents).await;
        if claude_compat {
            found.add_skills(&join(&[claude_dir, "skills"]), MarkdownScope::Claude, from_claude).await;
            found.add_commands(&join(&[claude_dir, "commands"]), MarkdownScope::Claude, from_claude).await;
        }
        found.add_skills(&join(&[self.grok_home(), "bundled", "skills"]), MarkdownScope::Bundled, bundled).await;

        // Plugin skills and commands never override a native one (they stay invocable as `plugin:name`), but `[skills] disabled` takes bare
        // names: turning one off would also turn off a native one of the same name.
        let MarkdownEntries { disabled, winners, mut entries, .. } = found;
        for skill in inspect.data.iter().flat_map(|data| &data.skills) {
            let (Some(plugin), Some(file)) = (&skill.plugin_name, &skill.path) else { continue };
            if skill.source_type != "plugin" {
                continue;
            }
            let kind = if is_command_path(file) { ProfileItemKind::Command } else { ProfileItemKind::Skill };
            let collides = winners.contains_key(&skill.name);
            let shared = collides.then(|| {
                let message = format!("Shares its name with another {kind}: Grok turns both on or off together, so turn that one off instead.");
                warning("name-shared", message)
            });
            let dir = dirname(file);
            let item = ProfileItem {
                id: item_id(kind, &format!("plugin/{plugin}/{}", skill.name)),
                kind,
                name: skill.name.clone(),
                description: skill.description.clone(),
                enabled: !disabled.contains(skill.name.as_str()),
                toggleable: !collides,
                source: plugin_item_source(plugin),
                path: Some(if kind == ProfileItemKind::Skill { dir.clone() } else { file.clone() }),
                warnings: shared.into_iter().collect(),
                ..Default::default()
            };
            let content = object([("path", Some(file.as_str().into())), ("description", text_value(&skill.description))]);
            let (scope, name, file) = (MarkdownScope::Plugin, skill.name.clone(), file.clone());
            let r#ref = if kind == ProfileItemKind::Skill {
                Ref::Skill(SkillRef { scope, name, dir_name: basename(&dir), dir, file })
            } else {
                Ref::Command(CommandRef { scope, name, file })
            };
            entries.push(Entry { item: make_item(item, content), r#ref });
        }
        entries
    }

    async fn hook_entries(&self, doc: &TomlTable, hook_files: &IndexMap<String, HookFileState>) -> Result<Vec<Entry>> {
        let mut entries: IndexMap<String, Entry> = IndexMap::new();
        let mut push = |item: ProfileItem, r#ref: Ref| {
            entries.entry(item.id.clone()).or_insert(Entry { item, r#ref });
        };
        for (file, state) in hook_files {
            let Some(data) = &state.data else { continue };
            for location in list_handlers(file, data.get("hooks")) {
                let locked = file == GROK_ORQUESTER_HOOK_FILE;
                let item = hook_item(&location, HookItemOptions { locked, path: state.path.clone(), ..Default::default() });
                push(item, Ref::HookFile(location));
            }
        }
        for location in list_handlers(CONFIG_TOML, doc.get("hooks").map(hashable_toml).as_ref()) {
            let options = HookItemOptions {
                read_only: true,
                path: self.config_path(),
                warnings: vec![open_file_warning("config-toml-hook", "Defined in config.toml: change it in that file.")],
                ..Default::default()
            };
            push(hook_item(&location, options), Ref::HookToml(location));
        }
        for entry in self.stash.list(AGENT).await? {
            let StashOriginal::Fragment { data } = &entry.original else { continue };
            if entry.kind != ProfileItemKind::Hook {
                continue;
            }
            let Some(location) = fragment_location(data).filter(|location| hook_id(location) == entry.id) else {
                self.ctx.logger.warn(&format!("agent-profile grok: skipping stashed hook {}: not a Grok hook fragment", entry.dir));
                continue;
            };
            let item = hook_item(&location, HookItemOptions { stashed: true, path: entry.dir, ..Default::default() });
            push(item, Ref::HookStash(location));
        }
        Ok(entries.into_values().collect())
    }

    fn classify_plugin(&self, path: Option<&str>) -> PluginWhere {
        let inside = |dir: &str| path.is_some_and(|path| path.strip_prefix(dir).is_some_and(|rest| rest.starts_with(SEP)));
        if inside(&self.home_path("installed-plugins")) {
            PluginWhere::Installed
        } else if inside(&self.home_path("plugins")) {
            PluginWhere::PluginsDir
        } else if inside(&self.ctx.homes.claude_dir) {
            PluginWhere::Claude
        } else {
            PluginWhere::Other
        }
    }

    /// `installed-plugins/registry.json`: plugin name to its install, and the other plugins installed from the same source (`siblings`: Grok
    /// uninstalls those only together). Tolerant: an unreadable registry is empty.
    async fn read_registry(&self) -> IndexMap<String, RegistryPlugin> {
        let mut out = IndexMap::new();
        let text = fs::read_file_to_string(&join(&[self.grok_home(), "installed-plugins", "registry.json"])).await;
        let Ok(parsed) = text.and_then(|text| json::parse(&text)) else { return out };
        for (_, repo) in json::get_object(&parsed, &["repos"]).into_iter().flatten() {
            let Some(plugins) = json::get_object(repo, &["plugins"]) else { continue };
            for (name, info) in plugins {
                let text = |value: &Value, path: &[&str]| json::get_str(value, path).map(str::to_owned);
                let plugin = RegistryPlugin {
                    path: text(repo, &["path"]),
                    version: text(info, &["version"]),
                    marketplace: text(repo, &["marketplace", "source_display_name"]),
                    siblings: plugins.keys().filter(|other| *other != name).cloned().collect(),
                };
                out.insert(name.clone(), plugin);
            }
        }
        out
    }

    async fn plugin_entries(&self, doc: &TomlTable, inspect: &InspectResult) -> Vec<Entry> {
        let registry = self.read_registry().await;
        let found = match &inspect.data {
            Some(data) => data.plugins.clone(),
            None => {
                let installed = registry.iter();
                let mut found: Vec<InspectPlugin> =
                    installed.map(|(name, info)| InspectPlugin { name: name.clone(), path: info.path.clone(), ..Default::default() }).collect();
                let mut names = fs::readdir(&self.home_path("plugins")).await.unwrap_or_default();
                names.retain(|name| !name.starts_with('.'));
                rt::sort::sort(&mut names);
                for dir_name in names {
                    let path = join(&[self.grok_home(), "plugins", &dir_name]);
                    let name = read_plugin_manifest(Some(&path)).await.name.unwrap_or(dir_name);
                    found.push(InspectPlugin { name, path: Some(path), ..Default::default() });
                }
                found
            }
        };
        let warnings = inspect_warning(inspect);
        let mut entries: Vec<Entry> = Vec::new();
        let mut seen = HashSet::new();
        for InspectPlugin { name, path, provides } in found {
            if !seen.insert(name.clone()) {
                continue;
            }
            let r#where = self.classify_plugin(path.as_deref());
            let manifest = read_plugin_manifest(path.as_deref()).await;
            let installed = registry.get(&name);
            let version = installed.and_then(|installed| installed.version.clone()).or(manifest.version);
            let marketplace = installed.and_then(|installed| installed.marketplace.clone());
            // `grok plugin uninstall` removes a whole install: one of several plugins installed from one source cannot be deleted alone.
            let siblings =
                installed.filter(|_| r#where == PluginWhere::Installed).map(|installed| installed.siblings.clone()).unwrap_or_default();
            let mut warnings = warnings.clone();
            if !siblings.is_empty() {
                let message = format!(
                    "Installed together with {}: Grok uninstalls them only together (grok plugin uninstall {name} --confirm). Turn it off instead.",
                    siblings.join(", ")
                );
                warnings.push(warning("shared-install", message));
            }
            let content = object([
                ("path", text_value(&path)),
                ("where", Some(r#where.as_str().into())),
                ("version", text_value(&version)),
                ("siblings", Some(json::to_value(&siblings))),
            ]);
            let item = ProfileItem {
                id: item_id(ProfileItemKind::Plugin, &name),
                kind: ProfileItemKind::Plugin,
                name: name.clone(),
                description: manifest.description.clone(),
                enabled: plugin_on(doc, &name),
                toggleable: true,
                deletable: (r#where == PluginWhere::Installed && siblings.is_empty()) || r#where == PluginWhere::PluginsDir,
                source: match r#where {
                    PluginWhere::Claude => from_claude(),
                    PluginWhere::Other => item_source(ProfileItemSourceType::User, "Custom path"),
                    _ => user_source(),
                },
                path: path.clone(),
                warnings,
                meta: meta([("version", version.clone()), ("marketplace", marketplace.clone())]),
                ..Default::default()
            };
            let plugin = PluginRef { name, path, r#where, version, marketplace, description: manifest.description, provides };
            entries.push(Entry { item: make_item(item, content), r#ref: Ref::Plugin(plugin) });
        }
        entries
    }

    async fn marketplace_entries(&self, doc: &TomlTable, file_errors: &mut Vec<ProfileFileError>) -> Vec<Entry> {
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let sources = get_toml_path(doc, &["marketplace", "sources"]).and_then(TomlValue::as_array);
        for raw in sources.into_iter().flatten().filter_map(TomlValue::as_table) {
            let Some(name) = raw.get("name").and_then(TomlValue::as_str).filter(|name| !seen.contains(*name)) else { continue };
            let Some(source) = marketplace_source_of(raw) else { continue };
            seen.insert(name.to_owned());
            let options = MarketplaceItemOptions {
                in_config: true,
                source: user_source(),
                warnings: Vec::new(),
                content: json_table(raw).into(),
                path: self.config_path(),
            };
            entries.push(marketplace_entry(name, source, options));
        }
        let settings = [
            (self.home_path("settings.json"), item_source(ProfileItemSourceType::User, "settings.json"), true),
            (join(&[&self.ctx.homes.claude_dir, "settings.json"]), from_claude(), false),
        ];
        for (path, item_source, own) in settings {
            let parsed = match read_text_if_exists(&path).await.and_then(|text| text.as_deref().map(json::parse).transpose()) {
                Ok(None) => continue,
                Ok(Some(parsed)) => parsed,
                Err(error) => {
                    if own {
                        file_errors.push(ProfileFileError { path, message: json_error(&error) });
                    }
                    continue;
                }
            };
            for (name, value) in json::get_object(&parsed, &["extraKnownMarketplaces"]).into_iter().flatten() {
                if seen.contains(name) {
                    continue;
                }
                let field = |field: &str| json::get_str(value, &["source", field]).map(str::to_owned);
                let market = match json::get_str(value, &["source", "source"]) {
                    Some("github") => field("repo").map(|repo| MarketplaceSource::Github { repo, ref_: None }),
                    Some("git") => field("url").map(|url| MarketplaceSource::Git { url, ref_: None }),
                    Some("local" | "directory") => field("path").map(|path| MarketplaceSource::Path { path }),
                    _ => None,
                };
                let Some(market) = market else { continue };
                seen.insert(name.clone());
                let options = MarketplaceItemOptions {
                    in_config: false,
                    source: item_source.clone(),
                    warnings: vec![open_file_warning("settings-marketplace", format!("Declared in {path}: change it in that file."))],
                    content: value.clone(),
                    path: path.clone(),
                };
                entries.push(marketplace_entry(name, market, options));
            }
        }
        entries
    }

    /// The info of `AGENTS.md`, whose text is `current` (`None`: no file).
    async fn instructions_info(&self, current: Option<&str>) -> ProfileInstructionsInfo {
        let path = self.agents_path();
        let mut warnings = Vec::new();
        let legacy_path = Some(self.legacy_path());
        let legacy_path = if path_kind(&self.legacy_path()).await.is_ok_and(|kind| kind.is_some()) { legacy_path } else { None };
        if legacy_path.is_some() {
            warnings.push(open_file_warning("legacy-grok-md", "~/.grok/GROK.md is never read by Grok. Move its text into AGENTS.md."));
        }
        let mtime = match current {
            Some(_) => fs::stat(&path).await.ok().and_then(|stat| Date::from_ms(stat.mtime.date()).to_iso_string().ok()),
            None => None,
        };
        let text = current.unwrap_or_default();
        ProfileInstructionsInfo {
            path,
            exists: current.is_some(),
            bytes: text.len() as i64,
            lines: line_count(text),
            mtime,
            revision: current.map(content_hash).unwrap_or_default(),
            warnings,
            legacy_path,
            origin: rt::Origin::new(),
        }
    }

    async fn read_agents(&self) -> Result<Option<String>> {
        let path = self.agents_path();
        read_text_if_exists(&path).await.map_err(|error| profile_errors::unreadable(&path, error.message()).into())
    }

    /// `AGENTS.md` for a write, which must still be at `revision`.
    async fn read_agents_at(&self, revision: &str) -> Result<Option<String>> {
        let current = self.read_agents().await?;
        if revision != current.as_deref().map(content_hash).unwrap_or_default() {
            return Err(profile_errors::conflict_with("AGENTS.md changed on disk since you opened it.").into());
        }
        Ok(current)
    }
}

// Writing
impl GrokProfileAdapter {
    /// Applies `edits` to `config.toml`, comment-preserving and verified; refuses an unreadable or moved file.
    async fn write_config(&self, config: &ConfigState, edits: impl IntoIterator<Item = Option<TomlEdit>>) -> Result<()> {
        let edits: Vec<TomlEdit> = edits.into_iter().flatten().collect();
        if edits.is_empty() {
            return Ok(());
        }
        config.require_readable()?;
        if read_text_if_exists(&config.path).await? != config.text {
            let message = "config.toml changed on disk while this change was being made. The list has been refreshed.";
            return Err(profile_errors::conflict_with(message).into());
        }
        let before = config.text.as_deref().unwrap_or_default();
        let next = edit_toml(before, &edits).map_err(|error| {
            let message = format!("{} could not be edited safely ({}); nothing was written.", config.path, error.message());
            AgentProfileError::new(500, AgentProfileErrorCode::WriteVerifyFailed, message)
        })?;
        if next == before {
            return Ok(());
        }
        let written = write_profile_file_verified(&config.path, next, &self.write_options().verified(verify_toml)).await;
        self.invalidate();
        written.map(drop)
    }

    async fn write_hook_file(&self, model: &Model, file: &str, data: &JsonObject) -> Result<()> {
        if file == GROK_ORQUESTER_HOOK_FILE {
            return Err(profile_errors::locked(file).into());
        }
        assert_safe_segment(file)?;
        let state = model.hook_files.get(file);
        let path = join(&[&self.hooks_dir(), file]);
        if let Some(HookFileState { path, error: Some(error), .. }) = state {
            return Err(profile_errors::unreadable(path, error).into());
        }
        if read_text_if_exists(&path).await?.as_deref() != state.map(|state| state.text.as_str()) {
            let message = format!("{file} changed on disk while this change was being made. The list has been refreshed.");
            return Err(profile_errors::conflict_with(message).into());
        }
        let written = write_profile_file_verified(&path, serialize_hook_file(data), &self.write_options().verified(verify_hook_file)).await;
        self.invalidate();
        written.map(drop)
    }

    async fn grok(&self, args: &[&str], timeout_ms: i64) -> Result<AgentCliResult> {
        let bin = (self.bin)().ok_or_else(|| profile_errors::not_installed("Grok"))?;
        let is_dir = fs::stat(self.grok_home()).await.is_ok_and(|stat| stat.is_directory());
        let words = if args.starts_with(&["plugin", "marketplace"]) { 3 } else { 2 };
        let label = [&["grok"], &args[..words.min(args.len())]].concat().join(" ");
        let home = &self.ctx.homes.home;
        (self.run_cli)(AgentCliRun {
            bin,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            timeout_ms,
            cwd: Some(if is_dir { self.grok_home().to_owned() } else { os::tmpdir() }),
            env: Some(IndexMap::from([("HOME".to_owned(), home.clone()), ("GROK_HOME".to_owned(), self.grok_home().to_owned())])),
            label: Some(label),
            redact: Some(RedactCliOutputOptions { home_dirs: Some(vec![home.clone()]), ..Default::default() }),
            ..Default::default()
        })
        .await
    }

    /// A `grok plugin …` call that rewrites `config.toml` itself: refused when the file is unreadable, backed up first, and followed by a
    /// note when Grok's rewrite dropped comments. Answers what it printed and the notes.
    async fn grok_rewriting_config(&self, model: &Model, args: &[&str], timeout_ms: i64) -> Result<(AgentCliResult, Vec<String>)> {
        model.config.require_readable()?;
        let before = model.config.text.as_deref();
        if before.is_some() {
            self.backups.save(AGENT, &resolve_write_target(&self.config_path()).await?).await?;
        }
        let output = self.grok(args, timeout_ms).await;
        self.invalidate();
        let output = output?;
        let mut notes = Vec::new();
        let after = read_text_if_exists(&self.config_path()).await.ok().flatten();
        if before.zip(after.as_deref()).is_some_and(|(before, after)| count_comments(after) < count_comments(before)) {
            let note = "Grok rewrote config.toml and dropped comments from it; the previous version is kept in the agent profile backups.";
            notes.push(note.to_owned());
        }
        Ok((output, notes))
    }

    async fn create_mcp(&self, draft: &McpServerDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        assert_mcp_server_name(&draft.name)?;
        let model = self.load().await?;
        model.config.require_readable()?;
        let taken = taken_mcp_names(&model);
        let mut name = draft.name.clone();
        let mut notes = Vec::new();
        let mut existing = None;
        if taken.contains(&name) {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(&name).into()),
                ProfileConflictPolicy::KeepBoth => {
                    name = next_free_name(&name, |candidate| taken.contains(candidate), PROFILE_MCP_NAME_MAX, is_valid_mcp_server_name)?;
                    notes.push(format!("Added as \"{name}\"."));
                }
                ProfileConflictPolicy::Replace => {
                    existing = table_at(&model.config.doc, &["mcp_servers", &name]);
                    if existing.is_none() {
                        notes.push(format!("Grok now uses this server instead of the inherited one named \"{name}\"."));
                    }
                }
            }
        }
        let table = build_mcp_table(draft, existing, false)?;
        // The off list can still have the name of a server that is gone.
        let list = if taken.contains(&name) { None } else { off_list_edit(&model.config.doc, &["disabled_mcp_servers"], &name, true)? };
        self.write_config(&model.config, [Some(TomlEdit::set(&["mcp_servers", &name], table)), list]).await?;
        Ok(mutated(ProfileItemKind::Mcp, &name, notes))
    }

    async fn create_skill(&self, mut document: MarkdownDocumentDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        assert_skill_name(&document.name)?;
        assert_safe_segment(&document.name)?;
        let mut notes = Vec::new();
        if path_kind(&self.skill_dir(&document.name)).await?.is_some() {
            document.name = self.claim_skill_name(document.name, on_conflict, &mut notes).await?;
        }
        let name = document.name.clone();
        write_skill(&self.skills_dir(), document, &self.markdown_options(false)).await?;
        self.invalidate();
        Ok(mutated(ProfileItemKind::Skill, &name, notes))
    }

    /// The name a new skill takes when `name` is in use, per `on_conflict`. "replace" removes the old skill (backed up) before the new one is
    /// written: its other files must not linger, and a symlinked skill loses only its link: never is the shared skill it points at
    /// (Claude's, `~/.agents`') overwritten.
    async fn claim_skill_name(&self, name: String, on_conflict: ProfileConflictPolicy, notes: &mut Vec<String>) -> Result<String> {
        match on_conflict {
            ProfileConflictPolicy::Fail => Err(profile_errors::exists(&name).into()),
            ProfileConflictPolicy::KeepBoth => {
                let name = self.next_free_skill_name(&name, &IndexSet::new()).await?;
                notes.push(format!("Added as \"{name}\"."));
                Ok(name)
            }
            ProfileConflictPolicy::Replace => {
                remove_profile_path(&self.skill_dir(&name), &self.write_options()).await?;
                Ok(name)
            }
        }
    }

    async fn create_command(&self, mut document: MarkdownItemDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        assert_flat_command(&document.name)?;
        let mut notes = Vec::new();
        if self.is_command_name_taken(&document.name).await? {
            match on_conflict {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(&document.name).into()),
                ProfileConflictPolicy::KeepBoth => {
                    document.name = self.next_free_command_name(&document.name, &IndexSet::new()).await?;
                    notes.push(format!("Added as \"{}\".", document.name));
                }
                // As for skills: a symlinked command loses only its link, never its target's text.
                ProfileConflictPolicy::Replace => {
                    remove_profile_path(&self.command_file(&document.name), &self.write_options()).await?;
                }
            }
        }
        let name = document.name.clone();
        write_command(&self.commands_dir(), document, &self.markdown_options(false)).await?;
        self.invalidate();
        Ok(mutated(ProfileItemKind::Command, &name, notes))
    }

    async fn create_hook(&self, draft: &HookDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let location = hook_from_draft(draft, GROK_PROFILE_HOOK_FILE, None)?;
        let id = hook_id(&location);
        let model = self.load().await?;
        if model.has(&id) {
            if on_conflict == ProfileConflictPolicy::Fail {
                return Err(profile_errors::exists(&draft.command).into());
            }
            return Ok(changed(id, vec!["An identical hook already exists.".to_owned()]));
        }
        // With no file yet, `insert_handler` makes its `hooks`.
        let data = model.hook_data(GROK_PROFILE_HOOK_FILE).cloned().unwrap_or_default();
        self.write_hook_file(&model, GROK_PROFILE_HOOK_FILE, &insert_handler(&data, &location)).await?;
        Ok(changed(id, Vec::new()))
    }

    async fn install_plugin(&self, draft: &PluginInstallDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let (source, known_name) = match draft {
            PluginInstallDraft::Spec { spec } => {
                let source = cli_argument(spec, "The plugin source")?;
                refuse_url_credentials(&source)?;
                (source, None)
            }
            PluginInstallDraft::Marketplace { plugin, marketplace } => {
                let name = cli_argument(plugin, "The plugin name")?;
                let marketplace = cli_argument(marketplace, "The marketplace")?;
                if rt::re!(r"[@\s]").test(&name) {
                    return Err(profile_errors::invalid_item(format!("\"{name}\" is not a plugin name.")).into());
                }
                (format!("{name}@{marketplace}"), Some(name))
            }
        };
        let model = self.load().await?;
        if let Some(name) = &known_name
            && model.has(&item_id(ProfileItemKind::Plugin, name))
            && on_conflict == ProfileConflictPolicy::Fail
        {
            return Err(profile_errors::exists(name).into());
        }
        let args = ["plugin", "install", &source, "--trust"];
        let (output, cli_notes) = self.grok_rewriting_config(&model, &args, timeouts::INSTALL).await?;
        let names: Vec<String> = match rt::re!(r"Installed \d+ plugin\(s\) from .*?: (.+)$", "m").exec(&output.stdout) {
            Some(installed) => installed.str(1).split(',').map(str16::trim).filter(|name| !name.is_empty()).map(str::to_owned).collect(),
            None => known_name.into_iter().collect(),
        };
        let mut notes = vec!["Installed and turned on for new Grok sessions.".to_owned()];
        notes.extend(cli_notes);
        Ok(AdapterMutationResult { item_ids: names.iter().map(|name| item_id(ProfileItemKind::Plugin, name)).collect(), notes })
    }

    async fn add_marketplace(&self, draft: &MarketplaceDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        let (argument, ref_) = match &draft.source {
            MarketplaceSource::Github { repo, ref_ } => {
                let argument = cli_argument(repo, "The GitHub repository")?;
                if !rt::re!(r"^[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+$").test(&argument) {
                    return Err(profile_errors::invalid_item(format!("\"{argument}\" is not an owner/repo name.")).into());
                }
                (argument, ref_.as_deref())
            }
            MarketplaceSource::Git { url, ref_ } => {
                let argument = cli_argument(url, "The git URL")?;
                refuse_url_credentials(&argument)?;
                (argument, ref_.as_deref())
            }
            MarketplaceSource::Path { path } => {
                let argument = cli_argument(path, "The path")?;
                if !argument.starts_with('/') {
                    return Err(profile_errors::invalid_item("A marketplace path must be absolute.").into());
                }
                (argument, None)
            }
        };
        if ref_.is_some_and(|ref_| str16::trim(ref_).is_empty() || has_line_break_or_nul(ref_)) {
            return Err(profile_errors::invalid_item("The branch must be one line of text.").into());
        }
        let model = self.load().await?;
        if let Some(name) = &draft.name
            && model.has(&item_id(ProfileItemKind::Marketplace, name))
            && on_conflict == ProfileConflictPolicy::Fail
        {
            return Err(profile_errors::exists(name).into());
        }
        let marketplaces = model.entries.iter().filter(|entry| matches!(entry.r#ref, Ref::Marketplace { .. }));
        let before: HashSet<&str> = marketplaces.map(|entry| entry.item.name.as_str()).collect();
        let args = ["plugin", "marketplace", "add", &argument];
        let (output, mut notes) = self.grok_rewriting_config(&model, &args, timeouts::MARKETPLACE_ADD).await?;
        let after = self.load().await?;
        let is_added =
            |entry: &&Entry| matches!(entry.r#ref, Ref::Marketplace { in_config: true, .. }) && !before.contains(entry.item.name.as_str());
        let added = after.entries.iter().find(is_added).map(|entry| entry.item.name.clone());
        let printed = || Some(rt::re!(r"Added marketplace source: (.+?) \(").exec(&output.stdout)?.str(1).to_owned());
        let Some(name) = added.or_else(printed) else { return Ok(AdapterMutationResult { item_ids: Vec::new(), notes }) };
        if json::non_empty(draft.name.as_deref().map(str16::trim)).is_some_and(|wanted| wanted != name) {
            notes.push(format!("Grok named this marketplace \"{name}\"."));
        }
        let path = ["marketplace", "sources"];
        if let Some(branch) = ref_
            && let Some(TomlValue::Array(sources)) = get_toml_path(&after.config.doc, &path)
        {
            let mut next = sources.clone();
            for entry in next.iter_mut().filter_map(TomlValue::as_table_mut) {
                if entry.get("name").and_then(TomlValue::as_str) == Some(name.as_str()) {
                    entry.insert("branch", str16::trim(branch));
                }
            }
            self.write_config(&after.config, [Some(TomlEdit::set(&path, next))]).await?;
        }
        Ok(mutated(ProfileItemKind::Marketplace, &name, notes))
    }

    async fn update_mcp(&self, model: &Model, name: &str, table: &TomlTable, draft: &McpServerDraft) -> Result<AdapterMutationResult> {
        assert_mcp_server_name(&draft.name)?;
        let next = build_mcp_table(draft, Some(table), true)?;
        if draft.name == name {
            self.write_config(&model.config, [Some(TomlEdit::set(&["mcp_servers", name], next))]).await?;
            return Ok(mutated(ProfileItemKind::Mcp, name, Vec::new()));
        }
        if model.entries.iter().any(|entry| entry.item.kind == ProfileItemKind::Mcp && entry.item.name == draft.name) {
            return Err(profile_errors::exists(&draft.name).into());
        }
        let doc = &model.config.doc;
        let path = ["disabled_mcp_servers"];
        let list = if self.keeps_mcp_name_off(model, name, table).await {
            list_edit(doc, &path, &[name, &draft.name], None, true)?
        } else {
            match rename_in_list(doc, &path, name, &draft.name, false)? {
                None => off_list_edit(doc, &path, &draft.name, true)?,
                renamed => renamed,
            }
        };
        let edits = [
            Some(TomlEdit::delete(&["mcp_servers", name])),
            Some(TomlEdit::set(&["mcp_servers", &draft.name], next)),
            list,
        ];
        self.write_config(&model.config, edits).await?;
        Ok(mutated(ProfileItemKind::Mcp, &draft.name, Vec::new()))
    }

    async fn update_skill(&self, skill: &SkillRef, document: MarkdownDocumentDraft) -> Result<AdapterMutationResult> {
        if document.name != skill.dir_name {
            let message = "Grok skills cannot be renamed here: create one under the new name and delete this one.";
            return Err(profile_errors::invalid(message).into());
        }
        write_skill(&self.skills_dir(), document, &self.markdown_options(true)).await?;
        self.invalidate();
        Ok(mutated(ProfileItemKind::Skill, &skill.dir_name, Vec::new()))
    }

    async fn update_command(&self, model: &Model, command: &CommandRef, document: MarkdownDocumentDraft) -> Result<AdapterMutationResult> {
        assert_flat_command(&document.name)?;
        if document.name == command.name {
            write_command(&self.commands_dir(), document, &self.markdown_options(true)).await?;
            self.invalidate();
            return Ok(mutated(ProfileItemKind::Command, &command.name, Vec::new()));
        }
        if self.is_command_name_taken(&document.name).await? {
            return Err(profile_errors::exists(&document.name).into());
        }
        let MarkdownDocument { mut frontmatter, .. } = read_document(&command.file).await?;
        let path = ["skills", "disabled"];
        let was_off = strings_in(get_toml_path(&model.config.doc, &path)).contains(&command.name.as_str());
        frontmatter.extend(frontmatter_from_json(&document.frontmatter));
        let name = document.name;
        let draft = MarkdownItemDraft { name: name.clone(), frontmatter, body: document.body };
        write_command(&self.commands_dir(), draft, &self.markdown_options(false)).await?;
        self.invalidate();
        let move_entry = async {
            // Read again: a list from before the inspect would undo what was turned on or off meanwhile.
            let fresh = self.read_config().await;
            if was_off {
                fresh.require_readable()?;
            }
            let keep_from = model.is_name_shared(&command.name, &item_id(ProfileItemKind::Command, &command.name));
            self.write_config(&fresh, [rename_in_list(&fresh.doc, &path, &command.name, &name, keep_from)?]).await
        };
        if let Err(error) = move_entry.await {
            // The old command and its entry in the off list are untouched: only the new file goes.
            fs::rm(&self.command_file(&name), fs::RmOptions::FORCE).await?;
            return Err(error);
        }
        remove_profile_path(&command.file, &self.write_options()).await?;
        Ok(mutated(ProfileItemKind::Command, &name, Vec::new()))
    }

    async fn update_hook(&self, model: &Model, from: &HookLocation, is_stashed: bool, draft: &HookDraft) -> Result<AdapterMutationResult> {
        let to = hook_from_draft(draft, &from.file, Some(&from.handler))?;
        let (new_id, old_id) = (hook_id(&to), hook_id(from));
        if new_id == old_id {
            return Ok(changed(old_id, Vec::new()));
        }
        if model.has(&new_id) {
            return Err(profile_errors::exists(&draft.command).into());
        }
        if is_stashed {
            self.stash.remove(AGENT, ProfileItemKind::Hook, &old_id).await?;
            let command = text_of(&to.handler, "command").unwrap_or_default();
            self.stash.stash_fragment(AGENT, ProfileItemKind::Hook, &new_id, &command, location_json(&to), None).await?;
            return Ok(changed(new_id, Vec::new()));
        }
        let next = model.hook_data(&from.file).and_then(|data| replace_handler(data, from, &to));
        self.write_hook_file(model, &from.file, &next.ok_or_else(profile_errors::conflict)?).await?;
        Ok(changed(new_id, Vec::new()))
    }

    /// Off: the handler moves from its file to the stash.
    async fn stash_hook(&self, model: &Model, item: &ProfileItem, location: &HookLocation) -> Result<()> {
        let (kind, id) = (ProfileItemKind::Hook, item.id.as_str());
        let next = model.hook_data(&location.file).and_then(|data| remove_handler(data, location));
        let next = next.ok_or_else(profile_errors::conflict)?;
        // A stashed copy whose fragment hashes to this id is this very hook, re-added by hand meanwhile (the snapshot hides it behind the
        // live one): dropping it loses nothing; keeping it would refuse this "off".
        let stashed = self.stash.get(AGENT, kind, id).await?;
        let twin = stashed.as_ref().and_then(|stashed| fragment_location(stashed.original.data()?));
        if twin.is_some_and(|twin| hook_id(&twin) == id) {
            self.stash.remove(AGENT, kind, id).await?;
        }
        self.stash.stash_fragment(AGENT, kind, id, &item.name, location_json(location), None).await?;
        if let Err(error) = self.write_hook_file(model, &location.file, &next).await {
            self.stash.remove(AGENT, kind, id).await?;
            return Err(error);
        }
        Ok(())
    }

    /// On: the handler goes back from the stash to its file.
    async fn restore_hook(&self, model: &Model, id: &str, location: &HookLocation) -> Result<()> {
        let data = model.hook_data(&location.file).cloned().unwrap_or_default();
        let present = list_handlers(&location.file, data.get("hooks")).iter().any(|candidate| hook_id(candidate) == id);
        if !present {
            self.write_hook_file(model, &location.file, &insert_handler(&data, location)).await?;
        }
        self.stash.remove(AGENT, ProfileItemKind::Hook, id).await?;
        Ok(())
    }

    // Keep-both names: one code path for creates, imports and card previews.

    async fn is_command_name_taken(&self, candidate: &str) -> Result<bool> {
        Ok(path_kind(&self.command_file(candidate)).await?.is_some())
    }

    /// The first free `name-<n>` among the skills directory's entries.
    async fn next_free_skill_name(&self, name: &str, also_taken: &IndexSet<String>) -> Result<String> {
        let used = fs::readdir(&self.skills_dir()).await.unwrap_or_default();
        let taken = |candidate: &str| used.iter().any(|used| used == candidate) || also_taken.contains(candidate);
        next_free_name(name, taken, PROFILE_SKILL_NAME_MAX, is_valid_skill_name)
    }

    /// The first free `name-<n>` among the commands directory's files.
    async fn next_free_command_name(&self, name: &str, also_taken: &IndexSet<String>) -> Result<String> {
        let used = fs::readdir(&self.commands_dir()).await.unwrap_or_default();
        let is_used = |candidate: &str| used.iter().any(|file| file.strip_suffix(".md").unwrap_or(file) == candidate);
        next_free_name(name, |candidate| is_used(candidate) || also_taken.contains(candidate), PROFILE_SKILL_NAME_MAX, is_valid_skill_name)
    }

    async fn import_skill(&self, name: String, dir: &str, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        assert_skill_name(&name)?;
        assert_safe_segment(&name)?;
        let mut notes = Vec::new();
        let taken = path_kind(&self.skill_dir(&name)).await?.is_some();
        let name = if taken { self.claim_skill_name(name, on_conflict, &mut notes).await? } else { name };
        let target = self.skill_dir(&name);
        copy_tree(dir, &target, CopyTreeOptions { refuse_symlinks: true }).await?;
        let MarkdownDocument { frontmatter, body, .. } = read_document(&join(&[&target, "SKILL.md"])).await?;
        if frontmatter.get("name").and_then(|name| name.as_str()) != Some(name.as_str()) {
            let draft = MarkdownItemDraft { name: name.clone(), frontmatter: Frontmatter::new(), body };
            write_skill(&self.skills_dir(), draft, &self.markdown_options(true)).await?;
        }
        self.invalidate();
        Ok(mutated(ProfileItemKind::Skill, &name, notes))
    }
}

/// The edit that puts `to` in the off list at `path` for `from`, or beside it (`keep_from`); `None` when `from` is not in it.
fn rename_in_list(doc: &TomlTable, path: &[&str], from: &str, to: &str, keep_from: bool) -> Result<Option<TomlEdit>> {
    if !strings_in(get_toml_path(doc, path)).contains(&from) {
        return Ok(None);
    }
    list_edit(doc, path, &[to], Some(&|entry| !keep_from && entry == from), true)
}

#[async_trait(?Send)]
impl ProfileAdapter for GrokProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AgentProfileAgentId::Grok
    }

    async fn snapshot(&self) -> Result<AdapterSnapshot> {
        let model = self.load().await?;
        let text = read_text_if_exists(&self.agents_path()).await.ok().flatten();
        let instructions = self.instructions_info(text.as_deref()).await;
        let items = model.entries.into_iter().map(|entry| entry.item).collect();
        Ok(AdapterSnapshot { instructions, items, file_errors: model.file_errors })
    }

    async fn read_item(&self, id: &str) -> Result<ProfileItemDetail> {
        let model = self.load().await?;
        let Entry { item, r#ref } = model.find(id, None)?;
        let item = item.clone();
        Ok(match r#ref {
            Ref::McpOwn { name, table } => ProfileItemDetail::Mcp { item, mcp: mcp_view(name, &own_definition(table)) },
            Ref::McpInherited(server) => {
                let reported = || server.transport.iter().map(|transport| ("type".to_owned(), transport.as_str().into())).collect();
                let def = self.inherited_mcp_definition(server).await.unwrap_or_else(reported);
                ProfileItemDetail::Mcp { item, mcp: mcp_view(&server.name, &def) }
            }
            Ref::Skill(skill) => {
                let document = read_document_view(&skill.file).await?;
                ProfileItemDetail::Skill { item, document, files: Some(read_skill_files(&skill.dir).await?) }
            }
            Ref::Command(command) => ProfileItemDetail::Command { item, document: read_document_view(&command.file).await?, files: None },
            Ref::HookFile(location) | Ref::HookStash(location) | Ref::HookToml(location) => {
                let HookLocation { event, matcher, handler, .. } = location;
                let hook = HookView {
                    event: event.clone(),
                    matcher: matcher.clone(),
                    command: text_of(handler, "command").or_else(|| text_of(handler, "url")).unwrap_or_default(),
                    timeout_sec: handler.get("timeout").and_then(json::num),
                };
                ProfileItemDetail::Hook { item, hook }
            }
            Ref::Plugin(plugin) => {
                let provides = plugin.provides.as_ref().map(|provides| {
                    let counts = [
                        (PluginProvidesKind::Skills, provides.skills),
                        (PluginProvidesKind::Agents, provides.agents),
                        (PluginProvidesKind::McpServers, provides.mcp_servers),
                        (PluginProvidesKind::Hooks, Some(i64::from(provides.hooks))),
                    ];
                    counts.into_iter().filter_map(|(kind, count)| Some((kind, count?))).collect()
                });
                let plugin = PluginView {
                    id: item.id.clone(),
                    name: plugin.name.clone(),
                    marketplace: plugin.marketplace.clone(),
                    version: plugin.version.clone(),
                    description: plugin.description.clone(),
                    provides,
                };
                ProfileItemDetail::Plugin { item, plugin }
            }
            Ref::Marketplace { name, source, .. } => {
                let marketplace = MarketplaceView { name: name.clone(), source: source.clone(), plugin_count: None };
                ProfileItemDetail::Marketplace { item, marketplace }
            }
        })
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        match draft {
            ProfileItemDraft::Mcp { mcp } => self.create_mcp(&mcp, on_conflict).await,
            ProfileItemDraft::Skill { document } => self.create_skill(document, on_conflict).await,
            ProfileItemDraft::Command { document } => self.create_command(document.into(), on_conflict).await,
            ProfileItemDraft::Hook { hook } => self.create_hook(&hook, on_conflict).await,
            ProfileItemDraft::Plugin { plugin } => self.install_plugin(&plugin, on_conflict).await,
            ProfileItemDraft::Marketplace { marketplace } => self.add_marketplace(&marketplace, on_conflict).await,
        }
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> Result<AdapterMutationResult> {
        let model = self.load().await?;
        let Entry { item, r#ref } = model.find(id, Some(revision))?;
        if item.locked {
            return Err(profile_errors::locked(&item.name).into());
        }
        if draft.kind() != item.kind {
            return Err(profile_errors::invalid(format!("The draft is not a {}.", item.kind)).into());
        }
        if !item.editable {
            return Err(profile_errors::not_editable(&item.name).into());
        }
        match (r#ref, draft) {
            (Ref::McpOwn { name, table }, ProfileItemDraft::Mcp { mcp }) => self.update_mcp(&model, name, table, &mcp).await,
            (Ref::Skill(skill), ProfileItemDraft::Skill { document }) if skill.scope == MarkdownScope::User => {
                self.update_skill(skill, document).await
            }
            (Ref::Command(command), ProfileItemDraft::Command { document }) if command.scope == MarkdownScope::User => {
                self.update_command(&model, command, document).await
            }
            (Ref::HookFile(location), ProfileItemDraft::Hook { hook }) => self.update_hook(&model, location, false, &hook).await,
            (Ref::HookStash(location), ProfileItemDraft::Hook { hook }) => self.update_hook(&model, location, true, &hook).await,
            _ => Err(profile_errors::not_editable(&item.name).into()),
        }
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> Result<AdapterMutationResult> {
        let model = self.load().await?;
        let Entry { item, r#ref } = model.find(id, Some(revision))?;
        if item.locked {
            return Err(profile_errors::locked(&item.name).into());
        }
        if !item.toggleable {
            return Err(profile_errors::not_toggleable(&item.name).into());
        }
        if item.enabled == enabled {
            return Ok(changed(id, Vec::new()));
        }
        let doc = &model.config.doc;
        match r#ref {
            Ref::McpOwn { name, .. } | Ref::McpInherited(InheritedMcp { name, .. }) => {
                let list = off_list_edit(doc, &["disabled_mcp_servers"], name, enabled)?;
                // As `grok mcp disable|enable` does: an own entry also gets `enabled`.
                let is_flagged_off =
                    |table: &TomlTable| !enabled || table.get("enabled").and_then(TomlValue::as_bool) == Some(false);
                let is_own = matches!(r#ref, Ref::McpOwn { table, .. } if is_flagged_off(table));
                let flag = is_own.then(|| TomlEdit::set(&["mcp_servers", name, "enabled"], enabled));
                self.write_config(&model.config, [list, flag]).await?;
            }
            Ref::Skill(SkillRef { name, .. }) | Ref::Command(CommandRef { name, .. }) => {
                self.write_config(&model.config, [off_list_edit(doc, &["skills", "disabled"], name, enabled)?]).await?;
            }
            Ref::Plugin(PluginRef { name, .. }) => {
                let is_plugin = |entry: &str| names_plugin(entry, name);
                let edit = |list: &str, listed: bool| {
                    let path = ["plugins", list];
                    if listed { list_edit(doc, &path, &[name], None, false) } else { list_edit(doc, &path, &[], Some(&is_plugin), false) }
                };
                self.write_config(&model.config, [edit("enabled", enabled)?, edit("disabled", !enabled)?]).await?;
            }
            Ref::HookFile(location) => self.stash_hook(&model, item, location).await?,
            Ref::HookStash(location) => self.restore_hook(&model, id, location).await?,
            Ref::HookToml(_) | Ref::Marketplace { .. } => return Err(profile_errors::not_toggleable(&item.name).into()),
        }
        Ok(changed(id, Vec::new()))
    }

    async fn remove(&self, id: &str, revision: &str) -> Result<AdapterMutationResult> {
        let model = self.load().await?;
        let Entry { item, r#ref } = model.find(id, Some(revision))?;
        if item.locked {
            return Err(profile_errors::locked(&item.name).into());
        }
        let refusal = || profile_errors::not_deletable(&item.name).into();
        if !item.deletable {
            return Err(refusal());
        }
        let doc = &model.config.doc;
        let mut notes = Vec::new();
        match r#ref {
            Ref::McpOwn { name, table } => {
                let keeps_off = self.keeps_mcp_name_off(&model, name, table).await;
                let list = off_list_edit(doc, &["disabled_mcp_servers"], name, !keeps_off)?;
                let edits = [Some(TomlEdit::delete(&["mcp_servers", name])), list];
                self.write_config(&model.config, edits).await?;
            }
            Ref::Skill(SkillRef { scope, name, dir: path, .. }) | Ref::Command(CommandRef { scope, name, file: path }) => {
                if *scope != MarkdownScope::User {
                    return Err(refusal());
                }
                remove_profile_path(path, &self.write_options()).await?;
                self.invalidate();
                // Its entry in the off list also keeps the others of its name off.
                if !model.is_name_shared(name, id) {
                    // As for a rename: the off list as it is on disk, not as it was before the inspect.
                    let fresh = self.read_config().await;
                    self.write_config(&fresh, [off_list_edit(&fresh.doc, &["skills", "disabled"], name, true)?]).await?;
                }
            }
            Ref::HookFile(location) => {
                let next = model.hook_data(&location.file).and_then(|data| remove_handler(data, location));
                self.write_hook_file(&model, &location.file, &next.ok_or_else(profile_errors::conflict)?).await?;
            }
            Ref::HookStash(_) => {
                self.stash.remove(AGENT, ProfileItemKind::Hook, id).await?;
            }
            Ref::Plugin(PluginRef { name, r#where: PluginWhere::Installed, .. }) => {
                // Never `--confirm`: it makes Grok also uninstall every plugin installed from the same source. Without it Grok refuses that
                // case.
                notes = self.grok_rewriting_config(&model, &["plugin", "uninstall", name], timeouts::UNINSTALL).await?.1;
            }
            Ref::Plugin(PluginRef { r#where: PluginWhere::PluginsDir, path: Some(path), .. }) => {
                remove_profile_path(path, &self.write_options()).await?;
                self.invalidate();
            }
            Ref::Marketplace { name, in_config: true, .. } => {
                let args = ["plugin", "marketplace", "remove", name];
                let (output, cli_notes) = self.grok_rewriting_config(&model, &args, timeouts::MARKETPLACE_REMOVE).await?;
                let uninstalled = rt::re!(r"uninstalled (\d+) plugin", "i").exec(&output.stdout).map(|found| found.str(1));
                notes.push(match uninstalled.filter(|count| *count != "0") {
                    Some(count) => format!("Grok also uninstalled the {count} plugin(s) that came from it."),
                    None => "Removing a marketplace also uninstalls the plugins that came from it.".to_owned(),
                });
                notes.extend(cli_notes);
            }
            Ref::McpInherited(_) | Ref::HookToml(_) | Ref::Plugin(_) | Ref::Marketplace { .. } => return Err(refusal()),
        }
        Ok(changed(id, notes))
    }

    async fn read_instructions(&self) -> Result<ProfileInstructionsResponse> {
        let text = self.read_agents().await?;
        let info = self.instructions_info(text.as_deref()).await;
        Ok(ProfileInstructionsResponse { text: text.unwrap_or_default(), info })
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> Result<AdapterMutationResult> {
        self.read_agents_at(revision).await?;
        write_profile_file(&self.agents_path(), text, &self.write_options()).await?;
        Ok(AdapterMutationResult::default())
    }

    fn migrate_legacy_instructions<'a>(&'a self, revision: &'a str) -> Option<AdapterFuture<'a, AdapterMutationResult>> {
        Some(Box::pin(async move {
            let current = self.read_agents_at(revision).await?;
            let legacy_path = self.legacy_path();
            let legacy = read_text_if_exists(&legacy_path).await.map_err(|error| profile_errors::unreadable(&legacy_path, error.message()))?;
            let legacy = legacy.ok_or_else(|| profile_errors::invalid("There is no GROK.md to move."))?;
            let merged = match current.filter(|current| !str16::trim(current).is_empty()) {
                Some(current) => {
                    let end = if current.ends_with('\n') { "" } else { "\n" };
                    format!("{current}{end}\n<!-- moved from GROK.md -->\n{legacy}")
                }
                None => legacy,
            };
            write_profile_file(&self.agents_path(), merged, &self.write_options()).await?;
            remove_profile_path(&legacy_path, &self.write_options()).await?;
            let note = "GROK.md's text is now at the end of AGENTS.md, and GROK.md is gone (a backup of both is kept).";
            Ok(AdapterMutationResult { item_ids: Vec::new(), notes: vec![note.to_owned()] })
        }))
    }

    fn list_marketplace_plugins<'a>(&'a self, marketplace: &'a str) -> Option<AdapterFuture<'a, Vec<MarketplacePluginEntry>>> {
        Some(Box::pin(async move {
            let output = self.grok(&["plugin", "list", "--json", "--available"], timeouts::LIST).await?;
            let parsed =
                json::parse(&output.stdout).map_err(|_| profile_errors::cli_failed("grok plugin list", "it did not print JSON."))?;
            let mut by_name: IndexMap<String, MarketplacePluginEntry> = IndexMap::new();
            for raw in parsed.as_array().into_iter().flatten().filter_map(Value::as_object) {
                let text = |field: &str| text_of(raw, field);
                let Some(name) = text("name").filter(|_| text("marketplace").as_deref() == Some(marketplace)) else { continue };
                let previous = by_name.get(&name);
                let entry = MarketplacePluginEntry {
                    description: text("description").or_else(|| previous?.description.clone()),
                    version: text("version"),
                    installed: text("status").as_deref() == Some("installed") || previous.is_some_and(|previous| previous.installed),
                    name: name.clone(),
                };
                by_name.insert(name, entry);
            }
            let mut entries: Vec<_> = by_name.into_values().collect();
            rt::sort::sort_by(&mut entries, |a, b| rt::intl::locale_compare(&a.name, &b.name));
            Ok(entries)
        }))
    }

    /// Where a marketplace plugin's files are before it is installed. A local (`path`) marketplace's catalogue (Claude's format:
    /// `.claude-plugin/` or `.grok-plugin/marketplace.json`) is read in place; a git or GitHub one is a remote source whose clone's catalogue
    /// names the plugin (`fetch.catalog_plugin`): Grok's own marketplace checkouts are not read.
    fn plugin_source<'a>(&'a self, marketplace: &'a str, plugin: &'a str) -> Option<AdapterFuture<'a, PluginSourceLocation>> {
        Some(Box::pin(async move {
            let model = self.load().await?;
            let source = model.entries.iter().find_map(|entry| match &entry.r#ref {
                Ref::Marketplace { name, source, .. } if name == marketplace => Some(source),
                _ => None,
            });
            let (url, ref_) = match source {
                None => return Err(profile_errors::not_found(&item_id(ProfileItemKind::Marketplace, marketplace)).into()),
                Some(MarketplaceSource::Path { path }) => {
                    let found =
                        catalog_plugin_source(path, plugin).await.map_err(|error| profile_errors::unreadable(path, error.message()))?;
                    return Ok(PluginSourceLocation {
                        marketplace_dir: Some(path.clone()),
                        version: found.version,
                        entry: found.entry,
                        source: found.source,
                    });
                }
                Some(MarketplaceSource::Github { repo, ref_ }) => (format!("https://github.com/{repo}.git"), ref_),
                Some(MarketplaceSource::Git { url, ref_ }) => (url.clone(), ref_),
            };
            let description = format!("marketplace {url}");
            let fetch = PluginFetchSource { url, ref_: ref_.clone(), path: None, catalog_plugin: Some(plugin.to_owned()) };
            let source = PluginSource::Remote { description, fetch: Some(fetch) };
            Ok(PluginSourceLocation { marketplace_dir: None, version: None, entry: None, source })
        }))
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(async move {
            let mut claimed = keep_both_taken_sets(also_taken);
            let mut on_disk = None;
            let mut out = Vec::new();
            for KeepBothRequest { kind, name } in requests {
                let is_claimed = claimed.get(*kind).contains(name);
                let written = match kind {
                    ProfileCopyableKind::Mcp => {
                        assert_mcp_server_name(name)?;
                        if on_disk.is_none() {
                            let model = self.load().await?;
                            model.config.require_readable()?;
                            on_disk = Some(taken_mcp_names(&model));
                        }
                        let known = on_disk.get_or_insert_default();
                        let taken = |candidate: &str| known.contains(candidate) || claimed.mcp.contains(candidate);
                        if taken(name) { next_free_name(name, taken, PROFILE_MCP_NAME_MAX, is_valid_mcp_server_name)? } else { name.clone() }
                    }
                    ProfileCopyableKind::Skill => {
                        assert_skill_name(name)?;
                        if is_claimed || path_kind(&self.skill_dir(name)).await?.is_some() {
                            self.next_free_skill_name(name, &claimed.skill).await?
                        } else {
                            name.clone()
                        }
                    }
                    ProfileCopyableKind::Command => {
                        assert_flat_command(name)?;
                        if is_claimed || self.is_command_name_taken(name).await? {
                            self.next_free_command_name(name, &claimed.command).await?
                        } else {
                            name.clone()
                        }
                    }
                };
                claimed.get_mut(*kind).insert(written.clone());
                out.push(written);
            }
            Ok(out)
        }))
    }

    async fn export_item(&self, id: &str) -> Result<PortableItem> {
        let model = self.load().await?;
        let Entry { item, r#ref } = model.find(id, None)?;
        match r#ref {
            Ref::McpOwn { name, table } => Ok(PortableItem::Mcp { server: portable_mcp(name, &own_definition(table)) }),
            Ref::McpInherited(server) => match self.inherited_mcp_definition(server).await {
                Some(def) => Ok(PortableItem::Mcp { server: portable_mcp(&server.name, &def) }),
                None => {
                    Err(profile_errors::invalid(format!("\"{}\" cannot be copied: its definition could not be read.", item.name)).into())
                }
            },
            Ref::Skill(skill) => {
                let dir = join(&[&agent_profile_imports_dir(&self.ctx.appdir), &format!("export-grok-{}", rt::crypto::random_uuid())]);
                copy_tree(&skill.dir, &dir, CopyTreeOptions { refuse_symlinks: false }).await?;
                let name = if is_valid_skill_name(&skill.name) { &skill.name } else { &skill.dir_name };
                Ok(PortableItem::Skill { name: name.clone(), dir })
            }
            Ref::Command(command) => {
                let MarkdownDocument { frontmatter, body, .. } = read_document(&command.file).await?;
                Ok(PortableItem::Command { name: command.name.clone(), frontmatter, body })
            }
            _ => Err(profile_errors::invalid(format!("\"{}\" cannot be copied to another agent.", item.name)).into()),
        }
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> Result<AdapterMutationResult> {
        match item {
            PortableItem::Mcp { server } => {
                let entries = |values: IndexMap<String, String>| -> Vec<SecretEntryDraft> {
                    values.into_iter().map(|(key, value)| SecretEntryDraft::Value { key, value }).collect()
                };
                let PortableMcpServer { name, transport, command, args, cwd, env, url, headers, advanced } = server;
                let draft = McpServerDraft {
                    name,
                    transport,
                    command,
                    args,
                    cwd,
                    url,
                    env: env.map(entries),
                    headers: headers.filter(|_| transport != McpTransport::Stdio).map(entries),
                    advanced: advanced_of(advanced.as_ref()),
                    run_in_box: None,
                };
                self.create_mcp(&draft, on_conflict).await
            }
            PortableItem::Command { mut name, frontmatter, body } => {
                let mut notes = Vec::new();
                if name.contains('/') {
                    name = name.replace('/', "-");
                    notes.push(format!("Grok commands have no folders: added as \"{name}\"."));
                }
                let result = self.create_command(MarkdownItemDraft { name, frontmatter, body }, on_conflict).await?;
                notes.extend(result.notes);
                Ok(AdapterMutationResult { item_ids: result.item_ids, notes })
            }
            PortableItem::Skill { name, dir } => self.import_skill(name, &dir, on_conflict).await,
        }
    }

    fn watch_paths(&self) -> Vec<String> {
        let homes = &self.ctx.homes;
        vec![
            self.config_path(),
            self.agents_path(),
            self.legacy_path(),
            self.skills_dir(),
            self.commands_dir(),
            self.hooks_dir(),
            self.home_path("plugins"),
            self.home_path("installed-plugins"),
            self.home_path("settings.json"),
            homes.claude_json.clone(),
            join(&[&homes.claude_dir, "skills"]),
            join(&[&homes.claude_dir, "commands"]),
            homes.agents_skills_dir.clone(),
            self.agents_commands_dir(),
            join(&[&self.stash.dir, AGENT]),
        ]
    }
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
