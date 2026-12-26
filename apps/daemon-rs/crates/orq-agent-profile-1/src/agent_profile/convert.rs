//! Port of apps/daemon/src/agent-profile/convert.ts
//!
//! Agent profile: converting a copyable item (`PROFILE_COPYABLE_KINDS`) from one agent's shape to another's (spec §6, "Copy from / to
//! another agent").
//!
//! - **skill**: all four agents use `<name>/SKILL.md`; the name is checked against the target's rule and the frontmatter keys are mapped to
//!   the target's fields (`PROFILE_FRONTMATTER_FIELDS[to].skill`: Claude `when_to_use` ↔ Grok `when-to-use`, keys matched with `_` ≡ `-`); a
//!   key the target does not use is dropped with a note, except `name`, `description` and `metadata`, which every skill keeps. `name` is
//!   forced to the item's.
//! - **command**: the name is checked (Grok's commands are flat: `git/pr` becomes `git-pr`); only the target's command fields survive. **To
//!   Codex** a command becomes a skill: Codex has no custom commands (its `prompts/` are legacy).
//! - **mcp**: the transport must be one the target accepts (`MCP_TRANSPORTS`), the name must pass `is_valid_mcp_server_name`; env and header
//!   values travel as they are (they are never put in a note, an error or a log); the `advanced` extras are mapped per `MCP_ADVANCED_FIELDS`.
//!
//! `from == to` is the identity: the same item, no notes.
//!
//! ## Temp directory ownership
//! A skill whose `SKILL.md` has to change (and a command that becomes a Codex skill) is written into a NEW directory,
//! `<temp_root>/convert-<random>`: the input item's `dir` belongs to its source (an agent home or an import) and is never modified. The
//! caller removes a newly created `item.dir` after the import, whether it succeeded or not. When no conversion is needed, the input item is
//! returned unchanged. A leaked `convert-*` directory under the imports dir is swept by `ProfileImportStore` once it is older than the TTL.
//!
//! The converter is synchronous (the [`ProfileConverter`] seam): a skill is a handful of small files. It never follows a symlink inside a
//! skill (one refuses the copy, `IMPORT_FAILED`).
use indexmap::{IndexMap, IndexSet};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{PortableItem, PortableMcpServer};
use orq_agent_profile_infra_1::agent_profile::errors::profile_errors;
use orq_agent_profile_infra_2::agent_profile::infra::{
    Frontmatter, FrontmatterYamlOptions, MarkdownDocument, SKILL_FILE, assert_command_name, assert_mcp_server_name, assert_skill_name,
    parse_markdown_document, serialize_markdown_document,
};
use orq_api_5::api_pkg::agent_profile::{
    AGENT_PROFILE_AGENT_LABELS, AgentProfileAgentId, MCP_ADVANCED_FIELDS, MCP_TRANSPORTS, PROFILE_FRONTMATTER_FIELDS, ProfileDocumentKind,
};
use rt::fs::{MkdirOptions, RmOptions, WriteFileOptions, constants, sync};
use rt::json::{Map, Value};
use rt::path::join;
use rt::{num, str16};
use std::rc::Rc;

/// The converted item and notes about fields changed or dropped.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileConversion {
    pub item: PortableItem,
    pub notes: Vec<String>,
}

/// Converts an exported item for another agent without mutating the source: `(item, from, to)`.
pub type ProfileConverter = Rc<dyn Fn(&PortableItem, AgentProfileAgentId, AgentProfileAgentId) -> rt::Result<ProfileConversion>>;

/// [`create_profile_converter`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ProfileConverterOptions {
    /// Where converted skill copies are written (`convert-*` directories). The daemon passes `agent_profile_imports_dir(appdir)`.
    pub temp_root: String,
}

/// The prefix of every directory the converter creates under its temp root.
const CONVERT_DIR_PREFIX: &str = "convert-";

/// Frontmatter keys every skill keeps whatever the target's field list says.
const SKILL_KEYS_ALWAYS_KEPT: &[&str] = &["name", "description", "metadata"];

fn label(agent: AgentProfileAgentId) -> &'static str {
    AGENT_PROFILE_AGENT_LABELS[agent]
}

/// `when_to_use` and `when-to-use` are one key: case and `_`/`-` do not matter.
fn canonical_key(key: &str) -> String {
    key.to_lowercase().replace('_', "-")
}

/// What [`map_frontmatter`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedFrontmatter {
    pub frontmatter: Frontmatter,
    /// Keys left out because `to` does not use them, in their original spelling and order.
    pub dropped: Vec<String>,
}

