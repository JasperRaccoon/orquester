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
use rt::string_enum;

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
    todo!()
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
    todo!()
}
