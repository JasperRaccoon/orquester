//! Port of apps/daemon/src/agent-profile/adapters/grok/toml-patch.test.ts
use super::{TomlEdit, TomlValue, edit_toml, get_toml_path, parse_toml};
use rt::json::Value;
use serde_json::json;

/// Shaped like this host's real `~/.grok/config.toml`, plus comments and an MCP server.
const HOST_CONFIG: &str = r#"# Grok config — hand-edited notes survive every edit
[cli]
installer = "npm"
auto_update = true

[marketplace]
default_skills_installs_purged = true
official_marketplace_auto_installed = true

  [[marketplace.sources]]
  name = "xAI Official"
  git = "https://github.com/xai-org/plugin-marketplace.git"

[ui]
max_thoughts_width = 120
permission_mode = "always-approve"

# Claude's hooks would double-report status: keep them off.
[compat.claude]
hooks = false

[plugins]
enabled = [
  "superpowers",
  "hookify", # the rule writer
  "feature-dev",
  "lua-lsp"
]

# Serena, for symbol search
[mcp_servers.serena]
command = "serena"
args = ["start-mcp-server"]
env = { SERENA_TOKEN = "redacted-token" }

[mcp_servers.jira]
command = "node"

[mcp_servers.jira.env]
JIRA_API_TOKEN = "redacted"
"#;

const COMPAT_BLOCK: &str = "# Claude's hooks would double-report status: keep them off.\n[compat.claude]\nhooks = false\n";

fn json_of(text: &str, key: &str) -> Option<Value> {
    parse_toml(text).unwrap().get(key).map(|value| value.to_json().unwrap())
}

/// deletes a table with its sub-tables and leaves the rest byte-for-byte
#[test]
fn deletes_a_table_with_its_sub_tables_and_leaves_the_rest() {
    let path = ["mcp_servers", "jira"];
    let out = edit_toml(HOST_CONFIG, &[TomlEdit::delete(&path)]).unwrap();
    assert_eq!(get_toml_path(&parse_toml(&out).unwrap(), &path), None);
    assert!(out.contains("[mcp_servers.serena]"));
    assert!(!out.contains("JIRA_API_TOKEN"));
    assert!(out.contains(COMPAT_BLOCK));
}

/// adds a server when mcp_servers is an inline table
#[test]
fn adds_a_server_when_mcp_servers_is_an_inline_table() {
    let text = "mcp_servers = { a = { command = \"x\" } }\n";
    let out = edit_toml(text, &[TomlEdit::set(&["mcp_servers", "b"], TomlValue::from(json!({ "command": "y" })))]).unwrap();
    assert_eq!(json_of(&out, "mcp_servers"), Some(json!({ "a": { "command": "x" }, "b": { "command": "y" } })));
}

/// edits the trailing-comma arrays Grok's own CLI writes
#[test]
fn edits_the_trailing_comma_arrays_groks_own_cli_writes() {
    let grok_written = "disabled_mcp_servers = [\n    \"own-srv\",\n    \"claude-srv\",\n]\n\n[cli]\nauto_update = false\n";
    let path = ["disabled_mcp_servers"];
    let out = edit_toml(grok_written, &[TomlEdit::set(&path, vec!["own-srv"])]).unwrap();
    assert_eq!(json_of(&out, path[0]), Some(json!(["own-srv"])));
    assert!(out.ends_with("[cli]\nauto_update = false\n"));
    let removed = edit_toml(grok_written, &[TomlEdit::delete(&path)]).unwrap();
    assert_eq!(json_of(&removed, path[0]), None);
}

/// refuses to set below a value that is not a table
#[test]
fn refuses_to_set_below_a_value_that_is_not_a_table() {
    let error = edit_toml(HOST_CONFIG, &[TomlEdit::set(&["cli", "installer", "x"], 1)]).unwrap_err();
    assert_eq!(error.message(), "cli.installer.x: installer is not a table.");
}

/// Not in the TS suite: a table path of thousands of keys is refused as V8 refuses it, never a stack overflow; the longest one allowed
/// still edits.
#[test]
fn a_table_nested_thousands_deep_is_refused() {
    let table = |keys: usize| format!("[{}]\nx = 1\n", vec!["a"; keys].join("."));
    let error = parse_toml(&table(20_000)).unwrap_err();
    assert_eq!((error.name(), error.message()), ("RangeError", "Maximum call stack size exceeded"));
    let out = edit_toml(&table(399), &[TomlEdit::set(&["z"], 1)]).unwrap();
    assert_eq!(out, format!("z = 1\n\n{}", table(399)));
}