/// `frontmatter` with its keys renamed to `to`'s spelling of the same field (`PROFILE_FRONTMATTER_FIELDS[to][kind]`) and every key `to` does
/// not use dropped; skills keep `name`, `description` and `metadata` regardless. Key order is kept; when two keys map to one field the first
/// wins and the other is dropped. Values are carried as they are.
pub fn map_frontmatter(frontmatter: &Frontmatter, kind: ProfileDocumentKind, to: AgentProfileAgentId) -> MappedFrontmatter {
    let by_canonical: IndexMap<String, &str> = PROFILE_FRONTMATTER_FIELDS[to][kind].iter().map(|field| (canonical_key(field.key), field.key)).collect();
    let mut out = Frontmatter::new();
    let mut dropped = Vec::new();
    for (key, value) in frontmatter {
        if value.is_undefined() {
            continue;
        }
        let target = if kind == ProfileDocumentKind::Skill && SKILL_KEYS_ALWAYS_KEPT.contains(&key.as_str()) {
            Some(key.as_str())
        } else {
            by_canonical.get(&canonical_key(key)).copied()
        };
        match target {
            Some(target) if !out.contains_key(target) => {
                out.insert(target.to_owned(), value.clone());
            }
            _ => dropped.push(key.clone()),
        }
    }
    MappedFrontmatter { frontmatter: out, dropped }
}

/// `frontmatter` with `name` set: it keeps its place in the block; a missing one leads it.
pub(crate) fn with_name(mut frontmatter: Frontmatter, name: &str) -> Frontmatter {
    if let Some(value) = frontmatter.get_mut("name") {
        *value = name.into();
    } else {
        frontmatter.shift_insert(0, "name".to_owned(), name.into());
    }
    frontmatter
}

/// The owner-facing note for dropped frontmatter keys, or nothing.
pub fn dropped_keys_note(dropped: &[String], to: AgentProfileAgentId) -> Vec<String> {
    if dropped.is_empty() { Vec::new() } else { vec![format!("Dropped frontmatter keys {} does not use: {}.", label(to), dropped.join(", "))] }
}

/// Grok's commands are flat files: `git/pr` → `git-pr`. Other agents keep the one folder level.
pub fn command_name_for(name: &str, to: AgentProfileAgentId) -> String {
    if to == AgentProfileAgentId::Grok { name.replace('/', "-") } else { name.to_owned() }
}

/// The skill a command becomes on Codex: `git/pr` → `git-pr`.
pub fn command_skill_name(name: &str) -> String {
    name.replace('/', "-")
}

/// What [`command_to_skill_document`] returns.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandSkillDocument {
    pub skill_name: String,
    pub frontmatter: Frontmatter,
    pub dropped: Vec<String>,
}

/// The `SKILL.md` document a command becomes on Codex: `{name, description}` (the command's description, else "Converted from the /<name>
/// command"), plus any `metadata`; every other key is reported in `dropped`.
pub fn command_to_skill_document(name: &str, frontmatter: &Frontmatter) -> CommandSkillDocument {
    let skill_name = command_skill_name(name);
    let description = match frontmatter.get("description").and_then(|description| description.as_str()) {
        Some(description) if !str16::trim(description).is_empty() => description.to_owned(),
        _ => format!("Converted from the /{name} command"),
    };
    let mut dropped = Vec::new();
    let mut out = Frontmatter::new();
    out.insert("name".to_owned(), skill_name.as_str().into());
    out.insert("description".to_owned(), description.into());
    for (key, value) in frontmatter {
        if value.is_undefined() || key == "description" || key == "name" {
            continue;
        }
        if key == "metadata" {
            out.insert(key.clone(), value.clone());
        } else {
            dropped.push(key.clone());
        }
    }
    CommandSkillDocument { skill_name, frontmatter: out, dropped }
}

/// The note on a command that became a Codex skill.
pub const CODEX_COMMAND_NOTE: &str = "Codex has no custom commands; imported as a skill.";

// Sync file helpers

fn make_temp_dir(temp_root: &str) -> rt::Result<String> {
    sync::mkdir(temp_root, MkdirOptions::RECURSIVE.mode(0o700))?;
    sync::mkdtemp(&join(&[temp_root, CONVERT_DIR_PREFIX]))
}

/// A directory being copied by [`copy_dir_contents_sync`].
struct CopyFrame {
    src: String,
    dest: String,
    /// Relative to the skill, as errors show it.
    rel: String,
    entries: std::vec::IntoIter<String>,
    /// Set on `dest` once its contents are in; the skill's own directory keeps the one it has.
    mode: Option<i64>,
}

impl CopyFrame {
    fn open(src: String, dest: String, rel: String, mode: Option<i64>) -> rt::Result<Self> {
        let mut entries = sync::readdir(&src)?;
        rt::sort::sort(&mut entries);
        Ok(Self { src, dest, rel, entries: entries.into_iter(), mode })
    }
}

