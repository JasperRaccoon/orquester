//! Port of apps/daemon/src/agent-profile/adapters/opencode/index.ts
//!
//! OpenCode 1.18's global profile: everything under `~/.config/opencode` plus the skills it inherits from `~/.claude/skills` and
//! `~/.agents/skills`.
//!
//! | Kind | Where | Off |
//! |---|---|---|
//! | instructions | `AGENTS.md` | - |
//! | mcp | `mcp.<name>` in the config | `enabled: false` |
//! | skill | `{skills,skill}/<name>/SKILL.md` (+ inherited) | `permission.skill.<name> = "deny"` |
//! | command | `{commands,command}/**/*.md`, `command.<name>` in the config | stash |
//! | plugin | `plugin[]` in the config, `{plugin,plugins}/*.{js,ts}` | stash |
//!
//! Config edits go through `jsonc.rs` into the file OpenCode itself writes (`config.rs`), comments kept. `plugin/orquester-status.js` is
//! Orquester's own and locked. `opencode serve` caches its config for good, so every mutation notes that servers restart when idle (the service
//! asks the agent host to recycle them).
pub mod config;
pub mod jsonc;
pub mod mcp;
pub mod scan;
pub mod validate;

use async_trait::async_trait;
use config::{CONFIG_FILE_NAMES, ConfigFile, ConfigState, agents_overriding_skill, merged_with_target, permission_config, read_config_state, skill_allowed};
use indexmap::{IndexMap, IndexSet};
use jsonc::{
    BOM, JSONPath, JsonObject, Segment, assert_jsonc_object, has_key, insert_jsonc_array_item, insert_jsonc_member, jsonc_value_text,
    parse_jsonc_object, replace_jsonc_object, set_jsonc,
};
use mcp::{mcp_entry_from_draft, mcp_entry_from_portable, mcp_entry_type, mcp_meta, mcp_portable, mcp_view};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterFuture, AdapterMutationResult, AdapterSnapshot, KeepBothRequest, KeepBothTaken, PortableItem, ProfileAdapter, ProfileAdapterContext,
};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{
    CopyTreeOptions, Frontmatter, FrontmatterYaml, FrontmatterYamlOptions, MarkdownItemDraft, MarkdownWriteOptions, ProfileBackups, ProfileStash,
    ProfileWriteOptions, SKILL_FILE, SecretDigester, StashEntry, StashOriginal, assert_command_name, assert_mcp_server_name, assert_skill_name,
    content_hash, copy_tree, frontmatter_from_json, frontmatter_to_json, is_valid_command_name, is_valid_mcp_server_name, is_valid_skill_name,
    item_id, keep_both_taken_sets, merge_frontmatter, parse_markdown_document, path_kind, read_skill_files, read_text_if_exists,
    remove_profile_path, serialize_markdown_document, write_command, write_profile_file, write_profile_file_verified, write_skill,
};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarkdownDocumentDraft, MarkdownDocumentView, McpServerDraft, PluginInstallDraft, PluginView,
    ProfileConflictPolicy, ProfileCopyableKind, ProfileInstructionsInfo, ProfileInstructionsResponse, ProfileItem, ProfileItemDetail,
    ProfileItemDraft, ProfileItemKind, ProfileItemSource, ProfileItemSourceType, ProfileItemWarning, ProfileItemWarningAction,
};
use orq_config_3::config_pkg::agent_profile_imports_dir;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Map, Value};
use rt::{date, path, str16};
use scan::{FoundCommand, FoundSkill, OPENCODE_YAML, find_commands, find_plugin_files, find_skills, parse_open_code_document};
use serde_json::json;
use std::rc::Rc;
use validate::{
    check_command_draft_frontmatter, check_command_frontmatter, check_plugin_spec, is_path_spec, plugin_package_key, plugin_spec_version,
};

const AGENT: AgentProfileAgentId = AgentProfileAgentId::Opencode;
const LABEL: &str = "OpenCode";

/// Told after every mutation that changes what OpenCode loads.
const OPENCODE_RECYCLE_NOTE: &str = "OpenCode servers restart when idle to pick this up.";

/// Orquester's own status plugin (`agent-hooks` rewrites it): listed, never touched.
const ORQUESTER_PLUGIN_REL: &str = "plugin/orquester-status.js";

/// Warns that other folders hold a skill of the same name.
const SKILL_DUPLICATE: &str = "opencode-skill-duplicate";

/// Ends the item id of a turned-off copy whose live twin has the plain id; no name ends like this.
const STASHED_TWIN_SUFFIX: &str = "//off";

const SKILL_DESCRIPTION_MAX: usize = 1024;

fn user_source() -> ProfileItemSource {
    ProfileItemSource { r#type: ProfileItemSourceType::User, label: "User".to_owned(), ..Default::default() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SkillOrigin {
    Own,
    Claude,
    Agents,
}
impl SkillOrigin {
    fn source(self) -> ProfileItemSource {
        let (label, owner_agent) = match self {
            Self::Own => return user_source(),
            Self::Claude => ("From Claude", Some(AgentProfileAgentId::Claude)),
            Self::Agents => ("Shared · ~/.agents", None),
        };
        ProfileItemSource { r#type: ProfileItemSourceType::Inherited, label: label.to_owned(), owner_agent, ..Default::default() }
    }
}

struct Entry {
    item: ProfileItem,
    data: EntryData,
}

/// An item's kind and where it lives; a stashed one is a command or a plugin (`item.kind` says which).
enum EntryData {
    Mcp(McpEntry),
    Skill(FoundSkill),
    CommandFile(CommandFile),
    CommandConfig(CommandConfig),
    PluginConfig(PluginConfig),
    PluginFile { file: String },
    Stash(StashEntry),
}
struct McpEntry {
    name: String,
    effective: JsonObject,
    target_entry: Option<JsonObject>,
}
struct CommandFile {
    command: FoundCommand,
    root: String,
}
struct CommandConfig {
    name: String,
    entry: JsonObject,
    target_entry: Option<JsonObject>,
}
struct PluginConfig {
    spec: String,
    raw: Value,
    index: usize,
}

type Entries = IndexMap<String, Entry>;

fn add(entries: &mut Entries, item: ProfileItem, data: EntryData) {
    entries.insert(item.id.clone(), Entry { item, data });
}

struct Model {
    config: ConfigState,
    entries: Entries,
    /// Where the effective `plugin` list comes from: the target (or nowhere), or another file.
    plugin_list_in_target: bool,
}
impl Model {
    fn has(&self, kind: ProfileItemKind, name: &str) -> bool {
        self.entries.contains_key(&item_id(kind, name))
    }

    /// Whether a command file's frontmatter `name` is `name`: that file owns it in OpenCode. The command file `except` is not looked at.
    fn named_by_frontmatter(&self, name: &str, except: Option<&str>) -> bool {
        let owns = |entry: &Entry| match &entry.data {
            EntryData::CommandFile(CommandFile { command, .. }) => {
                command.invoked_as.as_deref() == Some(name) && except != Some(command.file.as_str())
            }
            _ => false,
        };
        self.entries.values().any(owns)
    }

    /// Refuses a rename onto a command that exists, or onto the frontmatter `name` of another file (than `renaming`).
    fn refuse_taken_command(&self, name: &str, renaming: Option<&str>) -> rt::Result<()> {
        if self.has(ProfileItemKind::Command, name) || self.named_by_frontmatter(name, renaming) {
            return Err(profile_errors::exists(name).into());
        }
        Ok(())
    }

    fn find(&self, id: &str) -> rt::Result<&Entry> {
        self.entries.get(id).ok_or_else(|| profile_errors::not_found(id).into())
    }

    fn checked(&self, id: &str, revision: &str) -> rt::Result<&Entry> {
        let entry = self.find(id)?;
        if entry.item.revision != revision {
            return Err(profile_errors::conflict().into());
        }
        if entry.item.locked {
            return Err(profile_errors::locked(&entry.item.name).into());
        }
        Ok(entry)
    }

    /// `name`, or the first free `name-<n>` (`create_mcp`'s keep-both).
    fn mcp_keep_both_name(&self, name: &str, also_taken: &IndexSet<String>) -> rt::Result<String> {
        let taken = |candidate: &str| self.has(ProfileItemKind::Mcp, candidate) || also_taken.contains(candidate);
        if taken(name) { keep_both_name(name, taken, is_valid_mcp_server_name) } else { Ok(name.to_owned()) }
    }
}

fn warning(code: &str, message: impl Into<String>) -> ProfileItemWarning {
    ProfileItemWarning { code: code.to_owned(), message: message.into(), action: None }
}
/// A warning whose fix is opening the file.
fn open_file_warning(code: &str, message: impl Into<String>) -> ProfileItemWarning {
    ProfileItemWarning { action: Some(ProfileItemWarningAction::OpenFile), ..warning(code, message) }
}

fn mutation(item_id: String) -> AdapterMutationResult {
    mutation_with(item_id, Vec::new())
}
fn mutation_with(item_id: String, mut notes: Vec<String>) -> AdapterMutationResult {
    notes.push(OPENCODE_RECYCLE_NOTE.to_owned());
    AdapterMutationResult { item_ids: vec![item_id], notes }
}
/// `{ itemIds: [id], notes: [] }`: nothing OpenCode loads changed.
fn quiet(id: &str) -> AdapterMutationResult {
    AdapterMutationResult { item_ids: vec![id.to_owned()], notes: Vec::new() }
}

fn line_count(text: &str) -> i64 {
    let breaks = text.matches('\n').count() as i64;
    if text.is_empty() || text.ends_with('\n') { breaks } else { breaks + 1 }
}

fn spec_of(raw: &Value) -> Option<&str> {
    raw.as_str().or_else(|| raw.as_array()?.first()?.as_str())
}

/// The package key of a `plugin[]` entry.
fn package_key_of(raw: &Value) -> Option<&str> {
    spec_of(raw).map(plugin_package_key)
}

/// `value[key]` when it is an object.
fn object_at<'a>(value: Option<&'a JsonObject>, key: &str) -> Option<&'a JsonObject> {
    json::record(value?.get(key))
}
fn array_at<'a>(value: Option<&'a JsonObject>, key: &str) -> Option<&'a Vec<Value>> {
    value?.get(key)?.as_array()
}

