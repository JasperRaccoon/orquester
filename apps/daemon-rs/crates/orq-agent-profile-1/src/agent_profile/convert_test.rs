//! Port of apps/daemon/src/agent-profile/convert.test.ts
use super::*;
use AgentProfileAgentId::{Claude, Codex, Grok, Opencode};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_2::agent_profile::infra::{frontmatter_from_json, frontmatter_to_json};
use orq_api_5::api_pkg::agent_profile::McpTransport;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;

struct Scratch {
    root: TempDir,
    temp_root: String,
    convert: ProfileConverter,
}

fn scratch() -> Scratch {
    let root = temp_dir("orquester-profile-convert-");
    let temp_root = root.join("imports");
    let convert = create_profile_converter(ProfileConverterOptions { temp_root: temp_root.clone() });
    Scratch { root, temp_root, convert }
}

/// A converter for items that never touch the disk.
fn never_writes() -> ProfileConverter {
    create_profile_converter(ProfileConverterOptions { temp_root: join(&[&rt::os::tmpdir(), "never-used"]) })
}

fn rejects_with(result: rt::Result<ProfileConversion>, code: &str) {
    let error = result.expect_err(code);
    assert!(error.is::<AgentProfileError>(), "an AgentProfileError, got {error}");
    assert_eq!(error.code(), Some(code));
}

fn fm(value: Value) -> Frontmatter {
    frontmatter_from_json(value.as_object().unwrap())
}

fn make_skill(root: &TempDir, name: &str, frontmatter: Value) -> String {
    let text = serialize_markdown_document(&fm(frontmatter), "Do the thing.\n", FrontmatterYamlOptions::default()).unwrap();
    root.write(&format!("source/{name}/SKILL.md"), text);
    let script = root.write(&format!("source/{name}/scripts/run.sh"), "#!/bin/sh\necho hi\n");
    sync::chmod(&script, 0o755).unwrap();
    root.join(&format!("source/{name}"))
}

fn skill(name: &str, dir: &str) -> PortableItem {
    PortableItem::Skill { name: name.into(), dir: dir.into() }
}

fn command(name: &str, body: &str) -> PortableItem {
    PortableItem::Command { name: name.into(), frontmatter: Frontmatter::new(), body: body.into() }
}

fn dir_of(item: &PortableItem) -> &str {
    let PortableItem::Skill { dir, .. } = item else { panic!("a skill, got {item:?}") };
    dir
}

fn server_of(item: PortableItem) -> PortableMcpServer {
    let PortableItem::Mcp { server } = item else { panic!("an mcp server, got {item:?}") };
    server
}

/// The `SKILL.md` of a skill item: its frontmatter (key order included) and body.
fn document_of(item: &PortableItem) -> MarkdownDocument {
    let text = sync::read_file_to_string(&join(&[dir_of(item), "SKILL.md"])).unwrap();
    parse_markdown_document(&text, FrontmatterYamlOptions::default()).unwrap()
}

fn frontmatter_of(item: &PortableItem) -> Value {
    Value::Object(frontmatter_to_json(&document_of(item).frontmatter))
}

/// skill conversion preserves content and executable support files without changing the source
#[test]
fn skill_conversion_preserves_content_and_support_files() {
    let Scratch { root, convert, .. } = scratch();
    let frontmatter = json!({ "name": "alpha", "description": "Alpha skill", "metadata": { "owner": "me" }, "model": "opus", "x-custom": 1 });
    let dir = make_skill(&root, "alpha", frontmatter);
    let before = sync::read_file_to_string(&join(&[&dir, "SKILL.md"])).unwrap();
    let result = convert(&skill("alpha", &dir), Claude, Codex).unwrap();
    let document = document_of(&result.item);
    assert_eq!(frontmatter_of(&result.item), json!({ "name": "alpha", "description": "Alpha skill", "metadata": { "owner": "me" } }));
    assert_eq!((document.body.as_str(), document.had_frontmatter), ("Do the thing.\n", true));
    let script = join(&[dir_of(&result.item), "scripts", "run.sh"]);
    assert_eq!(sync::read_file_to_string(&script).unwrap(), "#!/bin/sh\necho hi\n");
    assert_eq!(sync::stat(&script).unwrap().mode & 0o777, 0o755);
    assert_eq!(sync::read_file_to_string(&join(&[&dir, "SKILL.md"])).unwrap(), before);
}

