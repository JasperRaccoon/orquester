//! Port of apps/daemon/src/session-profiles/preparers/claude.test.ts
use crate::support::Root;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_mcp_7::session_profiles::preparers::claude_testing::{
    ClaudeProfileFixture, FIXTURE_SECRETS, FIXTURE_SETTINGS, make_claude_profile_fixture,
};
use orq_session_profiles_1::session_profiles::manifest::claude::{CLAUDE_PREPARED_SECTION_SCHEMA, ClaudePreparedSection};
use orq_root_3::session_profiles::resolve::ResolvedAgentSettings;
use orq_session_profiles_3::session_profiles::preparer::{SessionProfilePrepareInputsContext, SessionProfilePreparer};
use orq_session_profiles_3::session_profiles::preparers::claude::ClaudePreparer;
use rt::fs::{self, MkdirOptions};
use rt::path::join;
use rt::{intl, json, sort};
use serde_json::{Value, json};

/// Every entry under `dir`, by name, a directory before what it holds: `/` ends a directory, ` ->` a symbolic link.
pub async fn tree(dir: &str) -> Vec<String> {
    async fn walk(dir: &str, prefix: &str, out: &mut Vec<String>) {
        let mut entries = fs::readdir_types(dir).await.unwrap();
        sort::sort_by(&mut entries, |a, b| intl::locale_compare(&a.name, &b.name));
        for entry in entries {
            let suffix = if entry.is_directory() { "/" } else if entry.is_symbolic_link() { " ->" } else { "" };
            out.push(format!("{prefix}{}{suffix}", entry.name));
            if entry.is_directory() {
                Box::pin(walk(&join(&[dir, &entry.name]), &format!("{prefix}{}/", entry.name), out)).await;
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, "", &mut out).await;
    out
}

/// The section as the version dir's manifest writes it.
async fn prepare_section(fixture: &ClaudeProfileFixture, staging_dir: &str, prepared_dir: &str) -> Value {
    let section = ClaudePreparer.prepare(&fixture.context(staging_dir, prepared_dir)).await.unwrap();
    json::to_value(&section)
}

async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

struct Prepared {
    root: Root,
    fixture: ClaudeProfileFixture,
    section: Value,
}
const PREPARED_DIR: &str = "/appdir/prepared/p1/claude/shared/v-1";

async fn prepare(settings: ResolvedAgentSettings) -> Prepared {
    let root = Root::new("orq-claude-preparer-", &[]);
    let fixture = make_claude_profile_fixture(&root.path, settings).await.unwrap();
    let staging_dir = root.join("staging");
    fs::mkdir(&staging_dir, MkdirOptions::new().mode(0o700)).await.unwrap();
    let section = prepare_section(&fixture, &staging_dir, PREPARED_DIR).await;
    Prepared { root, fixture, section }
}

/// `claudePreparedSectionSchema.parse(section)` answers what was written.
fn reads_back(section: &Value) {
    assert_eq!(&CLAUDE_PREPARED_SECTION_SCHEMA.parse(section).unwrap(), section, "the section reads back as written");
    let typed: ClaudePreparedSection = CLAUDE_PREPARED_SECTION_SCHEMA.parse_as(section).unwrap();
    assert_eq!(&json::to_value(&typed), section);
}

/// shares preparations across accounts without copying Global files
#[test]
fn shares_preparations_across_accounts() {
    assert!(!ClaudePreparer.per_account());
    let ctx = SessionProfilePrepareInputsContext {
        agent: SessionProfileAgentId::Claude,
        account_key: "shared".into(),
        account_home: None,
        system_homes: AgentHomes { claude_dir: "/h/.claude".into(), ..Default::default() },
        appdir: "/a".into(),
    };
    assert_eq!(ClaudePreparer.inputs(&ctx), Vec::<String>::new());
}

/// names a copied plugin as the CLI loads it: its manifest name, else its directory (the item id)
#[rt::test]
async fn names_a_copied_plugin_as_the_cli_loads_it() {
    for (manifest, name, allowed, profile_name, local_name) in [
        (json!({"version": "1"}), "pl1", &["pl1:fmt", "pl1:lint"][..], "Dev Kit", Some("dev-kit")),
        (json!({"name": "tool.box"}), "tool.box", &["tool.box:fmt", "tool.box:lint"], "Tool.Box", None),
        (json!({"name": "bad name"}), "pl1", &[], "\u{1F3AC}", Some("profile")),
    ] {
        let root = Root::new("orq-claude-preparer-", &[]);
        let mut fixture = make_claude_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
        fixture.resolved.name = profile_name.into();
        fs::write_file(&root.join("profile/plugins/pl1/.claude-plugin/plugin.json"), json::stringify(&manifest)).await.unwrap();
        let staging_dir = root.join("staging");
        fs::mkdir(&staging_dir, MkdirOptions::new().mode(0o700)).await.unwrap();
        let section = prepare_section(&fixture, &staging_dir, "/appdir/prepared/v-1").await;
        assert_eq!(section["plugins"], json!([{"itemId": "pl1", "name": name, "path": "plugins/pl1"}]));
        let local = section["localPlugin"]["name"].as_str().unwrap();
        if let Some(local_name) = local_name {
            assert_eq!(local, local_name);
        }
        assert_ne!(local, name, "generated and copied plugins have distinct namespaces");
        let own = format!("{local}:");
        let mut skills: Vec<&str> = section["skills"].as_array().unwrap().iter().map(|id| id.as_str().unwrap()).collect();
        skills.retain(|id| !id.starts_with(&own) && *id != "workflow-authoring");
        sort::sort(&mut skills);
        assert_eq!(skills, allowed);
    }
}

/// writes an immutable plugin copy and private MCP and instruction files (golden)
#[rt::test]
async fn writes_an_immutable_plugin_copy_golden() {
    let Prepared { root, section, fixture } = prepare(FIXTURE_SETTINGS).await;
    let staging = |relative: &str| root.join(&format!("staging/{relative}"));
    assert_eq!(
        section,
        json!({
            "localPlugin": {"path": "plugin", "name": "dev-kit"},
            "plugins": [{"itemId": "pl1", "name": "toolbox", "path": "plugins/pl1"}],
            "mcpConfig": "mcp-servers.json",
            "mcpServerNames": ["search", "docs", "plugin:toolbox:db"],
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [
                        {"type": "command", "command": "echo pre", "timeout": 5},
                        {"type": "command", "command": "echo two"},
                    ],
                }],
                "Stop": [{"hooks": [{"type": "command", "command": "echo stop"}]}],
            },
            "instructionsFile": "instructions.md",
            "skills": ["dev-kit:review", "dev-kit:git:pr", "toolbox:fmt", "toolbox:lint", "workflow-authoring"],
            "disableWorkflows": false,
        })
    );
    reads_back(&section);
    assert_eq!(
        tree(&root.join("staging")).await,
        [
            "instructions.md",
            "mcp-servers.json",
            "plugin/",
            "plugin/.claude-plugin/",
            "plugin/.claude-plugin/plugin.json",
            "plugin/commands/",
            "plugin/commands/git/",
            "plugin/commands/git/pr.md",
            "plugin/skills/",
            "plugin/skills/review/",
            "plugin/skills/review/notes.md",
            "plugin/skills/review/SKILL.md",
            "plugin-data/",
            "plugin-data/pl1/",
            "plugins/",
            "plugins/pl1/",
            "plugins/pl1/.claude-plugin/",
            "plugins/pl1/.claude-plugin/plugin.json",
            "plugins/pl1/.mcp.json",
            "plugins/pl1/bin/",
            "plugins/pl1/bin/db",
            "plugins/pl1/commands/",
            "plugins/pl1/commands/fmt.md",
            "plugins/pl1/skills/",
            "plugins/pl1/skills/lint/",
            "plugins/pl1/skills/lint/SKILL.md",
        ]
    );
    assert_eq!(fs::read_file_to_string(&staging("instructions.md")).await.unwrap(), "Be brief.\n");
    let mcp = json::parse(&fs::read_file_to_string(&staging("mcp-servers.json")).await.unwrap()).unwrap();
    assert_eq!(
        mcp,
        json!({"mcpServers": {
            "search": {"type": "stdio", "command": "search-mcp", "args": ["--fast"], "env": {"API_KEY": FIXTURE_SECRETS.env}},
            "docs": {"type": "http", "url": "https://docs.example/mcp", "headers": {"Authorization": FIXTURE_SECRETS.header}, "timeout": 5000},
            // Lifted from the copied plugin (strictMcpConfig ignores plugin MCP): its root and data dir resolved against the FINAL version
            // dir, other variables left for the CLI.
            "plugin:toolbox:db": {
                "command": format!("{PREPARED_DIR}/plugins/pl1/bin/db"),
                "args": ["--data", format!("{PREPARED_DIR}/plugin-data/pl1"), "${HOME}"],
            },
        }})
    );
    let warnings = fixture.warnings.borrow().clone();
    assert!(warnings.iter().any(|line| line.contains("\"orquester\"")), "Orquester's own server name is refused, with a warning");
    assert!(warnings.iter().all(|line| !line.contains(FIXTURE_SECRETS.env)));
    assert_eq!(mode(&staging("mcp-servers.json")).await, 0o600);
    assert_eq!(mode(&staging("instructions.md")).await, 0o600);
    fs::write_file(&join(&[&fixture.plugin_cache_dir, "commands", "fmt.md"]), "changed\n").await.unwrap();
    assert_eq!(
        fs::read_file_to_string(&staging("plugins/pl1/commands/fmt.md")).await.unwrap(),
        "---\ndescription: Format\n---\nFormat.\n"
    );
}