/// The path of `section.<key>`.
fn at(section: &str, key: impl Into<Segment>) -> JSONPath {
    vec![section.into(), key.into()]
}
fn skill_rule_path(name: &str) -> JSONPath {
    vec!["permission".into(), "skill".into(), name.into()]
}

fn text_at<'a>(value: &'a JsonObject, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str()
}

/// A config command as a document: its `template` is the body.
fn config_command_document(entry: Option<&JsonObject>) -> (Frontmatter, String) {
    let mut frontmatter = entry.cloned().unwrap_or_default();
    let template = frontmatter.shift_remove("template");
    let body = template.as_ref().and_then(Value::as_str).unwrap_or_default().to_owned();
    (frontmatter_from_json(&frontmatter), body)
}

/// The file's own `<key>` object.
fn section<'a>(file: &'a ConfigFile, key: &str) -> Option<&'a JsonObject> {
    object_at(file.value.as_ref(), key)
}

fn file_names<'a>(files: impl IntoIterator<Item = &'a &'a ConfigFile>) -> Vec<&'static str> {
    files.into_iter().map(|file| file.name.as_str()).collect()
}

/// `base-2`, `base-3`, …: the first free name `valid` accepts.
fn keep_both_name(base: &str, taken: impl Fn(&str) -> bool, valid: impl Fn(&str) -> bool) -> rt::Result<String> {
    let mut candidates = (2..1000).map(|n| format!("{base}-{n}"));
    candidates.find(|candidate| valid(candidate) && !taken(candidate)).ok_or_else(|| profile_errors::exists(base).into())
}

/// Refuses any config write while a config file does not parse (what OpenCode loads is unknown).
fn require_config(config: &ConfigState) -> rt::Result<()> {
    match config.files.iter().find(|file| file.value.is_none()) {
        Some(broken) => Err(profile_errors::unreadable(&broken.path, broken.error.as_deref().unwrap_or("it does not parse")).into()),
        None => Ok(()),
    }
}

fn check_skill_description(frontmatter: &Frontmatter) -> rt::Result<()> {
    let description = frontmatter.get("description").and_then(|description| description.as_str()).unwrap_or_default();
    if str16::trim(description).is_empty() {
        return Err(profile_errors::invalid_item("OpenCode needs a description for every skill.").into());
    }
    if str16::len(description) > SKILL_DESCRIPTION_MAX {
        let message = format!("A skill's description can be at most {SKILL_DESCRIPTION_MAX} characters.");
        return Err(profile_errors::invalid_item(message).into());
    }
    Ok(())
}

fn skill_notes(merged: &JsonObject, name: &str) -> Vec<String> {
    if skill_allowed(merged, name) {
        return Vec::new();
    }
    vec![format!("\"{name}\" is turned off by a permission rule; turn it on here to use it.")]
}

fn load_mcp(config: &ConfigState, secrets: &SecretDigester, entries: &mut Entries) {
    let target_mcp = object_at(config.target_value.as_ref(), "mcp");
    for (name, effective) in object_at(Some(&config.merged), "mcp").into_iter().flatten() {
        let Value::Object(effective) = effective else { continue };
        let files: Vec<_> = config.files.iter().filter(|file| section(file, "mcp").is_some_and(|mcp| has_key(mcp, name))).collect();
        let defines = |file: &ConfigFile| object_at(section(file, "mcp"), name).and_then(mcp_entry_type).is_some();
        let defined_in = files.iter().rfind(|file| defines(file)).or(files.last());
        let elsewhere: Vec<_> = files.iter().copied().filter(|file| file.path != config.target_path).collect();
        let definition = mcp_entry_type(effective).is_some();
        let enabled = effective.get("enabled") != Some(&Value::Bool(false));
        let mut warnings = Vec::new();
        if !definition {
            warnings.push(warning(
                "opencode-mcp-override-only",
                "Only an on/off override is set here: the server itself is not defined in the global config.",
            ));
        }
        if !elsewhere.is_empty() {
            let message = format!("Also set in {}; edit it there.", file_names(&elsewhere).join(", "));
            warnings.push(open_file_warning("opencode-defined-in-other-file", message));
        }
        let only_in_target = elsewhere.is_empty();
        let masked = secrets.deep_masked(&Value::Object(effective.clone()));
        let item = ProfileItem {
            id: item_id(ProfileItemKind::Mcp, name),
            kind: ProfileItemKind::Mcp,
            name: name.clone(),
            enabled,
            toggleable: !config.broken,
            editable: !config.broken && definition && only_in_target,
            deletable: !config.broken && only_in_target,
            source: user_source(),
            path: Some(defined_in.map_or(&config.target_path, |file| &file.path).clone()),
            revision: content_hash(json!({ "effective": masked, "enabled": enabled, "files": file_names(&files) })),
            warnings,
            meta: Some(mcp_meta(effective)),
            ..Default::default()
        };
        let target_entry = object_at(target_mcp, name).cloned();
        add(entries, item, EntryData::Mcp(McpEntry { name: name.clone(), effective: effective.clone(), target_entry }));
    }
}

fn skill_entry(config: &ConfigState, skill: &FoundSkill, origin: SkillOrigin) -> ProfileItem {
    let mut warnings = Vec::new();
    let description = skill.frontmatter.get("description").filter(|description| !description.is_undefined());
    if let Some(error) = &skill.error {
        warnings.push(open_file_warning("opencode-skill-unreadable", format!("OpenCode skips it: {error}")));
    } else if !skill.named {
        warnings.push(open_file_warning("opencode-skill-no-name", "OpenCode skips it: its SKILL.md has no name."));
    } else if description.is_some_and(|description| description.as_str().is_none()) {
        warnings.push(open_file_warning(
            "opencode-skill-invalid",
            "OpenCode skips it: its description is not read as text (YAML 1.1 takes it for a date or a number); quote it.",
        ));
    } else if skill.description.is_none() {
        warnings.push(warning("opencode-skill-no-description", "No description: OpenCode does not offer it to the model."));
    }
    let folder = skill.rel.rsplit('/').next().unwrap_or_default();
    if skill.named && !skill.rel.is_empty() && folder != skill.name {
        let message = format!("Its folder is \"{folder}\" but its name is \"{}\".", skill.name);
        warnings.push(warning("opencode-skill-name-mismatch", message));
    }
    let plain_own = origin == SkillOrigin::Own && !skill.rel.is_empty() && !skill.rel.contains('/');
    let enabled = skill.named && skill_allowed(&config.merged, &skill.name);
    let overriding = if skill.named { agents_overriding_skill(&config.merged, &skill.name) } else { Vec::new() };
    if !overriding.is_empty() {
        let message = format!(
            "The {} agent's own permission rules turn it {} there, whatever this switch says.",
            overriding.join(", "),
            if enabled { "off" } else { "on" }
        );
        warnings.push(open_file_warning("opencode-skill-agent-override", message));
    }
    ProfileItem {
        id: item_id(ProfileItemKind::Skill, &skill.name),
        kind: ProfileItemKind::Skill,
        name: skill.name.clone(),
        description: skill.description.clone(),
        enabled,
        toggleable: skill.named && !skill.name.contains(['*', '?']) && !config.broken,
        editable: plain_own && skill.error.is_none() && folder == skill.name && is_valid_skill_name(&skill.name),
        deletable: plain_own,
        source: origin.source(),
        path: Some(skill.dir.clone()),
        revision: content_hash(json!({ "text": skill.text, "path": skill.skill_file, "enabled": enabled })),
        warnings,
        ..Default::default()
    }
}

fn command_file_item(command: &FoundCommand) -> ProfileItem {
    let mut warnings = Vec::new();
    if let Some(error) = &command.error {
        warnings.push(open_file_warning("opencode-command-unreadable", format!("OpenCode skips it: {error}")));
    } else if let Err(error) = check_command_frontmatter(&command.frontmatter) {
        let message = format!("OpenCode cannot load its config with this file: {}", error.message());
        warnings.push(open_file_warning("opencode-command-invalid", message));
    }
    if let Some(name) = &command.invoked_as {
        let message = format!("Its frontmatter names it \"{name}\": OpenCode runs it as /{name}.");
        warnings.push(open_file_warning("opencode-command-renamed", message));
    }
    ProfileItem {
        id: item_id(ProfileItemKind::Command, &command.name),
        kind: ProfileItemKind::Command,
        name: command.name.clone(),
        description: command.description.clone(),
        enabled: true,
        toggleable: true,
        editable: command.error.is_none() && is_valid_command_name(&command.name),
        deletable: true,
        source: user_source(),
        path: Some(command.file.clone()),
        revision: content_hash(json!({ "text": command.text, "path": command.file, "enabled": true })),
        warnings,
        ..Default::default()
    }
}