/// MCP conversion preserves stdio and HTTP secrets without exposing them in notes or mutating the source
#[test]
fn mcp_conversion_preserves_secrets() {
    let convert = never_writes();
    let map = |key: &str, value: &str| Some([(key.to_owned(), value.to_owned())].into_iter().collect::<IndexMap<_, _>>());
    let servers = [
        PortableMcpServer {
            name: "jira".into(),
            transport: McpTransport::Stdio,
            command: Some("npx".into()),
            args: Some(vec!["-y".into(), "jira-mcp".into()]),
            env: map("JIRA_TOKEN", "s3cret-env"),
            ..Default::default()
        },
        PortableMcpServer {
            name: "jira".into(),
            transport: McpTransport::Http,
            url: Some("https://mcp.example.test/mcp".into()),
            headers: map("Authorization", "Bearer s3cret-header"),
            ..Default::default()
        },
    ];
    for server in servers {
        let advanced = json!({ "required": true }).as_object().cloned();
        let source = PortableItem::Mcp { server: PortableMcpServer { advanced, ..server.clone() } };
        let before = source.clone();
        let result = convert(&source, Codex, Grok).unwrap();
        assert!(!result.notes.is_empty() && !result.notes.join("\n").contains("s3cret"));
        assert_eq!(server_of(result.item), server);
        assert_eq!(source, before);
    }
}

/// skill: Claude when_to_use becomes Grok when-to-use in place, and back
#[test]
fn skill_when_to_use_is_renamed_in_place_and_back() {
    let Scratch { root, convert, .. } = scratch();
    let dir = make_skill(&root, "a", json!({ "name": "alpha", "description": "A", "when_to_use": "Sometimes", "model": "opus" }));
    let to_grok = convert(&skill("alpha", &dir), Claude, Grok).unwrap();
    assert_eq!(to_grok.notes, Vec::<String>::new());
    assert_ne!(dir_of(&to_grok.item), dir, "renaming a key needs a copy");
    let grok = frontmatter_of(&to_grok.item);
    assert_eq!(grok, json!({ "name": "alpha", "description": "A", "when-to-use": "Sometimes", "model": "opus" }));
    assert_eq!(rt::json::keys(grok.as_object().unwrap()), ["name", "description", "when-to-use", "model"]);

    let back = convert(&to_grok.item, Grok, Claude).unwrap();
    assert_eq!(frontmatter_of(&back.item), json!({ "name": "alpha", "description": "A", "when_to_use": "Sometimes", "model": "opus" }));
}

