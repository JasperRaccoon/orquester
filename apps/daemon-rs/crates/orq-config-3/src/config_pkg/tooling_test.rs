//! Port of packages/config/src/tooling.test.ts
use crate::config_pkg::{
    BoxToolingArchiveKey, ToolingOs, append_node_require_option, box_tool_version_dir, box_tooling_archive_path, box_tooling_plugin_dir, tooling_join_path,
};
use rt::process::{SpawnSyncOptions, node_path, spawn_sync};

/// box tooling paths follow the target's separators
#[test]
fn box_tooling_paths_follow_the_target_separators() {
    let version_dir = box_tool_version_dir(ToolingOs::Linux, "/var/lib/orq-agent", "tsrs", "0.16.0");
    assert_eq!(version_dir, "/var/lib/orq-agent/tooling/tsrs/versions/0.16.0");
    assert_eq!(box_tool_version_dir(ToolingOs::Win32, r"C:\orq\agent", "tsc-rs", "0.7.0"), r"C:\orq\agent\tooling\tsc-rs\versions\0.7.0");
    assert_eq!(box_tooling_plugin_dir(ToolingOs::Darwin, "/Users/me/.orq-agent/", "ts-rust"), "/Users/me/.orq-agent/tooling/ts-rust");
    assert_eq!(tooling_join_path(ToolingOs::Win32, &[r"C:\", "orq", "a/b"]), r"C:\orq\a\b");
    assert_eq!(tooling_join_path(ToolingOs::Linux, &["/", "tmp"]), "/tmp");
    let archive = |tool: &str, version: &str, os: &str, arch: &str, libc: Option<&str>| {
        let key = BoxToolingArchiveKey { tool: tool.into(), version: version.into(), os: os.into(), arch: arch.into(), libc: libc.map(Into::into) };
        box_tooling_archive_path("/base", &key)
    };
    assert_eq!(archive("tsrs", "0.16.0", "linux", "arm64", Some("musl")), "/base/daemon/boxes/tooling-cache/tsrs/0.16.0/linux-arm64-musl.tgz");
    assert_eq!(archive("tsc-rs", "0.7.0", "win32", "x64", None), "/base/daemon/boxes/tooling-cache/tsc-rs/0.7.0/win32-x64.tgz");
}

/// Node loads preloads with backslashes, spaces and quotes while preserving existing options
#[test]
fn node_loads_preloads_with_backslashes_spaces_and_quotes() {
    let dir = rt::testing::temp_dir("orq-tooling-node-options-");
    let mut options = r#"--title "a b""#.to_owned();
    for (index, name) in [r"C:\orq\preload.cjs", r"C:\Program Files\preload.cjs", r#"C:\odd "quoted" dir\preload.cjs"#, r"C:\trailing\"].iter().enumerate() {
        let file = dir.write(name, format!("process.stdout.write(\"preloaded {index}\\n\");\n"));
        options = append_node_require_option(Some(&options), &file);
    }
    let env = [("NODE_OPTIONS".to_owned(), options)].into_iter().collect();
    let result = spawn_sync(&node_path(), &["-e", r#"process.stdout.write(process.title + "\n")"#], SpawnSyncOptions { env: Some(env), ..Default::default() });
    let result = result.unwrap();
    assert_eq!(result.status, Some(0), "{}", result.stderr_text());
    assert_eq!(result.stderr_text(), "");
    assert_eq!(result.stdout_text(), "preloaded 0\npreloaded 1\npreloaded 2\npreloaded 3\na b\n");
}

/// requiring the same file twice adds it once
#[test]
fn requiring_the_same_file_twice_adds_it_once() {
    let once = append_node_require_option(None, "/a.cjs");
    assert_eq!(append_node_require_option(Some(&once), "/a.cjs"), r#"--require "/a.cjs""#);
}