fn load_config_commands(config: &ConfigState, entries: &mut Entries) {
    let target_commands = object_at(config.target_value.as_ref(), "command");
    for (name, entry) in object_at(Some(&config.merged), "command").into_iter().flatten() {
        let Value::Object(entry) = entry else { continue };
        let id = item_id(ProfileItemKind::Command, name);
        if let Some(existing) = entries.get_mut(&id) {
            let message = format!("\"command.{name}\" in the config is also set; this file's settings win.");
            existing.item.warnings.push(warning("opencode-command-duplicate", message));
            continue;
        }
        let sets = |file: &ConfigFile| section(file, "command").is_some_and(|commands| has_key(commands, name));
        let elsewhere: Vec<_> = config.files.iter().filter(|file| file.path != config.target_path && sets(file)).collect();
        let mut warnings = Vec::new();
        if !elsewhere.is_empty() {
            let message = format!("Set in {}; edit it there.", file_names(&elsewhere).join(", "));
            warnings.push(open_file_warning("opencode-defined-in-other-file", message));
        }
        let changeable = !config.broken && elsewhere.is_empty();
        let item = ProfileItem {
            id,
            kind: ProfileItemKind::Command,
            name: name.clone(),
            description: text_at(entry, "description").map(str16::trim).filter(|text| !text.is_empty()).map(str::to_owned),
            enabled: true,
            toggleable: changeable,
            editable: changeable,
            deletable: changeable,
            source: user_source(),
            path: Some(elsewhere.last().map_or(&config.target_path, |file| &file.path).clone()),
            revision: content_hash(json!({ "entry": entry, "enabled": true })),
            warnings,
            meta: Some(IndexMap::from([("in".to_owned(), "config".to_owned())])),
            ..Default::default()
        };
        let target_entry = object_at(target_commands, name).cloned();
        add(entries, item, EntryData::CommandConfig(CommandConfig { name: name.clone(), entry: entry.clone(), target_entry }));
    }
}

fn add_stashed(kind: ProfileItemKind, stashed: &[StashEntry], entries: &mut Entries) {
    for entry in stashed.iter().filter(|entry| entry.kind == kind) {
        // Beside a live twin it is listed under an id of its own, so it can be deleted.
        let mut id = entry.id.clone();
        if let Some(live) = entries.get_mut(&id) {
            let message = "A turned-off copy is also kept aside; delete that copy before turning this one off.";
            live.item.warnings.push(warning("opencode-stashed-copy", message));
            id.push_str(STASHED_TWIN_SUFFIX);
        }
        let source = if matches!(entry.original, StashOriginal::Path { .. }) { "file" } else { "config" };
        let item = ProfileItem {
            id,
            kind,
            name: entry.name.clone(),
            description: entry.meta.as_ref().and_then(|meta| text_at(meta, "description")).map(str::to_owned),
            enabled: false,
            toggleable: true,
            editable: false,
            deletable: true,
            stashed: Some(true),
            source: user_source(),
            path: entry.payload_path.clone(),
            revision: content_hash(json!({ "stashed": json::to_value(&entry.original), "stashedAt": entry.stashed_at, "enabled": false })),
            meta: (kind == ProfileItemKind::Plugin).then(|| IndexMap::from([("source".to_owned(), source.to_owned())])),
            ..Default::default()
        };
        add(entries, item, EntryData::Stash(entry.clone()));
    }
}

/// Answers whether the effective `plugin` list is the target's own (or there is none).
fn load_config_plugins(config: &ConfigState, entries: &mut Entries) -> bool {
    let owner = config.files.iter().rfind(|file| file.value.as_ref().is_some_and(|value| value.contains_key("plugin")));
    let in_target = owner.is_none_or(|owner| owner.path == config.target_path);
    let editable = in_target && !config.broken;
    for (index, raw) in array_at(Some(&config.merged), "plugin").into_iter().flatten().enumerate() {
        let Some(spec) = spec_of(raw) else { continue };
        let id = item_id(ProfileItemKind::Plugin, spec);
        if let Some(existing) = entries.get_mut(&id) {
            existing.item.warnings.push(warning("opencode-plugin-duplicate", "Listed more than once in the config."));
            continue;
        }
        let mut warnings = Vec::new();
        if let Some(owner) = owner.filter(|_| !in_target) {
            warnings.push(open_file_warning("opencode-defined-in-other-file", format!("Listed in {}; change it there.", owner.name)));
        }
        let mut meta = IndexMap::from([("source".to_owned(), if is_path_spec(spec) { "file" } else { "npm" }.to_owned())]);
        if let Some(version) = plugin_spec_version(spec) {
            meta.insert("version".to_owned(), version.to_owned());
        }
        if raw.is_array() {
            meta.insert("options".to_owned(), "yes".to_owned());
        }
        let item = ProfileItem {
            id,
            kind: ProfileItemKind::Plugin,
            name: spec.to_owned(),
            enabled: true,
            toggleable: editable,
            editable: false,
            deletable: editable,
            source: user_source(),
            path: Some(owner.map_or(&config.target_path, |owner| &owner.path).clone()),
            revision: content_hash(json!({ "raw": raw, "index": index, "enabled": true })),
            warnings,
            meta: Some(meta),
            ..Default::default()
        };
        add(entries, item, EntryData::PluginConfig(PluginConfig { spec: spec.to_owned(), raw: raw.clone(), index }));
    }
    in_target
}

fn unreadable_stash(item: &ProfileItem) -> rt::Error {
    profile_errors::invalid_item(format!("The turned-off copy of \"{}\" cannot be read.", item.name)).into()
}
fn plugin_list_elsewhere(config: &ConfigState) -> rt::Error {
    let message = format!("The plugin list OpenCode uses is in another config file than {}; add the plugin there.", config.target_name);
    profile_errors::invalid_item(message).into()
}

/// The target's own `plugin` list; refused when it is something else.
fn target_plugins(config: &ConfigState) -> rt::Result<Option<&Vec<Value>>> {
    match config.target_value.as_ref().and_then(|value| value.get("plugin")) {
        None => Ok(None),
        Some(Value::Array(list)) => Ok(Some(list)),
        Some(_) => Err(profile_errors::unreadable(&config.target_path, "\"plugin\" is not a list").into()),
    }
}

/// Sets `permission.skill.<name>` in `text` to `action` (moved to the end, so it is the last rule for that name) or, with `None`, removes it.
/// An action string in `permission` or `permission.skill` is first rewritten to the object form OpenCode decodes it to (`{"*": action}`),
/// which means the same.
fn skill_permission_edit(text: &str, name: &str, action: Option<&str>, inherited: Option<&str>) -> rt::Result<String> {
    let parsed = parse_jsonc_object(text).map_err(profile_errors::invalid_item)?;
    let rules = |base: Option<&str>, rule: &str| {
        let mut rules = JsonObject::new();
        if let Some(base) = base {
            rules.insert("*".to_owned(), base.into());
        }
        rules.insert(name.to_owned(), rule.into());
        json::order_keys(&mut rules);
        Value::Object(rules)
    };
    let skill_path: JSONPath = at("permission", "skill");
    // A new `permission.skill` object REPLACES (not merges with) an action string the same key gets from another file or the legacy
    // `tools.skill`: carry that one as `"*"`.
    let set_fresh = |action: Option<&str>| match action {
        None => Ok(text.to_owned()),
        Some(action) => set_jsonc(text, &skill_path, Some(&rules(inherited, action))),
    };
    let permission = match parsed.get("permission") {
        None => return set_fresh(action),
        Some(Value::String(permission)) => {
            let Some(action) = action else { return Ok(text.to_owned()) };
            let value = json!({ "*": permission, "skill": rules(inherited, action) });
            return set_jsonc(text, &["permission".into()], Some(&value));
        }
        Some(Value::Object(permission)) => permission,
        Some(_) => {
            let message = "\"permission\" in the config is neither an action nor a set of rules; fix it by hand first.";
            return Err(profile_errors::invalid_item(message).into());
        }
    };
    let skill = match permission.get("skill") {
        None => return set_fresh(action),
        Some(Value::String(skill)) => {
            let Some(action) = action else { return Ok(text.to_owned()) };
            return set_jsonc(text, &skill_path, Some(&rules(Some(skill), action)));
        }
        Some(Value::Object(skill)) => skill,
        Some(_) => {
            let message = "\"permission.skill\" in the config is neither an action nor a set of rules; fix it by hand first.";
            return Err(profile_errors::invalid_item(message).into());
        }
    };
    let mut next = text.to_owned();
    if skill.contains_key(name) {
        next = set_jsonc(&next, &skill_rule_path(name), None)?;
    }
    if let Some(action) = action {
        return set_jsonc(&next, &skill_rule_path(name), Some(&action.into()));
    }
    // Nothing left: drop the emptied `skill` rules, then an emptied `permission`.
    if skill.keys().all(|key| key == name) {
        next = set_jsonc(&next, &skill_path, None)?;
        if permission.keys().all(|key| key == "skill") {
            next = set_jsonc(&next, &["permission".into()], None)?;
        }
    }
    Ok(next)
}

