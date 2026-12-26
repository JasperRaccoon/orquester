//! Port of apps/daemon/src/agent-isolation/claude-names.test.ts
//!
//! Claude names (as observed on Claude Code 2.1.285).
use super::{
    Doc, claude_command_names_in, claude_installed_plugin_ids, claude_plugin_entry_ids, claude_plugin_name_of, claude_plugin_skill_name,
    claude_project_entry_names, claude_project_mcp_servers, claude_skill_names_in, is_valid_claude_plugin_name,
};
use rt::fs::sync;
use rt::json::{Value, stringify};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

fn root() -> TempDir {
    temp_dir("orq-claude-names-")
}

fn skill(name: Option<&str>) -> String {
    let name = name.map(|name| format!("name: {name}\n")).unwrap_or_default();
    format!("---\n{name}description: d\n---\nbody\n")
}

fn doc(value: Value) -> Doc {
    value.as_object().cloned().unwrap()
}

/// a skill is its directory — the frontmatter name is display only; symlinked skill dirs count
#[rt::test]
async fn a_skill_is_its_directory_and_symlinked_skill_dirs_count() {
    let dir = root();
    dir.write("skills/a/SKILL.md", skill(None));
    dir.write("skills/dir-name/SKILL.md", skill(Some("front-name")));
    dir.write("skills/no-skill/README.md", "x");
    dir.write("elsewhere/linked/SKILL.md", skill(Some("linked")));
    sync::symlink(&dir.join("elsewhere/linked"), &dir.join("skills/link")).unwrap();
    // Probed on 2.1.307: `skills: ["dir-name"]` keeps that skill, `skills: ["front-name"]` hides it.
    assert_eq!(claude_skill_names_in(&dir.join("skills"), None).await, ["a", "dir-name", "link"]);
    assert_eq!(claude_skill_names_in(&dir.join("missing"), None).await, [""; 0]);
}

/// a command is its path below the root, joined by `:`
#[rt::test]
async fn a_command_is_its_path_below_the_root() {
    let dir = root();
    dir.write("commands/review.md", "x");
    dir.write("commands/git/pr.md", "x");
    dir.write("commands/git/deep/x.md", "x");
    dir.write("commands/notes.txt", "x");
    assert_eq!(claude_command_names_in(&dir.join("commands"), None, None).await, ["git:deep:x", "git:pr", "review"]);
}

/// plugin ids: commands then skills; manifest skills add to skills/, manifest commands replace commands/
#[rt::test]
async fn plugin_ids_commands_then_skills_and_what_the_manifest_adds_or_replaces() {
    let parent = root();
    let dir = parent.join("plugin");
    parent.write("plugin/skills/s1/SKILL.md", skill(None));
    parent.write("plugin/commands/c1.md", "x");
    assert_eq!(claude_plugin_entry_ids(&dir, "pl", None).await, ["pl:c1", "pl:s1"]);

    parent.write("plugin/extra-skills/s2/SKILL.md", skill(Some("s2")));
    parent.write("plugin/one-skill/SKILL.md", skill(Some("solo")));
    parent.write("plugin/custom/sub/c2.md", "x");
    parent.write("plugin/single.md", "x");
    parent.write("outside.md", "outside");
    let absolute = parent.write("plugin/absolute.md", "absolute");
    let manifest = doc(json!({
        "skills": ["./extra-skills/", "./one-skill"],
        "commands": ["./custom/", "./single.md", "../outside.md", absolute]
    }));
    assert_eq!(
        claude_plugin_entry_ids(&dir, "pl", Some(&manifest)).await,
        ["pl:sub:c2", "pl:single", "pl:s1", "pl:s2", "pl:solo"]
    );
}

