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
use orq_agent_profile_infra_1::agent_profile::errors::{AgentProfileError, profile_errors};
use orq_agent_profile_infra_2::agent_profile::infra::{Frontmatter, assert_inside};
use rt::{Regex, fs, str16};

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

fn command_field(key: &str) -> Option<FieldType> {
    COMMAND_FIELDS.iter().find(|(name, _)| *name == key).map(|(_, field_type)| *field_type)
}

/// `provider/model`, as OpenCode parses a command's model.
fn model_pattern() -> &'static Regex {
    rt::re!(r"^[^/\s#]+\/[^\s#]+$")
}

/// Checks the command key's value in `frontmatter`, if it is there.
fn check_field(frontmatter: &Frontmatter, key: &str, field_type: FieldType, from_draft: bool) -> Result<(), AgentProfileError> {
    let Some(value) = frontmatter.get(key) else { return Ok(()) };
    let (matches, expected) = match field_type {
        FieldType::String => (value.as_str().is_some(), "text value"),
        FieldType::Boolean => (value.as_bool().is_some(), "true/false value"),
    };
    if !matches {
        let empty = if value.is_null() { " (it is empty)" } else { "" };
        return Err(profile_errors::invalid_item(format!(
            "The command's \"{key}\" must be a {expected}{empty}: OpenCode stops loading its whole config over a command it cannot read."
        )));
    }
    if from_draft && key == "model" && !value.as_str().is_some_and(|model| model_pattern().test(model)) {
        return Err(profile_errors::invalid_item(
            "The command's model must be written as provider/model (e.g. \"anthropic/claude-sonnet-4\").",
        ));
    }
    Ok(())
}

/// A draft may set only OpenCode's command keys (`null` removes any key). Fails with `INVALID_ITEM`; TS answers the frontmatter it was given.
pub fn check_command_draft_frontmatter(frontmatter: &Frontmatter) -> rt::Result<()> {
    for (key, value) in frontmatter {
        if value.is_nullish() {
            continue;
        }
        let Some(field_type) = command_field(key) else {
            let known = COMMAND_FIELDS.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
            return Err(profile_errors::invalid_item(format!("OpenCode commands have no \"{key}\" setting; use {known}.")).into());
        };
        check_field(frontmatter, key, field_type, true)?;
    }
    Ok(())
}

/// The frontmatter about to be written: every command key OpenCode reads has the right type. Fails with `INVALID_ITEM`.
pub fn check_command_frontmatter(frontmatter: &Frontmatter) -> rt::Result<()> {
    for key in frontmatter.keys() {
        if key == "template" {
            return Err(profile_errors::invalid_item("A command file has no \"template\" setting: the body is the template.").into());
        }
        if let Some(field_type) = command_field(key) {
            check_field(frontmatter, key, field_type, false)?;
        }
    }
    Ok(())
}

// Plugin specs

/// An npm package name, then optionally `@<version, range or tag>`.
fn npm_spec() -> &'static Regex {
    rt::re!(r"^(@[a-z0-9][a-z0-9._~-]*\/)?[a-z0-9][a-z0-9._~-]*(@[^\s@]+)?$")
}

/// How OpenCode treats a spec: a path (`file://`, `.`-relative or absolute) or an npm package.
pub fn is_path_spec(spec: &str) -> bool {
    spec.starts_with("file://") || spec.starts_with('.') || spec.starts_with('/')
}

/// The package and version parts of an npm spec: around its `@`, a scope's own aside.
fn split_npm_spec(spec: &str) -> Option<(&str, &str)> {
    let from = usize::from(spec.starts_with('@'));
    let at = from + spec[from..].find('@')?;
    Some((&spec[..at], &spec[at + 1..]))
}

/// The package a spec names (OpenCode keeps the last of a package listed twice); a path spec is its own key.
pub fn plugin_package_key(spec: &str) -> &str {
    if is_path_spec(spec) {
        return spec;
    }
    split_npm_spec(spec).map_or(spec, |(package, _)| package)
}

/// The version part of an npm spec (`pkg@1.2.3` → `1.2.3`).
pub fn plugin_spec_version(spec: &str) -> Option<&str> {
    if is_path_spec(spec) {
        return None;
    }
    split_npm_spec(spec).map(|(_, version)| version)
}

/// Checks a spec the owner typed and answers it trimmed. A path must exist and resolve inside the daemon user's `home` (so a plugin cannot be
/// pointed at another user's file); a relative path is refused: it would resolve against the config folder.
pub async fn check_plugin_spec(spec: &str, home: &str) -> rt::Result<String> {
    let refuse = |message: String| Err(profile_errors::invalid_item(message).into());
    let value = str16::trim(spec);
    if value.is_empty() {
        return refuse("Enter an npm package (name or name@version) or the absolute path of a plugin file.".to_owned());
    }
    if !is_path_spec(value) {
        if str16::len(value) > 214 + 64 || !npm_spec().test(value) {
            return refuse(format!("\"{value}\" is not an npm package spec (name or name@version)."));
        }
        return Ok(value.to_owned());
    }
    if value.starts_with('.') {
        return refuse("Use the plugin's absolute path, not a relative one.".to_owned());
    }
    let path = if value.starts_with("file://") {
        let Ok(path) = rt::url::file_url_to_path(value) else {
            return refuse(format!("\"{value}\" is not a valid file URL."));
        };
        path
    } else {
        value.to_owned()
    };
    let is_file = match fs::stat(&path).await {
        Ok(st) if st.is_file() => true,
        Ok(st) if st.is_directory() => false,
        _ => return refuse(format!("{path} does not exist.")),
    };
    assert_inside(home, &path).await?;
    if is_file && !rt::re!(r"\.(m?js|ts)$").test(&path) {
        return refuse("A plugin file must be a .js or .ts file.".to_owned());
    }
    Ok(value.to_owned())
}