/// The action string that stands for every skill (`permission.skill`, or the legacy `tools.skill`), if any.
fn blanket_skill_rule(config: &ConfigState) -> Option<String> {
    text_at(&permission_config(&config.merged), "skill").map(str::to_owned)
}

/// The target's `permission.skill.<name>`.
fn own_skill_rule<'a>(config: &'a ConfigState, name: &str) -> Option<&'a Value> {
    object_at(object_at(config.target_value.as_ref(), "permission"), "skill")?.get(name)
}

/// `text` without the permission rule of the skill `name`, which stays while another skill of that name needs it.
fn drop_skill_rule(config: &ConfigState, text: &str, item: &ProfileItem, name: &str) -> rt::Result<String> {
    let shared = item.warnings.iter().any(|warning| warning.code == SKILL_DUPLICATE);
    if shared || own_skill_rule(config, name).is_none() { Ok(text.to_owned()) } else { skill_permission_edit(text, name, None, None) }
}

/// `text` with the skill `name` turned off; refused when a later rule lets it through anyway.
fn deny_skill(config: &ConfigState, text: &str, name: &str) -> rt::Result<String> {
    let next = skill_permission_edit(text, name, Some("deny"), blanket_skill_rule(config).as_deref())?;
    if skill_allowed(&merged_with_target(config, &next)?, name) {
        let message = format!(
            "A later permission rule in the config lets \"{name}\" through anyway; OpenCode applies the last matching rule. Move the skill rules after it by hand."
        );
        return Err(profile_errors::invalid_item(message).into());
    }
    Ok(next)
}

/// The target's text after `skill` is renamed to `name`: its own permission rule moves along, and a skill that is off stays off.
fn renamed_skill_rules(config: &ConfigState, item: &ProfileItem, skill: &FoundSkill, name: &str) -> rt::Result<String> {
    let mut text = config.target_text.clone();
    let rule = own_skill_rule(config, &skill.name);
    if !item.enabled {
        if skill.named && skill_allowed(&config.merged, name) {
            text = deny_skill(config, &text, name)?;
        }
    } else if let Some(action) = rule.and_then(Value::as_str).filter(|action| *action != "deny") {
        text = skill_permission_edit(&text, name, Some(action), blanket_skill_rule(config).as_deref())?;
    }
    drop_skill_rule(config, &text, item, &skill.name)
}

/// What every adapter shares: one backups ring and one stash.
#[derive(Clone)]
pub struct OpenCodeProfileAdapterDeps {
    pub backups: Rc<ProfileBackups>,
    pub stash: Rc<ProfileStash>,
}

/// OpenCode's [`ProfileAdapter`], used as `Rc<dyn ProfileAdapter>`. It keeps nothing between calls: every one re-reads the disk.
pub struct OpenCodeProfileAdapter {
    /// Keyed digests of MCP secret values for revisions (never the values themselves).
    secrets: SecretDigester,
    ctx: ProfileAdapterContext,
    backups: Rc<ProfileBackups>,
    stash: Rc<ProfileStash>,
}
impl OpenCodeProfileAdapter {
    pub fn new(ctx: ProfileAdapterContext, deps: OpenCodeProfileAdapterDeps) -> Self {
        Self { secrets: SecretDigester::new(), ctx, backups: deps.backups, stash: deps.stash }
    }
}
impl OpenCodeProfileAdapter {
    fn dir(&self) -> &str {
        &self.ctx.homes.opencode_dir
    }
    fn in_dir(&self, relative: &str) -> String {
        path::join(&[self.dir(), relative])
    }
    fn instructions_path(&self) -> String {
        self.in_dir("AGENTS.md")
    }
    fn skills_root(&self) -> String {
        self.in_dir("skills")
    }
    fn commands_root(&self) -> String {
        self.in_dir("commands")
    }
    /// `{ backups, agent }`.
    fn write_options(&self) -> ProfileWriteOptions {
        ProfileWriteOptions::new(self.backups.clone(), AGENT.as_str())
    }
    /// The frontmatter given is the whole one, written for OpenCode's YAML 1.1 reader.
    fn markdown_options(&self) -> MarkdownWriteOptions {
        MarkdownWriteOptions::from(&self.write_options()).with_merge_existing(false).with_yaml(FrontmatterYaml::V1_1)
    }

    // Reading

    async fn instructions_info(&self, config: Option<&ConfigState>) -> rt::Result<(Option<String>, ProfileInstructionsInfo)> {
        let path = self.instructions_path();
        let text = read_text_if_exists(&path).await?;
        let read;
        let state = match config {
            Some(config) => config,
            None => {
                read = read_config_state(self.dir()).await;
                &read
            }
        };
        let mut warnings = Vec::new();
        if state.files.len() > 1 {
            let files: Vec<_> = state.files.iter().collect();
            let others: Vec<_> = files.iter().copied().filter(|file| file.path != state.target_path).collect();
            let message = format!(
                "OpenCode merges {}; changes are written to {}, which wins over {}.",
                file_names(&files).join(", "),
                state.target_name,
                file_names(&others).join(" and ")
            );
            warnings.push(open_file_warning("opencode-several-config-files", message));
        }
        let Some(text) = text else {
            return Ok((None, ProfileInstructionsInfo { path, warnings, ..Default::default() }));
        };
        let st = fs::stat(&path).await?;
        let info = ProfileInstructionsInfo {
            path,
            exists: true,
            bytes: text.len() as i64,
            lines: line_count(&text),
            mtime: Some(date::iso(st.mtime.date())),
            revision: content_hash(&text),
            warnings,
            legacy_path: None,
            origin: rt::Origin::new(),
        };
        Ok((Some(text), info))
    }

    async fn load(&self) -> rt::Result<Model> {
        let config = read_config_state(self.dir()).await;
        let mut entries = Entries::new();
        load_mcp(&config, &self.secrets, &mut entries);
        self.load_skills(&config, &mut entries).await;
        let stashed = self.stash.list(AGENT.as_str()).await?;
        self.load_commands(&config, &mut entries, &stashed).await;
        let plugin_list_in_target = self.load_plugins(&config, &mut entries, &stashed).await;
        Ok(Model { config, entries, plugin_list_in_target })
    }

    async fn load_skills(&self, config: &ConfigState, entries: &mut Entries) {
        let homes = &self.ctx.homes;
        let roots = [
            (self.skills_root(), SkillOrigin::Own, false),
            (self.in_dir("skill"), SkillOrigin::Own, false),
            (path::join(&[&homes.claude_dir, "skills"]), SkillOrigin::Claude, true),
            (homes.agents_skills_dir.clone(), SkillOrigin::Agents, true),
        ];
        // One item per name, the own copy first; OpenCode loads one of the others at random.
        let mut others: IndexMap<String, Vec<String>> = IndexMap::new();
        for (root, origin, dot) in roots {
            for skill in find_skills(&root, dot).await {
                let id = item_id(ProfileItemKind::Skill, &skill.name);
                if entries.contains_key(&id) {
                    others.entry(id).or_default().push(skill.dir);
                    continue;
                }
                add(entries, skill_entry(config, &skill, origin), EntryData::Skill(skill));
            }
        }
        for (id, dirs) in others {
            let Some(Entry { item, .. }) = entries.get_mut(&id) else { continue };
            let message = match dirs.as_slice() {
                [dir] => format!("Another skill named \"{}\" is at {dir}; OpenCode loads only one of them.", item.name),
                dirs => {
                    format!("{} other skills are named \"{}\" ({}); OpenCode loads only one of them.", dirs.len(), item.name, dirs.join(", "))
                }
            };
            item.warnings.push(warning(SKILL_DUPLICATE, message));
        }
    }

    async fn load_commands(&self, config: &ConfigState, entries: &mut Entries, stashed: &[StashEntry]) {
        // `commands/` sorts after `command/` in OpenCode's scan, so it wins a name clash.
        for root in [self.commands_root(), self.in_dir("command")] {
            for command in find_commands(&root).await {
                if let Some(existing) = entries.get_mut(&item_id(ProfileItemKind::Command, &command.name)) {
                    let message = format!("{} has the same name; OpenCode uses this one.", command.file);
                    existing.item.warnings.push(warning("opencode-command-duplicate", message));
                    continue;
                }
                add(entries, command_file_item(&command), EntryData::CommandFile(CommandFile { command, root: root.clone() }));
            }
        }
        load_config_commands(config, entries);
        add_stashed(ProfileItemKind::Command, stashed, entries);
    }