/// plugin skill ids are the loader's: folder names sanitised, a single SKILL.md by its frontmatter name
#[rt::test]
async fn plugin_skill_ids_are_the_loaders() {
    let dir = root();
    dir.write("skills/my.folder/SKILL.md", skill(Some("front-name")));
    dir.write("skills/with space/SKILL.md", skill(None));
    dir.write("one/SKILL.md", skill(Some("dot.plug:So Lo")));
    assert_eq!(
        claude_plugin_entry_ids(&dir, "dot.plug", Some(&doc(json!({ "skills": ["./one"] })))).await,
        ["dot.plug:my-folder", "dot.plug:with-space", "dot.plug:So-Lo"]
    );
    // A plugin that is itself one skill, declaring none, is named by its directory.
    dir.write("solo-plugin/SKILL.md", skill(None));
    assert_eq!(claude_plugin_entry_ids(&dir.join("solo-plugin"), "item-1", Some(&Doc::new())).await, ["item-1:solo-plugin"]);
}

/// one naming for a plugin and its skills, dotted plugin names included
#[rt::test]
async fn one_naming_for_a_plugin_and_its_skills() {
    assert_eq!(claude_plugin_skill_name("dot.plug", "my.folder", None), "dot.plug:my-folder");
    assert_eq!(claude_plugin_skill_name("p", "dir", Some("p:Named")), "p:Named");
    assert_eq!(claude_plugin_skill_name("p", "dir", Some("  ")), "p:dir");
    let name_of = |manifest: Value| claude_plugin_name_of(Some(&doc(manifest)), "item-1");
    assert_eq!(name_of(json!({ "name": "dot.plug" })).as_deref(), Some("dot.plug"));
    assert_eq!(name_of(json!({})).as_deref(), Some("item-1"), "no manifest name: the directory's");
    assert_eq!(claude_plugin_name_of(None, "item-1").as_deref(), Some("item-1"));
    assert_eq!(name_of(json!({ "name": 3 })).as_deref(), Some("item-1"));
    assert_eq!(name_of(json!({ "name": "bad name" })), None, "the CLI refuses it");
    for bad in ["", "a@b", "a:b", "a/b", "a\\b", "a\u{200b}b"] {
        assert!(!is_valid_claude_plugin_name(bad), "{bad:?}");
    }
    for good in ["toolbox", "my.plugin", "A_b-1", "plüg"] {
        assert!(is_valid_claude_plugin_name(good), "{good:?}");
    }
}

/// project entries: `.claude/` of the cwd and its ancestors, stopping below the home
#[rt::test]
async fn project_entries_of_the_cwd_and_its_ancestors_below_the_home() {
    let dir = root();
    dir.write("home/.claude/skills/user-skill/SKILL.md", skill(None));
    dir.write("home/work/.claude/commands/above.md", "x");
    dir.write("home/work/proj/.claude/skills/proj-skill/SKILL.md", skill(None));
    dir.write("home/work/proj/.claude/commands/git/x.md", "x");
    let sub = dir.join("home/work/proj/sub");
    sync::mkdir(&sub, rt::fs::MkdirOptions::RECURSIVE).unwrap();
    assert_eq!(claude_project_entry_names(&sub, &dir.join("home"), None).await, ["git:x", "proj-skill", "above"]);
}

/// project MCP: every `.mcp.json` from the cwd up, the nearest definition winning
#[rt::test]
async fn project_mcp_the_nearest_definition_wins() {
    let dir = root();
    dir.write(".mcp.json", stringify(&json!({ "mcpServers": { "shared": { "command": "far" }, "top": { "command": "t" } } })));
    dir.write("proj/.mcp.json", stringify(&json!({ "mcpServers": { "shared": { "command": "near" } } })));
    dir.write("proj/sub/.mcp.json", "{not json");
    let servers = claude_project_mcp_servers(&dir.join("proj/sub"), None).await;
    assert_eq!(servers.get("shared"), Some(&doc(json!({ "command": "near" }))));
    assert_eq!(servers.get("top"), Some(&doc(json!({ "command": "t" }))));
}

/// installed plugin ids from installed_plugins.json (v2), none when it is missing
#[rt::test]
async fn installed_plugin_ids_and_none_when_the_file_is_missing() {
    let dir = root();
    assert_eq!(claude_installed_plugin_ids(&dir).await, [""; 0]);
    let installed = json!({ "version": 2, "plugins": { "a@mkt": [{ "scope": "user" }], "b@other": [] } });
    dir.write("plugins/installed_plugins.json", stringify(&installed));
    assert_eq!(claude_installed_plugin_ids(&dir).await, ["a@mkt", "b@other"]);
}
