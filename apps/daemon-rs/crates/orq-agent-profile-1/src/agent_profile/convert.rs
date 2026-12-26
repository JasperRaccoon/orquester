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
use orq_agent_profile_infra_1::agent_profile::adapters::types::PortableItem;
use orq_agent_profile_infra_2::agent_profile::infra::Frontmatter;
use orq_api_5::api_pkg::agent_profile::{AgentProfileAgentId, ProfileDocumentKind};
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
    todo!()
}

/// The owner-facing note for dropped frontmatter keys, or nothing.
pub fn dropped_keys_note(dropped: &[String], to: AgentProfileAgentId) -> Vec<String> {
    todo!()
}

/// Grok's commands are flat files: `git/pr` → `git-pr`. Other agents keep the one folder level.
pub fn command_name_for(name: &str, to: AgentProfileAgentId) -> String {
    todo!()
}

/// The skill a command becomes on Codex: `git/pr` → `git-pr`.
pub fn command_skill_name(name: &str) -> String {
    todo!()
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
    todo!()
}

/// The note on a command that became a Codex skill.
pub const CODEX_COMMAND_NOTE: &str = "Codex has no custom commands; imported as a skill.";

/// A converter whose skill copies go under `temp_root` (see the module header for who removes them).
pub fn create_profile_converter(options: ProfileConverterOptions) -> ProfileConverter {
    todo!()
}