    /// Answers whether the effective `plugin` list is the target's own (or there is none).
    async fn load_plugins(&self, config: &ConfigState, entries: &mut Entries, stashed: &[StashEntry]) -> bool {
        let in_target = load_config_plugins(config, entries);
        for folder in ["plugin", "plugins"] {
            for found in find_plugin_files(&self.in_dir(folder)).await {
                let rel = format!("{folder}/{}", found.name);
                let id = item_id(ProfileItemKind::Plugin, &rel);
                if entries.contains_key(&id) {
                    continue;
                }
                let locked = rel == ORQUESTER_PLUGIN_REL;
                let text = fs::read_file_to_string(&found.file).await.unwrap_or_default();
                let orquester =
                    || ProfileItemSource { r#type: ProfileItemSourceType::Orquester, label: "Orquester".to_owned(), ..Default::default() };
                let item = ProfileItem {
                    id,
                    kind: ProfileItemKind::Plugin,
                    name: found.name,
                    enabled: true,
                    toggleable: !locked,
                    editable: false,
                    deletable: !locked,
                    locked,
                    source: if locked { orquester() } else { user_source() },
                    path: Some(found.file.clone()),
                    revision: content_hash(json!({ "text": text, "path": found.file, "enabled": true })),
                    meta: Some(IndexMap::from([("source".to_owned(), "file".to_owned())])),
                    ..Default::default()
                };
                add(entries, item, EntryData::PluginFile { file: found.file });
            }
        }
        add_stashed(ProfileItemKind::Plugin, stashed, entries);
        in_target
    }

    /// A command's frontmatter and body, wherever it lives.
    async fn command_document(&self, entry: &EntryData) -> rt::Result<(Frontmatter, String)> {
        match entry {
            EntryData::CommandFile(CommandFile { command, .. }) => Ok((command.frontmatter.clone(), command.body.clone())),
            EntryData::CommandConfig(CommandConfig { entry, .. }) => Ok(config_command_document(Some(entry))),
            EntryData::Stash(StashEntry { payload_path: Some(payload), .. }) => {
                let doc = parse_open_code_document(&fs::read_file_to_string(payload).await?, OPENCODE_YAML)?;
                Ok((doc.frontmatter, doc.body))
            }
            EntryData::Stash(stash) => Ok(config_command_document(stash.original.data().and_then(|data| data.get("entry")?.as_object()))),
            _ => Ok(config_command_document(None)),
        }
    }

    // Mutations

    async fn write_config(&self, config: &ConfigState, text: &str) -> rt::Result<()> {
        require_config(config)?;
        let content = format!("{}{text}", if config.target_bom { BOM } else { "" });
        // It holds MCP secrets: a new file is the owner's alone.
        let options = self.write_options().with_default_mode(0o600).verified(|text| assert_jsonc_object(text).map(drop));
        write_profile_file_verified(&config.target_path, content, &options).await?;
        Ok(())
    }

    /// `portable`: the entry of a copy, written instead of the draft's.
    async fn create_mcp(&self, draft: McpServerDraft, portable: Option<JsonObject>, policy: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        assert_mcp_server_name(&draft.name)?;
        let model = self.load().await?;
        require_config(&model.config)?;
        let mut name = draft.name.clone();
        let mut replacing = None;
        if let Some(existing) = model.entries.get(&item_id(ProfileItemKind::Mcp, &name)) {
            match policy {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(&name).into()),
                ProfileConflictPolicy::KeepBoth => name = model.mcp_keep_both_name(&name, &IndexSet::new())?,
                ProfileConflictPolicy::Replace => {
                    if !existing.item.deletable {
                        return Err(profile_errors::not_editable(&name).into());
                    }
                    if let EntryData::Mcp(McpEntry { target_entry, .. }) = &existing.data {
                        replacing = target_entry.as_ref();
                    }
                }
            }
        }
        let entry = match portable {
            Some(entry) => entry,
            None => mcp_entry_from_draft(&McpServerDraft { name: name.clone(), ..draft }, None)?,
        };
        let text = replace_jsonc_object(&model.config.target_text, &at("mcp", &name), replacing, &entry)?;
        self.write_config(&model.config, &text).await?;
        Ok(mutation(item_id(ProfileItemKind::Mcp, &name)))
    }

    /// The skill name to create under, after the conflict policy; `replace` removes the one it replaces.
    async fn claim_skill_name(
        &self,
        model: &Model,
        name: &str,
        policy: ProfileConflictPolicy,
        also_taken: &IndexSet<String>,
    ) -> rt::Result<String> {
        assert_skill_name(name)?;
        let dir_of = |name: &str| path::join(&[&self.skills_root(), name]);
        let taken = |candidate: &str| model.has(ProfileItemKind::Skill, candidate) || also_taken.contains(candidate);
        if !taken(name) && path_kind(&dir_of(name)).await?.is_none() {
            return Ok(name.to_owned());
        }
        if policy == ProfileConflictPolicy::Fail {
            return Err(profile_errors::exists(name).into());
        }
        if policy == ProfileConflictPolicy::KeepBoth {
            for n in 2..1000 {
                let candidate = format!("{name}-{n}");
                if is_valid_skill_name(&candidate) && !taken(&candidate) && path_kind(&dir_of(&candidate)).await?.is_none() {
                    return Ok(candidate);
                }
            }
            return Err(profile_errors::exists(name).into());
        }
        let dir = dir_of(name);
        let Some(existing) = model.entries.get(&item_id(ProfileItemKind::Skill, name)) else {
            // The folder is taken by a skill of another name (OpenCode knows skills by their frontmatter name), or by something that is not a
            // skill: replacing would delete it.
            let message = format!("{dir} holds something other than the skill \"{name}\"; rename or delete it first.");
            return Err(profile_errors::invalid_item(message).into());
        };
        if !existing.item.deletable || !matches!(&existing.data, EntryData::Skill(skill) if skill.dir == dir) {
            let message = format!("\"{name}\" ({}) cannot be replaced from here.", existing.item.source.label);
            return Err(profile_errors::invalid_item(message).into());
        }
        remove_profile_path(&dir, &self.write_options()).await?;
        Ok(name.to_owned())
    }

    async fn create_skill(&self, document: MarkdownDocumentDraft, policy: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        assert_skill_name(&document.name)?;
        let frontmatter = merge_frontmatter(&Frontmatter::new(), &frontmatter_from_json(&document.frontmatter));
        check_skill_description(&frontmatter)?;
        let model = self.load().await?;
        let name = self.claim_skill_name(&model, &document.name, policy, &IndexSet::new()).await?;
        let draft = MarkdownItemDraft { name: name.clone(), frontmatter, body: document.body };
        write_skill(&self.skills_root(), draft, &self.markdown_options()).await?;
        Ok(mutation_with(item_id(ProfileItemKind::Skill, &name), skill_notes(&model.config.merged, &name)))
    }

    fn claim_command_name(
        &self,
        model: &Model,
        name: &str,
        policy: ProfileConflictPolicy,
        also_taken: &IndexSet<String>,
    ) -> rt::Result<String> {
        assert_command_name(name)?;
        let taken =
            |candidate: &str| model.has(ProfileItemKind::Command, candidate) || model.named_by_frontmatter(candidate, None) || also_taken.contains(candidate);
        if !taken(name) {
            return Ok(name.to_owned());
        }
        match policy {
            ProfileConflictPolicy::Fail => Err(profile_errors::exists(name).into()),
            ProfileConflictPolicy::KeepBoth => keep_both_name(name, taken, is_valid_command_name),
            ProfileConflictPolicy::Replace => {
                let existing = model.entries.get(&item_id(ProfileItemKind::Command, name)).filter(|entry| entry.item.editable);
                let own = |entry: &Entry| matches!(&entry.data, EntryData::CommandFile(file) if file.root == self.commands_root());
                if model.named_by_frontmatter(name, None) || !existing.is_some_and(own) {
                    let message = format!("\"{name}\" cannot be replaced from here: turn it on or delete it first.");
                    return Err(profile_errors::invalid_item(message).into());
                }
                Ok(name.to_owned())
            }
        }
    }

    async fn create_command(&self, document: MarkdownItemDraft, policy: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        assert_command_name(&document.name)?;
        check_command_draft_frontmatter(&document.frontmatter)?;
        let frontmatter = merge_frontmatter(&Frontmatter::new(), &document.frontmatter);
        check_command_frontmatter(&frontmatter)?;
        let model = self.load().await?;
        let name = self.claim_command_name(&model, &document.name, policy, &IndexSet::new())?;
        let draft = MarkdownItemDraft { name: name.clone(), frontmatter, body: document.body };
        write_command(&self.commands_root(), draft, &self.markdown_options()).await?;
        Ok(mutation(item_id(ProfileItemKind::Command, &name)))
    }

    async fn install_plugin(&self, draft: PluginInstallDraft, policy: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let PluginInstallDraft::Spec { spec } = draft else {
            let message = "OpenCode plugins are npm packages or local files, not marketplace plugins.";
            return Err(profile_errors::invalid_item(message).into());
        };
        let spec = check_plugin_spec(&spec, &self.ctx.homes.home).await?;
        if is_path_spec(&spec) {
            // OpenCode already loads Orquester's status plugin from its folder: listing it too would run it twice.
            let file = if spec.starts_with("file://") { rt::url::file_url_to_path(&spec)? } else { spec.clone() };
            let real = fs::realpath(&file).await.ok();
            let locked = fs::realpath(&self.in_dir(ORQUESTER_PLUGIN_REL)).await.ok();
            if real.is_some() && real == locked {
                return Err(profile_errors::locked(ORQUESTER_PLUGIN_REL).into());
            }
        }
        let model = self.load().await?;
        let config = &model.config;
        require_config(config)?;
        if !model.plugin_list_in_target {
            return Err(plugin_list_elsewhere(config));
        }
        let target = target_plugins(config)?;
        let list = target.map_or(&[][..], Vec::as_slice);
        let mut length = list.len();
        let key = plugin_package_key(&spec);
        let mut text = config.target_text.clone();
        if let Some(clash) = list.iter().position(|raw| package_key_of(raw) == Some(key)) {
            match policy {
                ProfileConflictPolicy::Fail => return Err(profile_errors::exists(key).into()),
                ProfileConflictPolicy::KeepBoth => {
                    let message = format!("\"{key}\" is already installed; a plugin cannot be listed twice.");
                    return Err(profile_errors::invalid_item(message).into());
                }
                ProfileConflictPolicy::Replace => {
                    text = set_jsonc(&text, &at("plugin", clash), None)?;
                    length -= 1;
                }
            }
        }
        // Without a list the insert creates one.
        text = insert_jsonc_array_item(&text, &["plugin".into()], length, &spec.as_str().into(), None)?;
        self.write_config(config, &text).await?;
        let notes = if is_path_spec(&spec) { Vec::new() } else { vec!["OpenCode installs npm plugins when its server starts.".to_owned()] };
        Ok(mutation_with(item_id(ProfileItemKind::Plugin, &spec), notes))
    }

