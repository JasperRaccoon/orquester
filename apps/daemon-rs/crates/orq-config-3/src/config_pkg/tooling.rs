//! Port of packages/config/src/tooling.ts
//!
//! Per-target tooling paths and Node preload options. A box may run another OS than the daemon, so the target OS is always an argument.
//!
//! Box layout under `orq-agent`'s data dir (`BoxSysInfo.dataDir`, space-free on every OS: `C:\orq\agent` on Windows):
//!
//!   tooling/<tool>/versions/<version>/   one verified, smoke-tested release of a tool
//!   tooling/<tool>/.tmp/                 upload and extract staging
//!   tooling/<pluginId>/                  the plugin's own files (preload, state file)
//!
//! The host cache of verified archives is `box_tooling_archive_path`.
use rt::{json, re, str16, string_enum};

string_enum! {
    /// The operating systems a session can target (Node's `process.platform` names).
    pub enum ToolingOs {
        Linux = "linux",
        Darwin = "darwin",
        Win32 = "win32",
    }
}

/// `\` on Windows, `/` elsewhere.
pub fn tooling_path_separator(os: ToolingOs) -> &'static str {
    if os == ToolingOs::Win32 { "\\" } else { "/" }
}

/// Join path segments with `os`'s separator. Separators at the joins collapse; on Windows a `/` inside a segment becomes `\`. No `..`
/// resolution: callers pass absolute bases and plain names.
pub fn tooling_join_path(os: ToolingOs, segments: &[&str]) -> String {
    let separator = tooling_path_separator(os);
    let part = |segment: &&str| if os == ToolingOs::Win32 { segment.replace('/', "\\") } else { (*segment).to_owned() };
    let parts: Vec<String> = segments.iter().filter(|segment| !segment.is_empty()).map(part).collect();
    let Some((first, rest)) = parts.split_first() else {
        return String::new();
    };
    // A bare root ("/", "C:\") keeps its separator.
    let is_root = first == separator || re!(r"^[A-Za-z]:\\$").test(first);
    let head = if is_root { first } else { first.trim_end_matches(separator) };
    let tail: Vec<&str> = rest.iter().map(|segment| segment.trim_start_matches(separator).trim_end_matches(separator)).filter(|segment| !segment.is_empty()).collect();
    let tail = tail.join(separator);
    if tail.is_empty() {
        return head.to_owned();
    }
    if head.ends_with(separator) { format!("{head}{tail}") } else { format!("{head}{separator}{tail}") }
}

/// `<dataDir>/tooling`: every plugin's tooling in a box.
pub fn box_tooling_dir(os: ToolingOs, data_dir: &str) -> String {
    tooling_join_path(os, &[data_dir, "tooling"])
}

/// `<dataDir>/tooling/<tool>`: one tool's versions/ and .tmp/.
pub fn box_tool_dir(os: ToolingOs, data_dir: &str, tool: &str) -> String {
    tooling_join_path(os, &[&box_tooling_dir(os, data_dir), tool])
}

/// `<dataDir>/tooling/<tool>/versions/<version>`: one installed release.
pub fn box_tool_version_dir(os: ToolingOs, data_dir: &str, tool: &str, version: &str) -> String {
    tooling_join_path(os, &[&box_tool_dir(os, data_dir, tool), "versions", version])
}

/// `<dataDir>/tooling/<pluginId>`: a plugin's preload and state file in a box.
pub fn box_tooling_plugin_dir(os: ToolingOs, data_dir: &str, plugin_id: &str) -> String {
    tooling_join_path(os, &[&box_tooling_dir(os, data_dir), plugin_id])
}

/// Append `--require "<preloadPath>"` to an existing NODE_OPTIONS value, keeping whatever the user already set. A value that already requires
/// the preload is returned unchanged. The path is quoted JSON-style, which is what Node's NODE_OPTIONS parser reads: inside quotes each
/// backslash escapes the next character, so Windows paths need doubled backslashes.
pub fn append_node_require_option(existing: Option<&str>, preload_path: &str) -> String {
    let option = format!("--require {}", json::quote(preload_path));
    let current = str16::trim(existing.unwrap_or_default());
    if current.contains(&option) {
        return current.to_owned();
    }
    if current.is_empty() { option } else { format!("{current} {option}") }
}

#[cfg(test)]
#[path = "tooling_test.rs"]
mod tooling_test;