/// Copies the directory `src` (followed when it is itself a symlink: the host symlinks shared skills in) into the existing, empty directory
/// `dest`, never following a symlink inside it: one is refused (`IMPORT_FAILED`). Depth first in name order, on its own stack: folders
/// nested thousands deep would overflow the thread's.
fn copy_dir_contents_sync(src: &str, dest: &str) -> rt::Result<()> {
    let mut stack = vec![CopyFrame::open(src.to_owned(), dest.to_owned(), String::new(), None)?];
    while let Some(frame) = stack.last_mut() {
        let Some(entry) = frame.entries.next() else {
            if let Some(mode) = frame.mode {
                sync::chmod(&frame.dest, mode)?;
            }
            stack.pop();
            continue;
        };
        let from = join(&[&frame.src, &entry]);
        let to = join(&[&frame.dest, &entry]);
        let shown = if frame.rel.is_empty() { entry } else { format!("{}/{entry}", frame.rel) };
        let st = sync::lstat(&from)?;
        if st.is_symbolic_link() {
            return Err(profile_errors::import_failed(format!("\"{shown}\" is a symlink; symlinks are not imported.")).into());
        }
        if st.is_directory() {
            sync::mkdir(&to, MkdirOptions::new().mode(0o700))?;
            stack.push(CopyFrame::open(from, to, shown, Some(st.mode & 0o777))?);
        } else if st.is_file() {
            sync::copy_file(&from, &to, constants::COPYFILE_EXCL)?;
            sync::chmod(&to, st.mode & 0o777)?;
        }
        // Sockets, FIFOs and devices are not part of a skill.
    }
    Ok(())
}

/// Writes `text` as the skill's `SKILL.md` into a new temp dir, after a copy of `src_dir` when given.
fn write_skill_copy(temp_root: &str, text: &str, src_dir: Option<&str>) -> rt::Result<String> {
    let dir = make_temp_dir(temp_root)?;
    let write = || -> rt::Result<()> {
        if let Some(src_dir) = src_dir {
            if !sync::stat(src_dir)?.is_directory() {
                return Err(profile_errors::invalid_item(format!("{src_dir} is not a skill directory.")).into());
            }
            copy_dir_contents_sync(src_dir, &dir)?;
            sync::rm(&join(&[&dir, SKILL_FILE]), RmOptions::FORCE)?;
        }
        sync::write_file_with(&join(&[&dir, SKILL_FILE]), text, WriteFileOptions::new().mode(0o644))
    };
    if let Err(error) = write() {
        sync::rm(&dir, RmOptions::RECURSIVE_FORCE)?;
        return Err(error);
    }
    Ok(dir)
}

fn read_skill_document(dir: &str, name: &str) -> rt::Result<MarkdownDocument> {
    let text = sync::read_file_to_string(&join(&[dir, SKILL_FILE]))
        .map_err(|error| profile_errors::invalid_item(format!("The skill \"{name}\" has no readable {SKILL_FILE} ({}).", error.message())))?;
    let document = parse_markdown_document(&text, FrontmatterYamlOptions::default())
        .map_err(|error| profile_errors::invalid_item(format!("The skill \"{name}\" has an invalid {SKILL_FILE}: {}", error.message())))?;
    Ok(document)
}

// Kinds

fn convert_skill(name: &str, dir: &str, to: AgentProfileAgentId, temp_root: &str) -> rt::Result<ProfileConversion> {
    assert_skill_name(name)?;
    let document = read_skill_document(dir, name)?;
    let mapped = map_frontmatter(&document.frontmatter, ProfileDocumentKind::Skill, to);
    let renamed = mapped.frontmatter.keys().any(|key| !document.frontmatter.contains_key(key));
    let name_changed = mapped.frontmatter.get("name").and_then(|name| name.as_str()) != Some(name);
    let notes = dropped_keys_note(&mapped.dropped, to);
    if mapped.dropped.is_empty() && !renamed && !name_changed {
        return Ok(ProfileConversion { item: PortableItem::Skill { name: name.to_owned(), dir: dir.to_owned() }, notes });
    }
    let frontmatter = if name_changed { with_name(mapped.frontmatter, name) } else { mapped.frontmatter };
    let text = serialize_markdown_document(&frontmatter, &document.body, FrontmatterYamlOptions::default())?;
    let dir = write_skill_copy(temp_root, &text, Some(dir))?;
    Ok(ProfileConversion { item: PortableItem::Skill { name: name.to_owned(), dir }, notes })
}