    async fn update_mcp(&self, model: &Model, entry: &McpEntry, draft: &McpServerDraft) -> rt::Result<AdapterMutationResult> {
        let config = &model.config;
        let next = mcp_entry_from_draft(draft, entry.target_entry.as_ref())?;
        let text = if draft.name != entry.name {
            assert_mcp_server_name(&draft.name)?;
            if model.has(ProfileItemKind::Mcp, &draft.name) {
                return Err(profile_errors::exists(&draft.name).into());
            }
            let removed = set_jsonc(&config.target_text, &at("mcp", &entry.name), None)?;
            set_jsonc(&removed, &at("mcp", &draft.name), Some(&Value::Object(next)))?
        } else {
            replace_jsonc_object(&config.target_text, &at("mcp", &entry.name), entry.target_entry.as_ref(), &next)?
        };
        self.write_config(config, &text).await?;
        Ok(mutation(item_id(ProfileItemKind::Mcp, &draft.name)))
    }

    async fn update_skill(
        &self,
        model: &Model,
        item: &ProfileItem,
        skill: &FoundSkill,
        document: MarkdownDocumentDraft,
    ) -> rt::Result<AdapterMutationResult> {
        let MarkdownDocumentDraft { name, frontmatter, body } = document;
        let mut frontmatter = merge_frontmatter(&skill.frontmatter, &frontmatter_from_json(&frontmatter));
        check_skill_description(&frontmatter)?;
        let root = path::dirname(&skill.dir);
        if name == skill.name {
            // The merged frontmatter is the file's as OpenCode reads it (its colon fallback included).
            write_skill(&root, MarkdownItemDraft { name, frontmatter, body }, &self.markdown_options()).await?;
            return Ok(mutation(item.id.clone()));
        }
        assert_skill_name(&name)?;
        let new_dir = path::join(&[&root, &name]);
        if model.has(ProfileItemKind::Skill, &name) || path_kind(&new_dir).await?.is_some() {
            return Err(profile_errors::exists(&name).into());
        }
        // A config that does not parse hides the rules that must move along.
        require_config(&model.config)?;
        let text = renamed_skill_rules(&model.config, item, skill, &name)?;
        let copied = copy_tree(&skill.dir, &new_dir, CopyTreeOptions { refuse_symlinks: false }).await?;
        frontmatter.insert("name".to_owned(), (&name).into());
        write_skill(&root, MarkdownItemDraft { name: name.clone(), frontmatter, body }, &self.markdown_options()).await?;
        remove_profile_path(&skill.dir, &self.write_options()).await?;
        if text != model.config.target_text {
            self.write_config(&model.config, &text).await?;
        }
        let mut notes = Vec::new();
        if !copied.skipped.is_empty() {
            notes.push(format!("Left out while renaming (symlinks): {}.", copied.skipped.join(", ")));
        }
        notes.extend(skill_notes(&merged_with_target(&model.config, &text)?, &name));
        Ok(mutation_with(item_id(ProfileItemKind::Skill, &name), notes))
    }

    async fn update_command_file(
        &self,
        model: &Model,
        id: &str,
        entry: &CommandFile,
        document: MarkdownDocumentDraft,
    ) -> rt::Result<AdapterMutationResult> {
        let MarkdownItemDraft { name, frontmatter, body } = document.into();
        check_command_draft_frontmatter(&frontmatter)?;
        let frontmatter = merge_frontmatter(&entry.command.frontmatter, &frontmatter);
        check_command_frontmatter(&frontmatter)?;
        let renamed = name != entry.command.name;
        if renamed {
            assert_command_name(&name)?;
            model.refuse_taken_command(&name, Some(&entry.command.file))?;
        }
        let new_id = item_id(ProfileItemKind::Command, &name);
        write_command(&entry.root, MarkdownItemDraft { name, frontmatter, body }, &self.markdown_options()).await?;
        if !renamed {
            return Ok(mutation(id.to_owned()));
        }
        remove_profile_path(&entry.command.file, &self.write_options()).await?;
        Ok(mutation(new_id))
    }

    async fn update_command_config(
        &self,
        model: &Model,
        entry: &CommandConfig,
        document: MarkdownDocumentDraft,
    ) -> rt::Result<AdapterMutationResult> {
        let config = &model.config;
        let MarkdownItemDraft { name, frontmatter, body } = document.into();
        check_command_draft_frontmatter(&frontmatter)?;
        let (current, _) = config_command_document(Some(entry.target_entry.as_ref().unwrap_or(&entry.entry)));
        let merged = merge_frontmatter(&current, &frontmatter);
        check_command_frontmatter(&merged)?;
        let mut next: JsonObject = [("template".to_owned(), body.into())].into_iter().chain(frontmatter_to_json(&merged)).collect();
        json::order_keys(&mut next);
        let text = if name != entry.name {
            assert_command_name(&name)?;
            model.refuse_taken_command(&name, None)?;
            let removed = set_jsonc(&config.target_text, &at("command", &entry.name), None)?;
            set_jsonc(&removed, &at("command", &name), Some(&Value::Object(next)))?
        } else {
            replace_jsonc_object(&config.target_text, &at("command", &entry.name), entry.target_entry.as_ref(), &next)?
        };
        self.write_config(config, &text).await?;
        Ok(mutation(item_id(ProfileItemKind::Command, &name)))
    }

    async fn toggle_mcp(&self, model: &Model, id: &str, entry: &McpEntry, enabled: bool) -> rt::Result<AdapterMutationResult> {
        let config = &model.config;
        let path = at("mcp", &entry.name);
        let key_path = |key: &str| [path.as_slice(), &[key.into()]].concat();
        let effective_enabled = |text: &str| -> rt::Result<Option<bool>> {
            let merged = merged_with_target(config, text)?;
            let effective = object_at(object_at(Some(&merged), "mcp"), &entry.name);
            Ok(effective.map(|effective| effective.get("enabled") != Some(&Value::Bool(false))))
        };
        let mut text = config.target_text.clone();
        let target = entry.target_entry.as_ref();
        if target.is_some_and(|target| target.contains_key("disabled")) {
            // The newer spelling of the switch: this module writes `enabled`, so the two never disagree.
            text = set_jsonc(&text, &key_path("disabled"), None)?;
        }
        if !enabled {
            text = set_jsonc(&text, &key_path("enabled"), Some(&Value::Bool(false)))?;
        } else {
            let override_only =
                |target: &JsonObject| mcp_entry_type(target).is_none() && target.keys().all(|key| key == "enabled" || key == "disabled");
            if target.is_some_and(override_only) {
                // An override with nothing else in it: drop it whole.
                text = set_jsonc(&text, &path, None)?;
            } else if target.is_some_and(|target| target.contains_key("enabled")) {
                text = set_jsonc(&text, &key_path("enabled"), Some(&Value::Bool(true)))?;
            }
            if effective_enabled(&text)? == Some(false) {
                // Another file turns it off: the target (loaded last) turns it back on.
                text = set_jsonc(&text, &key_path("enabled"), Some(&Value::Bool(true)))?;
            }
        }
        // (An override-only entry that is dropped leaves nothing: fine when turning on.)
        if effective_enabled(&text)?.unwrap_or(true) != enabled {
            let state = if enabled { "off" } else { "on" };
            let message = format!("The config still turns \"{}\" {state} after this edit; change it by hand.", entry.name);
            return Err(profile_errors::invalid_item(message).into());
        }
        self.write_config(config, &text).await?;
        Ok(mutation(id.to_owned()))
    }

    async fn toggle_skill(&self, model: &Model, id: &str, name: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        let config = &model.config;
        let allowed_in = |text: &str| -> rt::Result<bool> { Ok(skill_allowed(&merged_with_target(config, text)?, name)) };
        let mut text;
        if !enabled {
            text = deny_skill(config, &config.target_text, name)?;
        } else {
            text = skill_permission_edit(&config.target_text, name, None, None)?;
            if !allowed_in(&text)? {
                text = skill_permission_edit(&text, name, Some("allow"), blanket_skill_rule(config).as_deref())?;
            }
            if !allowed_in(&text)? {
                let message = format!(
                    "A later permission rule in the config still denies \"{name}\"; OpenCode applies the last matching rule. Change it by hand."
                );
                return Err(profile_errors::invalid_item(message).into());
            }
        }
        // The switch is for this skill alone: refuse an edit that would flip any other.
        let after = merged_with_target(config, &text)?;
        let flipped = |entry: &Entry| match &entry.data {
            EntryData::Skill(other) if other.named && other.name != name => {
                (skill_allowed(&config.merged, &other.name) != skill_allowed(&after, &other.name)).then(|| other.name.clone())
            }
            _ => None,
        };
        let collateral: Vec<String> = model.entries.values().filter_map(flipped).collect();
        if !collateral.is_empty() {
            let message = format!(
                "Turning \"{name}\" {} here would also switch {}; change the permission rules by hand.",
                if enabled { "on" } else { "off" },
                collateral.join(", ")
            );
            return Err(profile_errors::invalid_item(message).into());
        }
        self.write_config(config, &text).await?;
        Ok(mutation(id.to_owned()))
    }