/// with the Workflow tool off: disableWorkflows and no workflow-authoring
#[rt::test]
async fn workflow_tool_off() {
    let Prepared { section, .. } = prepare(ResolvedAgentSettings { claude_workflow_tool: false, ..FIXTURE_SETTINGS }).await;
    assert_eq!(section["disableWorkflows"], true);
    assert_eq!(section["skills"], json!(["dev-kit:review", "dev-kit:git:pr", "toolbox:fmt", "toolbox:lint"]));
}

/// a managed profile without built-in tools says so in its section; others never carry the key
#[rt::test]
async fn managed_profile_without_builtin_tools() {
    let Prepared { section, .. } = prepare(ResolvedAgentSettings { claude_builtin_tools: Some(false), ..FIXTURE_SETTINGS }).await;
    assert_eq!(section["disableBuiltinTools"], true);
    reads_back(&section);
    let Prepared { section: plain, .. } = prepare(FIXTURE_SETTINGS).await;
    assert_eq!(plain.get("disableBuiltinTools"), None);
}

/// showing built-in skills omits the allow-list entirely
#[rt::test]
async fn showing_builtin_skills_omits_the_allow_list() {
    let Prepared { section, .. } = prepare(ResolvedAgentSettings { hide_builtin_skills: false, ..FIXTURE_SETTINGS }).await;
    assert_eq!(section.get("skills"), None);
    assert_eq!(section["disableWorkflows"], false);
}

/// an empty profile writes no plugin, MCP or instructions file
#[rt::test]
async fn an_empty_profile_writes_no_files() {
    let root = Root::new("orq-claude-preparer-", &[]);
    let mut fixture = make_claude_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
    let resolved = &mut fixture.resolved;
    (resolved.skills, resolved.commands, resolved.mcp_servers) = (vec![], vec![], vec![]);
    (resolved.hooks, resolved.plugins, resolved.instructions) = (vec![], vec![], "  ".into());
    let staging_dir = root.join("staging");
    fs::mkdir(&staging_dir, MkdirOptions::new()).await.unwrap();
    let section = prepare_section(&fixture, &staging_dir, "/x/v-2").await;
    assert_eq!(
        section,
        json!({"plugins": [], "mcpServerNames": [], "hooks": {}, "skills": ["workflow-authoring"], "disableWorkflows": false})
    );
    assert_eq!(tree(&staging_dir).await, Vec::<String>::new());
}