fn convert_command(name: &str, frontmatter: &Frontmatter, body: &str, to: AgentProfileAgentId, temp_root: &str) -> rt::Result<ProfileConversion> {
    assert_command_name(name)?;
    if to == AgentProfileAgentId::Codex {
        let skill = command_to_skill_document(name, frontmatter);
        assert_skill_name(&skill.skill_name)?;
        let text = serialize_markdown_document(&skill.frontmatter, body, FrontmatterYamlOptions::default())?;
        let dir = write_skill_copy(temp_root, &text, None)?;
        let mut notes = vec![CODEX_COMMAND_NOTE.to_owned()];
        notes.extend(dropped_keys_note(&skill.dropped, to));
        return Ok(ProfileConversion { item: PortableItem::Skill { name: skill.skill_name, dir }, notes });
    }
    let mut notes = Vec::new();
    let new_name = command_name_for(name, to);
    if new_name != name {
        notes.push(format!("{} commands are flat: \"{name}\" is imported as \"{new_name}\".", label(to)));
    }
    assert_command_name(&new_name)?;
    let mapped = map_frontmatter(frontmatter, ProfileDocumentKind::Command, to);
    notes.extend(dropped_keys_note(&mapped.dropped, to));
    Ok(ProfileConversion { item: PortableItem::Command { name: new_name, frontmatter: mapped.frontmatter, body: body.to_owned() }, notes })
}

fn positive_number(value: &Value) -> Option<f64> {
    rt::json::num(value).filter(|n| n.is_finite() && *n > 0.0)
}

/// The target's `advanced` extras from the source's (spec §6):
/// - `timeout` (ms: Claude, OpenCode) ↔ `tool_timeout_sec` (s: Codex, Grok): ms → s rounds UP, s → ms multiplies by 1000; same-unit agents
///   copy 1:1;
/// - every other key is kept when the target has a field of that name (`startup_timeout_sec`, `bearer_token_env_var`: Codex ↔ Grok) and
///   dropped with a note otherwise (`enabled_tools`, `disabled_tools`, `required` are Codex-only). Only keys are ever named in a note, never
///   values.
fn map_mcp_advanced(advanced: Option<&Map<String, Value>>, to: AgentProfileAgentId) -> (Map<String, Value>, Vec<String>) {
    let target_keys: IndexSet<&str> = MCP_ADVANCED_FIELDS[to].iter().map(|field| field.key).collect();
    let mut out = Map::new();
    let mut dropped: Vec<&str> = Vec::new();
    let mut notes = Vec::new();
    for (key, value) in advanced.into_iter().flatten() {
        let (target, value) = if key == "timeout" && !target_keys.contains("timeout") && target_keys.contains("tool_timeout_sec") {
            let Some(ms) = positive_number(value) else {
                dropped.push(key);
                continue;
            };
            let seconds = (ms / 1000.0).ceil();
            if seconds * 1000.0 != ms {
                notes.push(format!("The {} ms timeout was rounded up to {} s for {}.", num::to_string(ms), num::to_string(seconds), label(to)));
            }
            ("tool_timeout_sec", rt::json::number(seconds))
        } else if key == "tool_timeout_sec" && !target_keys.contains("tool_timeout_sec") && target_keys.contains("timeout") {
            let Some(seconds) = positive_number(value) else {
                dropped.push(key);
                continue;
            };
            ("timeout", rt::json::number(num::round(seconds * 1000.0)))
        } else if target_keys.contains(key.as_str()) {
            (key.as_str(), value.clone())
        } else {
            dropped.push(key);
            continue;
        };
        if out.contains_key(target) {
            dropped.push(key);
        } else {
            out.insert(target.to_owned(), value);
        }
    }
    if !dropped.is_empty() {
        notes.insert(0, format!("Dropped MCP settings {} does not use: {}.", label(to), dropped.join(", ")));
    }
    (out, notes)
}

fn convert_mcp(server: &PortableMcpServer, to: AgentProfileAgentId) -> rt::Result<ProfileConversion> {
    if !MCP_TRANSPORTS[to].contains(&server.transport) {
        let message = format!("{} does not support {} MCP servers, so \"{}\" cannot be copied there.", label(to), server.transport.as_str(), server.name);
        return Err(profile_errors::invalid_item(message).into());
    }
    assert_mcp_server_name(&server.name)?;
    let (advanced, notes) = map_mcp_advanced(server.advanced.as_ref(), to);
    let server = PortableMcpServer { advanced: (!advanced.is_empty()).then_some(advanced), ..server.clone() };
    Ok(ProfileConversion { item: PortableItem::Mcp { server }, notes })
}

/// A converter whose skill copies go under `temp_root` (see the module header for who removes them).
pub fn create_profile_converter(options: ProfileConverterOptions) -> ProfileConverter {
    Rc::new(move |item, from, to| {
        if from == to {
            return Ok(ProfileConversion { item: item.clone(), notes: Vec::new() });
        }
        match item {
            PortableItem::Skill { name, dir } => convert_skill(name, dir, to, &options.temp_root),
            PortableItem::Command { name, frontmatter, body } => convert_command(name, frontmatter, body, to, &options.temp_root),
            PortableItem::Mcp { server } => convert_mcp(server, to),
        }
    })
}

#[cfg(test)]
#[path = "convert_test.rs"]
mod convert_test;