    /// Turns a command or plugin off: its file, or its piece of the config, goes to the stash.
    async fn stash_item(&self, model: &Model, entry: &Entry) -> rt::Result<AdapterMutationResult> {
        let ProfileItem { id, kind, name, description, .. } = &entry.item;
        let agent = AGENT.as_str();
        let meta = description.as_ref().map(|text| Map::from_iter([("description".to_owned(), text.as_str().into())]));
        if let EntryData::CommandFile(CommandFile { command: FoundCommand { file, .. }, .. }) | EntryData::PluginFile { file } = &entry.data {
            self.stash.stash_path(agent, *kind, id, name, file, meta).await?;
            return Ok(mutation(id.clone()));
        }
        let config = &model.config;
        // The fragment: the entry, the key (or package) it followed (`null`: it was first), and its text as it was written (comments, layout),
        // put back when it still reads the same.
        let (path, mut data) = match &entry.data {
            EntryData::CommandConfig(CommandConfig { name: key, target_entry, .. }) => {
                let Some(target_entry) = target_entry else { return Err(profile_errors::not_toggleable(name).into()) };
                let keys = object_at(config.target_value.as_ref(), "command").map(json::keys).unwrap_or_default();
                let before = keys.iter().position(|other| other == key).and_then(|at| at.checked_sub(1));
                let after = before.and_then(|at| keys.get(at));
                (at("command", key), json!({ "origin": "config", "name": key, "entry": target_entry, "after": after }))
            }
            EntryData::PluginConfig(PluginConfig { raw, index, .. }) => {
                let previous = index.checked_sub(1).and_then(|at| array_at(Some(&config.merged), "plugin")?.get(at));
                let after = previous.and_then(package_key_of);
                (at("plugin", *index), json!({ "origin": "config", "entry": raw, "index": index, "after": after }))
            }
            _ => return Err(profile_errors::not_toggleable(name).into()),
        };
        if let (Some(raw), Some(data)) = (jsonc_value_text(&config.target_text, &path)?, data.as_object_mut()) {
            data.insert("text".to_owned(), raw.into());
        }
        let text = set_jsonc(&config.target_text, &path, None)?;
        self.stash.stash_fragment(agent, *kind, id, name, data, meta).await?;
        if let Err(error) = self.write_config(config, &text).await {
            let _ = self.stash.remove(agent, *kind, id).await;
            return Err(error);
        }
        Ok(mutation(id.clone()))
    }

    async fn restore_stashed(&self, model: &Model, item: &ProfileItem, stash: &StashEntry) -> rt::Result<AdapterMutationResult> {
        let agent = AGENT.as_str();
        let StashOriginal::Fragment { data } = &stash.original else {
            self.stash.restore_path(agent, item.kind, &stash.id).await?;
            return Ok(mutation(stash.id.clone()));
        };
        let config = &model.config;
        require_config(config)?;
        // `after` is absent in fragments from before.
        let fragment = data.as_object().filter(|data| text_at(data, "origin") == Some("config")).ok_or_else(|| unreadable_stash(item))?;
        let first = fragment.get("after").is_some_and(Value::is_null);
        let after = text_at(fragment, "after");
        let raw = text_at(fragment, "text");
        let text = if item.kind == ProfileItemKind::Command {
            let (Some(entry @ Value::Object(_)), Some(name)) = (fragment.get("entry"), text_at(fragment, "name")) else {
                return Err(unreadable_stash(item));
            };
            let commands = object_at(config.target_value.as_ref(), "command");
            if commands.is_some_and(|commands| has_key(commands, name)) {
                return Err(profile_errors::stash_conflict(&format!("command.{name} in {}", config.target_path)).into());
            }
            let keys = commands.map(json::keys).unwrap_or_default();
            // Back after the key it followed (first when it was first; last when that key is gone).
            let followed = after.and_then(|after| keys.iter().position(|key| *key == after));
            let index = if first { 0 } else { followed.map_or(keys.len(), |at| at + 1) };
            insert_jsonc_member(&config.target_text, &["command".into()], name, index, entry, raw)?
        } else {
            let entry = fragment.get("entry").unwrap_or(&Value::Null);
            let key = package_key_of(entry).ok_or_else(|| unreadable_stash(item))?;
            if !model.plugin_list_in_target {
                return Err(plugin_list_elsewhere(config));
            }
            let target = target_plugins(config)?;
            let list = target.map_or(&[][..], Vec::as_slice);
            if list.iter().any(|raw| package_key_of(raw) == Some(key)) {
                return Err(profile_errors::stash_conflict(&format!("\"{key}\" in the plugin list of {}", config.target_path)).into());
            }
            // Back after the entry it followed, so turning several off and on keeps their order.
            let followed = after.and_then(|after| list.iter().position(|raw| package_key_of(raw) == Some(after)));
            let was_at = || fragment.get("index").and_then(json::num).map_or(list.len(), |index| (index.max(0.0) as usize).min(list.len()));
            let index = if first { 0 } else { followed.map_or_else(was_at, |at| at + 1) };
            // Without a list the insert creates one.
            insert_jsonc_array_item(&config.target_text, &["plugin".into()], index, entry, raw)?
        };
        self.write_config(config, &text).await?;
        self.stash.remove(agent, item.kind, &stash.id).await?;
        Ok(mutation(stash.id.clone()))
    }

    async fn import_skill(&self, requested: &str, source: &str, policy: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        assert_skill_name(requested)?;
        let Some(text) = read_text_if_exists(&path::join(&[source, SKILL_FILE])).await? else {
            return Err(profile_errors::import_failed(format!("\"{requested}\" has no {SKILL_FILE}.")).into());
        };
        // Written by another agent or the converter (YAML 1.2); rewritten below for OpenCode.
        let doc = parse_open_code_document(&text, FrontmatterYamlOptions::default())
            .map_err(|error| profile_errors::import_failed(format!("{SKILL_FILE} of \"{requested}\" cannot be read: {}", error.message())))?;
        check_skill_description(&doc.frontmatter)?;
        let model = self.load().await?;
        let name = self.claim_skill_name(&model, requested, policy, &IndexSet::new()).await?;
        let root = self.skills_root();
        let copied = copy_tree(source, &path::join(&[&root, &name]), CopyTreeOptions { refuse_symlinks: false }).await?;
        let draft = MarkdownItemDraft { name: name.clone(), frontmatter: doc.frontmatter, body: doc.body };
        write_skill(&root, draft, &self.markdown_options()).await?;
        let mut notes = Vec::new();
        if !copied.skipped.is_empty() {
            notes.push(format!("Left out (symlinks and special files): {}.", copied.skipped.join(", ")));
        }
        notes.extend(skill_notes(&model.config.merged, &name));
        Ok(mutation_with(item_id(ProfileItemKind::Skill, &name), notes))
    }
}
#[async_trait(?Send)]
impl ProfileAdapter for OpenCodeProfileAdapter {
    fn agent(&self) -> AgentProfileAgentId {
        AGENT
    }

    async fn snapshot(&self) -> rt::Result<AdapterSnapshot> {
        let model = self.load().await?;
        Ok(AdapterSnapshot {
            instructions: self.instructions_info(Some(&model.config)).await?.1,
            items: model.entries.into_values().map(|entry| entry.item).collect(),
            file_errors: model.config.file_errors,
        })
    }

    async fn read_item(&self, id: &str) -> rt::Result<ProfileItemDetail> {
        let model = self.load().await?;
        let Entry { item, data } = model.find(id)?;
        let item = item.clone();
        let view = |(frontmatter, body): (Frontmatter, String)| MarkdownDocumentView { frontmatter: frontmatter_to_json(&frontmatter), body };
        Ok(match data {
            EntryData::Mcp(McpEntry { name, effective, .. }) => ProfileItemDetail::Mcp { item, mcp: mcp_view(name, effective) },
            EntryData::Skill(skill) => ProfileItemDetail::Skill {
                item,
                document: view((skill.frontmatter.clone(), skill.body.clone())),
                files: Some(read_skill_files(&skill.dir).await?),
            },
            data if item.kind == ProfileItemKind::Command => {
                ProfileItemDetail::Command { item, document: view(self.command_document(data).await?), files: None }
            }
            data => {
                let version = match data {
                    EntryData::PluginConfig(PluginConfig { spec, .. }) => plugin_spec_version(spec).map(str::to_owned),
                    _ => None,
                };
                let plugin = PluginView { id: item.id.clone(), name: item.name.clone(), version, ..Default::default() };
                ProfileItemDetail::Plugin { item, plugin }
            }
        })
    }

