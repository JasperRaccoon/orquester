//! Port of apps/daemon/src/agent-profile/infra/names.ts
//!
//! Name and path guards. Every name that becomes a file or directory name passes one of these before anything is written; a
//! refusal is a 400 the panel shows as it is.
use crate::agent_profile::adapters::types::KeepBothTaken;
use crate::agent_profile::errors::profile_errors;
use indexmap::IndexSet;
use orq_api_5::api_pkg::{PROFILE_MCP_NAME_MAX, PROFILE_SKILL_NAME_MAX, ProfileCopyableKind};
use orq_config_3::config_pkg::fs::{FsSandboxError, assert_inside_fs_root};

pub use orq_api_5::api_pkg::{is_valid_command_name, is_valid_mcp_server_name, is_valid_skill_name};

/// A name `Object.prototype` has: JavaScript's `key in object` finds it in every object.
pub fn is_inherited_key(key: &str) -> bool {
    matches!(
        key,
        "constructor"
            | "__defineGetter__"
            | "__defineSetter__"
            | "hasOwnProperty"
            | "__lookupGetter__"
            | "__lookupSetter__"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toString"
            | "valueOf"
            | "__proto__"
            | "toLocaleString"
    )
}

/// The first of `name-2`, `name-3`, … that is not `taken`.
pub fn unique_name(name: &str, mut taken: impl FnMut(&str) -> bool) -> String {
    let mut n = 2;
    loop {
        let candidate = format!("{name}-{n}");
        if !taken(&candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// [`unique_name`] with an asynchronous check, whose failure is passed on.
pub async fn unique_name_async(name: &str, mut taken: impl AsyncFnMut(&str) -> rt::Result<bool>) -> rt::Result<String> {
    let mut n = 2;
    loop {
        let candidate = format!("{name}-{n}");
        if !taken(&candidate).await? {
            return Ok(candidate);
        }
        n += 1;
    }
}

/// `INVALID_NAME` unless `name` is a valid skill name (lowercase words joined by `-`, ≤ 64).
pub fn assert_skill_name(name: &str) -> rt::Result<()> {
    if !is_valid_skill_name(name) {
        return Err(profile_errors::invalid_name(format!(
            "\"{name}\" is not a valid skill name: use lowercase letters, digits and single hyphens, at most {PROFILE_SKILL_NAME_MAX} characters."
        ))
        .into());
    }
    Ok(())
}

/// `INVALID_NAME` unless `name` is a valid command path (`review` or `git/pr`).
pub fn assert_command_name(name: &str) -> rt::Result<()> {
    if !is_valid_command_name(name) {
        return Err(profile_errors::invalid_name(format!(
            "\"{name}\" is not a valid command name: use lowercase letters, digits and single hyphens, with at most one \"/\" folder level."
        ))
        .into());
    }
    Ok(())
}

/// `INVALID_NAME` unless `name` is a valid MCP server name (Grok's rule, the strictest).
pub fn assert_mcp_server_name(name: &str) -> rt::Result<()> {
    if !is_valid_mcp_server_name(name) {
        return Err(profile_errors::invalid_name(format!(
            "\"{name}\" is not a valid MCP server name: start with a letter or \"_\", then letters, digits, \"_\" or \"-\", not ending in \"_\", at most {PROFILE_MCP_NAME_MAX} characters."
        ))
        .into());
    }
    Ok(())
}

/// `INVALID_NAME` unless `name` is safe as ONE path segment: not empty, no `/`, `\`, NUL or `..`, and no leading `.` (which would also
/// hide it from every scan). The last line of defence for any name that is joined onto a path.
pub fn assert_safe_segment(name: &str) -> rt::Result<()> {
    let problem = if name.is_empty() {
        "it is empty"
    } else if name.contains(['/', '\\']) {
        "it contains a path separator"
    } else if name.contains('\0') {
        "it contains a NUL byte"
    } else if name.contains("..") {
        "it contains \"..\""
    } else if name.starts_with('.') {
        "it starts with \".\""
    } else {
        return Ok(());
    };
    Err(profile_errors::invalid_name(format!("\"{}\" cannot be used as a file name: {problem}.", name.replace('\0', "\\0"))).into())
}

/// Resolves `candidate_path` through every symlink (the deepest existing ancestor for a path that does not exist yet) and fails with
/// `INVALID_REQUEST` unless it lands inside `root`'s realpath. Answers the resolved path.
///
/// For paths that come from outside (an import tree, an upload, a scan ref). Do not use it on a skill directory the host symlinks elsewhere
/// on purpose: a name-derived path is guarded by [`assert_safe_segment`] instead.
pub async fn assert_inside(root: &str, candidate_path: &str) -> rt::Result<String> {
    assert_inside_fs_root(root, candidate_path).await.map_err(|error| {
        if error.is::<FsSandboxError>() { profile_errors::invalid(format!("{candidate_path} is outside {root}.")).into() } else { error }
    })
}

/// What [`keep_both_taken_sets`] answers: one mutable set per kind.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct KeepBothTakenSets {
    pub mcp: IndexSet<String>,
    pub skill: IndexSet<String>,
    pub command: IndexSet<String>,
}
impl KeepBothTakenSets {
    /// `sets[kind]`.
    pub fn get(&self, kind: ProfileCopyableKind) -> &IndexSet<String> {
        match kind {
            ProfileCopyableKind::Mcp => &self.mcp,
            ProfileCopyableKind::Skill => &self.skill,
            ProfileCopyableKind::Command => &self.command,
        }
    }
    /// `sets[kind]`, to add to.
    pub fn get_mut(&mut self, kind: ProfileCopyableKind) -> &mut IndexSet<String> {
        match kind {
            ProfileCopyableKind::Mcp => &mut self.mcp,
            ProfileCopyableKind::Skill => &mut self.skill,
            ProfileCopyableKind::Command => &mut self.command,
        }
    }
}

/// `keep_both_names`' claimed names as one mutable set per kind (each name a request is given joins its set).
pub fn keep_both_taken_sets(also_taken: Option<&KeepBothTaken>) -> KeepBothTakenSets {
    let set = |names: &[String]| names.iter().cloned().collect();
    also_taken.map_or_else(KeepBothTakenSets::default, |taken| KeepBothTakenSets {
        mcp: set(&taken.mcp),
        skill: set(&taken.skill),
        command: set(&taken.command),
    })
}

#[cfg(test)]
#[path = "names_test.rs"]
mod names_test;
