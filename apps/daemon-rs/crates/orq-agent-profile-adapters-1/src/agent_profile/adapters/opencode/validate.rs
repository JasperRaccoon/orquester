//! Port of apps/daemon/src/agent-profile/adapters/opencode/validate.ts
//!
//! What OpenCode 1.18 refuses, checked before anything is written.
//!
//! Commands: a `commands/*.md` whose frontmatter does not decode against `{template, description?, agent?, model?, variant?, subtask?}` THROWS
//! while OpenCode loads its config (every session loses the whole config), so the known keys are type-checked strictly (a YAML `null` counts as
//! wrong), and a draft may only set those keys. Keys already on disk that OpenCode ignores are left alone.
//!
//! Plugins: a `plugin[]` spec is an npm package spec, or a file the daemon user owns (an absolute path or a `file://` URL).
//!
//! Frontmatters are YAML values here, not JSON: a YAML 1.1 date must be told from a text.
use orq_agent_profile_infra_2::agent_profile::infra::Frontmatter;

/// A command setting's type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldType {
    String,
    Boolean,
}

/// A command's settings besides its template (body), with their types.
const COMMAND_FIELDS: &[(&str, FieldType)] = &[
    ("description", FieldType::String),
    ("agent", FieldType::String),
    ("model", FieldType::String),
    ("variant", FieldType::String),
    ("subtask", FieldType::Boolean),
];

/// A draft may set only OpenCode's command keys (`null` removes any key). Fails with `INVALID_ITEM`; TS answers the frontmatter it was given.
pub fn check_command_draft_frontmatter(frontmatter: &Frontmatter) -> rt::Result<()> {
    todo!()
}

/// The frontmatter about to be written: every command key OpenCode reads has the right type. Fails with `INVALID_ITEM`.
pub fn check_command_frontmatter(frontmatter: &Frontmatter) -> rt::Result<()> {
    todo!()
}

/// How OpenCode treats a spec: a path (`file://`, `.`-relative or absolute) or an npm package.
pub fn is_path_spec(spec: &str) -> bool {
    spec.starts_with("file://") || spec.starts_with('.') || spec.starts_with('/')
}

/// The package a spec names (OpenCode keeps the last of a package listed twice); a path spec is its own key.
pub fn plugin_package_key(spec: &str) -> &str {
    todo!()
}

/// The version part of an npm spec (`pkg@1.2.3` → `1.2.3`).
pub fn plugin_spec_version(spec: &str) -> Option<&str> {
    todo!()
}

/// Checks a spec the owner typed and answers it trimmed. A path must exist and resolve inside the daemon user's `home` (so a plugin cannot be
/// pointed at another user's file); a relative path is refused: it would resolve against the config folder.
pub async fn check_plugin_spec(spec: &str, home: &str) -> rt::Result<String> {
    todo!()
}