    async fn create(&self, draft: ProfileItemDraft, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        let kind = draft.kind();
        match draft {
            ProfileItemDraft::Mcp { mcp } => self.create_mcp(mcp, None, on_conflict).await,
            ProfileItemDraft::Skill { document } => self.create_skill(document, on_conflict).await,
            ProfileItemDraft::Command { document } => self.create_command(document.into(), on_conflict).await,
            ProfileItemDraft::Plugin { plugin } => self.install_plugin(plugin, on_conflict).await,
            _ => Err(profile_errors::kind_not_supported(LABEL, kind.as_str()).into()),
        }
    }

    async fn update(&self, id: &str, revision: &str, draft: ProfileItemDraft) -> rt::Result<AdapterMutationResult> {
        let model = self.load().await?;
        let Entry { item, data } = model.checked(id, revision)?;
        if !item.editable {
            return Err(profile_errors::not_editable(&item.name).into());
        }
        if draft.kind() != item.kind {
            return Err(profile_errors::invalid_item(format!("The draft is not a {}.", item.kind)).into());
        }
        match (data, draft) {
            (EntryData::Mcp(entry), ProfileItemDraft::Mcp { mcp }) => self.update_mcp(&model, entry, &mcp).await,
            (EntryData::Skill(skill), ProfileItemDraft::Skill { document }) => self.update_skill(&model, item, skill, document).await,
            (EntryData::CommandFile(entry), ProfileItemDraft::Command { document }) => {
                self.update_command_file(&model, id, entry, document).await
            }
            (EntryData::CommandConfig(entry), ProfileItemDraft::Command { document }) => {
                self.update_command_config(&model, entry, document).await
            }
            _ => Err(profile_errors::not_editable(&item.name).into()),
        }
    }

    async fn set_enabled(&self, id: &str, revision: &str, enabled: bool) -> rt::Result<AdapterMutationResult> {
        let model = self.load().await?;
        let entry = model.checked(id, revision)?;
        if !entry.item.toggleable {
            return Err(profile_errors::not_toggleable(&entry.item.name).into());
        }
        if entry.item.enabled == enabled {
            return Ok(quiet(id));
        }
        match &entry.data {
            EntryData::Mcp(mcp) => self.toggle_mcp(&model, id, mcp, enabled).await,
            EntryData::Skill(skill) => self.toggle_skill(&model, id, &skill.name, enabled).await,
            EntryData::Stash(stash) => self.restore_stashed(&model, &entry.item, stash).await,
            _ => self.stash_item(&model, entry).await,
        }
    }

    async fn remove(&self, id: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        let model = self.load().await?;
        let Entry { item, data } = model.checked(id, revision)?;
        if !item.deletable {
            return Err(profile_errors::not_deletable(&item.name).into());
        }
        let config = &model.config;
        let config_path = match data {
            EntryData::Skill(skill) => {
                remove_profile_path(&skill.dir, &self.write_options()).await?;
                // A stale `deny` would silently turn off a later skill of the same name.
                if !config.broken {
                    let text = drop_skill_rule(config, &config.target_text, item, &skill.name)?;
                    if text != config.target_text {
                        self.write_config(config, &text).await?;
                    }
                }
                return Ok(mutation(id.to_owned()));
            }
            EntryData::Stash(stash) => {
                self.stash.remove(AGENT.as_str(), item.kind, &stash.id).await?;
                return Ok(quiet(id));
            }
            EntryData::CommandFile(CommandFile { command: FoundCommand { file, .. }, .. }) | EntryData::PluginFile { file } => {
                remove_profile_path(file, &self.write_options()).await?;
                return Ok(mutation(id.to_owned()));
            }
            EntryData::Mcp(McpEntry { name, .. }) => at("mcp", name),
            EntryData::CommandConfig(CommandConfig { name, .. }) => at("command", name),
            EntryData::PluginConfig(PluginConfig { index, .. }) => at("plugin", *index),
        };
        self.write_config(config, &set_jsonc(&config.target_text, &config_path, None)?).await?;
        Ok(mutation(id.to_owned()))
    }

    async fn read_instructions(&self) -> rt::Result<ProfileInstructionsResponse> {
        let (text, info) = self.instructions_info(None).await?;
        Ok(ProfileInstructionsResponse { text: text.unwrap_or_default(), info })
    }

    async fn write_instructions(&self, text: &str, revision: &str) -> rt::Result<AdapterMutationResult> {
        let (_, info) = self.instructions_info(None).await?;
        if info.revision != revision {
            return Err(profile_errors::conflict_with("AGENTS.md changed on disk since you opened it.").into());
        }
        write_profile_file(&self.instructions_path(), text, &self.write_options()).await?;
        Ok(AdapterMutationResult { item_ids: Vec::new(), notes: vec![OPENCODE_RECYCLE_NOTE.to_owned()] })
    }

    fn keep_both_names<'a>(
        &'a self,
        requests: &'a [KeepBothRequest],
        also_taken: Option<&'a KeepBothTaken>,
    ) -> Option<AdapterFuture<'a, Vec<String>>> {
        Some(Box::pin(async move {
            let mut taken = keep_both_taken_sets(also_taken);
            let model = self.load().await?;
            let mut out = Vec::new();
            for KeepBothRequest { kind, name } in requests {
                let claimed = taken.get(*kind);
                let written = match kind {
                    ProfileCopyableKind::Mcp => {
                        assert_mcp_server_name(name)?;
                        model.mcp_keep_both_name(name, claimed)?
                    }
                    // `KeepBoth` claims a name without touching anything (only `Replace` removes).
                    ProfileCopyableKind::Skill => self.claim_skill_name(&model, name, ProfileConflictPolicy::KeepBoth, claimed).await?,
                    ProfileCopyableKind::Command => self.claim_command_name(&model, name, ProfileConflictPolicy::KeepBoth, claimed)?,
                };
                taken.get_mut(*kind).insert(written.clone());
                out.push(written);
            }
            Ok(out)
        }))
    }

    async fn export_item(&self, id: &str) -> rt::Result<PortableItem> {
        let model = self.load().await?;
        let Entry { item, data } = model.find(id)?;
        match data {
            EntryData::Mcp(McpEntry { name, effective, .. }) => {
                if mcp_entry_type(effective).is_none() {
                    let message = format!("\"{name}\" is only an on/off override; there is no server to copy.");
                    return Err(profile_errors::invalid_item(message).into());
                }
                Ok(PortableItem::Mcp { server: mcp_portable(name, effective) })
            }
            EntryData::Skill(skill) => {
                if let Some(error) = &skill.error {
                    return Err(profile_errors::invalid_item(format!("\"{}\" cannot be read: {error}", skill.name)).into());
                }
                let parent = agent_profile_imports_dir(&self.ctx.appdir);
                fs::mkdir(&parent, MkdirOptions::RECURSIVE.mode(0o700)).await?;
                // The copy itself is the temp entry: the caller deletes `dir` and nothing is left behind.
                let dir = path::join(&[&parent, &format!("export-opencode-{}", rt::crypto::random_uuid())]);
                copy_tree(&skill.dir, &dir, CopyTreeOptions { refuse_symlinks: false }).await?;
                if parse_markdown_document(&skill.text, FrontmatterYamlOptions::default()).is_err() {
                    // It loads only through OpenCode's own retry: the copy gets frontmatter every agent can read.
                    let file = path::join(&[&dir, SKILL_FILE]);
                    fs::rm(&file, RmOptions { force: true, ..Default::default() }).await?;
                    fs::write_file(&file, serialize_markdown_document(&skill.frontmatter, &skill.body, FrontmatterYamlOptions::default())?).await?;
                }
                Ok(PortableItem::Skill { name: skill.name.clone(), dir })
            }
            data if item.kind == ProfileItemKind::Command => {
                let (frontmatter, body) = self.command_document(data).await?;
                Ok(PortableItem::Command { name: item.name.clone(), frontmatter, body })
            }
            _ => Err(profile_errors::invalid_item(format!("{LABEL} {} items cannot be copied to another agent.", item.kind)).into()),
        }
    }

    async fn import_item(&self, item: PortableItem, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        match item {
            PortableItem::Mcp { server } => {
                assert_mcp_server_name(&server.name)?;
                let entry = mcp_entry_from_portable(&server)?;
                let draft = McpServerDraft { name: server.name, transport: server.transport, ..Default::default() };
                self.create_mcp(draft, Some(entry), on_conflict).await
            }
            PortableItem::Command { name, frontmatter, body } => {
                self.create_command(MarkdownItemDraft { name, frontmatter, body }, on_conflict).await
            }
            PortableItem::Skill { name, dir } => self.import_skill(&name, &dir, on_conflict).await,
        }
    }

    fn watch_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = CONFIG_FILE_NAMES.iter().map(|name| self.in_dir(name.as_str())).collect();
        paths.extend(["AGENTS.md", "skills", "skill", "commands", "command", "plugin", "plugins"].map(|name| self.in_dir(name)));
        paths.push(path::join(&[&self.ctx.homes.claude_dir, "skills"]));
        paths.push(self.ctx.homes.agents_skills_dir.clone());
        paths.push(path::join(&[&self.stash.dir, AGENT.as_str()]));
        paths
    }
}

#[cfg(test)]
#[path = "index_test.rs"]
mod index_test;