/// skill: a missing or different frontmatter name is set to the item's name
#[test]
fn skill_name_is_forced_to_the_items() {
    let Scratch { root, convert, .. } = scratch();
    let missing = make_skill(&root, "m", json!({ "description": "No name" }));
    let r1 = convert(&skill("m", &missing), Claude, Opencode).unwrap();
    assert_ne!(dir_of(&r1.item), missing);
    assert_eq!(rt::json::stringify(&frontmatter_of(&r1.item)), r#"{"name":"m","description":"No name"}"#);

    let other = make_skill(&root, "o", json!({ "description": "D", "name": "other" }));
    let r2 = convert(&skill("o", &other), Claude, Opencode).unwrap();
    assert_eq!(rt::json::stringify(&frontmatter_of(&r2.item)), r#"{"description":"D","name":"o"}"#);
}

/// skill names are checked against the rule
#[test]
fn skill_names_are_checked() {
    let Scratch { root, convert, .. } = scratch();
    let dir = make_skill(&root, "x", json!({ "name": "x", "description": "X" }));
    for bad in ["Bad", "bad_name", "-bad", "bad-", "a--b", "", &"a".repeat(65), "a/b"] {
        rejects_with(convert(&skill(bad, &dir), Claude, Grok), "INVALID_NAME");
    }
    let long = "a".repeat(64);
    let ok = convert(&skill(&long, &dir), Claude, Grok).unwrap();
    assert_eq!((dir_of(&ok.item).is_empty(), ok.item.name()), (false, long.as_str()));
}

/// skill: a symlink inside refuses the copy and leaves no temp dir
#[test]
fn a_symlink_inside_a_skill_refuses_the_copy() {
    let Scratch { root, temp_root, convert } = scratch();
    let dir = make_skill(&root, "linked", json!({ "name": "linked", "description": "L", "x-custom": 1 }));
    sync::symlink("/etc/passwd", &join(&[&dir, "scripts", "passwd"])).unwrap();
    rejects_with(convert(&skill("linked", &dir), Claude, Codex), "IMPORT_FAILED");
    assert_eq!(sync::readdir(&temp_root).unwrap(), Vec::<String>::new(), "the partial copy is removed");
}

/// skill: the source directory may itself be a symlink
#[test]
fn the_skill_directory_may_be_a_symlink() {
    let Scratch { root, convert, .. } = scratch();
    let dir = make_skill(&root, "real", json!({ "name": "real", "description": "R", "model": "x" }));
    let link = root.join("link");
    sync::symlink(&dir, &link).unwrap();
    let result = convert(&skill("real", &link), Claude, Codex).unwrap();
    assert_ne!(dir_of(&result.item), link);
    assert!(sync::lstat(&join(&[dir_of(&result.item), "scripts", "run.sh"])).unwrap().is_file());
}

/// Not in the TS suite: folders nested as deep as a path can be are copied, not a stack overflow.
#[test]
#[cfg_attr(target_os = "macos", ignore = "a path is at most 1024 bytes there")]
fn a_deeply_nested_skill_is_copied() {
    let Scratch { root, convert, .. } = scratch();
    let dir = make_skill(&root, "deep", json!({ "name": "deep", "description": "D", "x-custom": 1 }));
    let nested = "/d".repeat(1900);
    sync::mkdir(&format!("{dir}{nested}"), MkdirOptions::RECURSIVE).unwrap();
    sync::chmod(&format!("{dir}/d/d"), 0o750).unwrap();
    let result = convert(&skill("deep", &dir), Claude, Codex).unwrap();
    assert!(sync::stat(&format!("{}{nested}", dir_of(&result.item))).unwrap().is_directory());
    assert_eq!(sync::stat(&format!("{}/d/d", dir_of(&result.item))).unwrap().mode & 0o777, 0o750);
}

/// skill: an unparseable SKILL.md is an invalid item
#[test]
fn an_unparseable_skill_is_an_invalid_item() {
    let Scratch { root, convert, .. } = scratch();
    root.write("bad/SKILL.md", "---\nname: [oops\n---\nbody\n");
    rejects_with(convert(&skill("bad", &root.join("bad")), Claude, Grok), "INVALID_ITEM");
    rejects_with(convert(&skill("gone", &root.join("gone")), Claude, Grok), "INVALID_ITEM");
}

/// command → Codex without a description gets one naming the command
#[test]
fn a_command_becomes_a_codex_skill_with_a_description() {
    let Scratch { convert, root: _root, .. } = scratch();
    let result = convert(&command("review", "Review it.\n"), Claude, Codex).unwrap();
    assert_eq!(frontmatter_of(&result.item), json!({ "name": "review", "description": "Converted from the /review command" }));
    assert_eq!(document_of(&result.item).body, "Review it.\n");
}

/// command names are checked; Grok flattens one folder level
#[test]
fn command_names_are_checked_and_flattened_for_grok() {
    let Scratch { convert, root: _root, .. } = scratch();
    for bad in ["Git/pr", "a/b/c", "/pr", "pr/", "a//b", "pr.md", "", "../x"] {
        rejects_with(convert(&command(bad, ""), Claude, Opencode), "INVALID_NAME");
        rejects_with(convert(&command(bad, ""), Claude, Codex), "INVALID_NAME");
    }
    let flat = convert(&command("git/pr", ""), Opencode, Grok).unwrap();
    assert_eq!(flat.item, command("git-pr", ""));
    let plain = convert(&command("review", ""), Opencode, Grok).unwrap();
    assert_eq!(plain.notes, Vec::<String>::new());
}

/// mcp advanced: ms ↔ s timeouts and the Codex/Grok-only fields
#[test]
fn mcp_advanced_fields_are_mapped() {
    let convert = never_writes();
    let codex = json!({
        "startup_timeout_sec": 10, "tool_timeout_sec": 60, "enabled_tools": ["a"], "disabled_tools": ["b"],
        "bearer_token_env_var": "JIRA_TOKEN", "required": true, "weird": 1
    });
    let cases = [
        (json!({ "timeout": 1500 }), Claude, Codex, json!({ "tool_timeout_sec": 2 })),
        (json!({ "timeout": 30_000 }), Claude, Grok, json!({ "tool_timeout_sec": 30 })),
        (json!({ "timeout": 30_000 }), Claude, Opencode, json!({ "timeout": 30_000 })),
        (json!({ "tool_timeout_sec": 60 }), Codex, Claude, json!({ "timeout": 60_000 })),
        (json!({ "tool_timeout_sec": 60 }), Codex, Opencode, json!({ "timeout": 60_000 })),
        (codex.clone(), Codex, Grok, json!({ "startup_timeout_sec": 10, "tool_timeout_sec": 60, "bearer_token_env_var": "JIRA_TOKEN" })),
        (codex, Codex, Claude, json!({ "timeout": 60_000 })),
    ];
    for (advanced, from, to, expected) in cases {
        let server = PortableMcpServer {
            name: "jira".into(),
            command: Some("jira".into()),
            advanced: advanced.as_object().cloned(),
            ..Default::default()
        };
        let result = convert(&PortableItem::Mcp { server }, from, to).unwrap();
        assert_eq!(server_of(result.item).advanced, expected.as_object().cloned());
    }
}

/// mcp: an empty advanced map is omitted; sse cannot go to Codex or OpenCode
#[test]
fn mcp_empty_advanced_and_sse() {
    let convert = never_writes();
    let advanced = json!({ "required": true }).as_object().cloned();
    let server = PortableMcpServer { name: "m".into(), command: Some("x".into()), advanced, ..Default::default() };
    let result = convert(&PortableItem::Mcp { server }, Codex, Claude).unwrap();
    assert_eq!(server_of(result.item).advanced, None);
    let url = Some("https://x.test/sse".to_owned());
    let sse = PortableItem::Mcp { server: PortableMcpServer { name: "m".into(), transport: McpTransport::Sse, url, ..Default::default() } };
    rejects_with(convert(&sse, Claude, Codex), "INVALID_ITEM");
    rejects_with(convert(&sse, Grok, Opencode), "INVALID_ITEM");
    assert_eq!(convert(&sse, Claude, Grok).unwrap().item, sse);
}

/// mcp server names are checked
#[test]
fn mcp_server_names_are_checked() {
    let convert = never_writes();
    let with_name =
        |name: &str| PortableItem::Mcp { server: PortableMcpServer { name: name.into(), command: Some("x".into()), ..Default::default() } };
    for bad in ["1abc", "bad_", "a b", "a.b", "", "-x", &"x".repeat(65)] {
        rejects_with(convert(&with_name(bad), Claude, Grok), "INVALID_NAME");
    }
    for good in ["_ok", "Jira-Cloud", "a_b-c", &"x".repeat(64)] {
        assert_eq!(convert(&with_name(good), Claude, Grok).unwrap().item, with_name(good));
    }
}
