//! Port of apps/daemon/src/session-profiles/preparers/grok.test.ts
use crate::support::Root;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_agent_profile_infra_1::agent_profile::testing::tree;
use orq_api_5::api_pkg::SessionProfileAgentId;
use orq_mcp_7::session_profiles::preparers::grok_testing::{
    FIXTURE_SETTINGS, GROK_FIXTURE_SECRETS, GrokProfileFixture, make_grok_profile_fixture,
};
use orq_root_3::session_profiles::resolve::ResolvedAgentSettings;
use orq_session_profiles_1::session_profiles::manifest::grok::{GROK_PREPARED_SECTION_SCHEMA, GrokPreparedSection};
use orq_session_profiles_3::session_profiles::preparer::{SessionProfilePrepareInputsContext, SessionProfilePreparer};
use orq_session_profiles_3::session_profiles::preparers::grok::GrokPreparer;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json;
use rt::path::join;
use rt::testing::read_json;
use serde_json::{Value, json};

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
/// TOML read back as JSON.
async fn read_toml(path: &str) -> Value {
    toml_patch::parse(read(path).await).unwrap().to_json().unwrap().into()
}
async fn mode(path: &str) -> i64 {
    fs::stat(path).await.unwrap().mode & 0o777
}

/// The section as the version dir's manifest writes it.
async fn prepare_section(fixture: &GrokProfileFixture, staging_dir: &str, prepared_dir: &str) -> Value {
    json::to_value(&GrokPreparer.prepare(&fixture.context(staging_dir, prepared_dir)).await.unwrap())
}

struct Prepared {
    root: Root,
    fixture: GrokProfileFixture,
    section: Value,
}
impl Prepared {
    fn staging(&self, relative: &str) -> String {
        self.root.join(&format!("staging/{relative}"))
    }
}
const PREPARED_DIR: &str = "/appdir/prepared/p1/grok/shared/v-1";

async fn prepare(settings: ResolvedAgentSettings) -> Prepared {
    let root = Root::new("orq-grok-preparer-", &[]);
    let fixture = make_grok_profile_fixture(&root.path, settings).await.unwrap();
    let staging_dir = root.join("staging");
    fs::mkdir(&staging_dir, MkdirOptions::new().mode(0o700)).await.unwrap();
    let section = prepare_section(&fixture, &staging_dir, PREPARED_DIR).await;
    Prepared { root, fixture, section }
}

/// shares preparations across accounts and tracks the Global config.toml
#[test]
fn shares_preparations_and_tracks_the_global_config() {
    assert!(!GrokPreparer.per_account());
    let ctx = SessionProfilePrepareInputsContext {
        agent: SessionProfileAgentId::Grok,
        account_key: "shared".into(),
        account_home: None,
        system_homes: AgentHomes { grok_home: "/h/.grok".into(), ..Default::default() },
        appdir: "/a".into(),
    };
    assert_eq!(GrokPreparer.inputs(&ctx), ["/h/.grok/config.toml"]);
}

/// builds a private Grok home with an immutable copy of the profile's kit (golden)
#[rt::test]
async fn builds_a_private_grok_home_golden() {
    let p = prepare(FIXTURE_SETTINGS).await;
    let (section, fixture) = (&p.section, &p.fixture);
    assert_eq!(
        *section,
        json!({
            "configBase": "profile/config.base.toml",
            "hideBundledSkills": true,
            "plugins": [{"itemId": "pl1", "name": "toolbox", "path": "profile/plugins/pl1/toolbox"}],
            "hooksPlugin": {"name": "orquester-profile-hooks", "path": "profile/hooks-plugin/orquester-profile-hooks"},
            "mcpServerNames": ["search", "docs"],
        })
    );
    assert_eq!(&GROK_PREPARED_SECTION_SCHEMA.parse(section).unwrap(), section, "the section reads back as written");
    let typed: GrokPreparedSection = GROK_PREPARED_SECTION_SCHEMA.parse_as(section).unwrap();
    assert_eq!(&json::to_value(&typed), section);
    assert_eq!(
        tree(&p.root.join("staging")).await,
        [
            "AGENTS.md",
            "commands/",
            "commands/git/",
            "commands/git/pr.md",
            "config.toml",
            "hooks/",
            "hooks/orquester.json",
            "profile/",
            "profile/config.base.toml",
            "profile/hooks-plugin/",
            "profile/hooks-plugin/orquester-profile-hooks/",
            "profile/hooks-plugin/orquester-profile-hooks/hooks/",
            "profile/hooks-plugin/orquester-profile-hooks/hooks/hooks.json",
            "profile/hooks-plugin/orquester-profile-hooks/plugin.json",
            "profile/plugins/",
            "profile/plugins/pl1/",
            "profile/plugins/pl1/toolbox/",
            "profile/plugins/pl1/toolbox/.grok-plugin/",
            "profile/plugins/pl1/toolbox/.grok-plugin/plugin.json",
            "profile/plugins/pl1/toolbox/skills/",
            "profile/plugins/pl1/toolbox/skills/lint/",
            "profile/plugins/pl1/toolbox/skills/lint/SKILL.md",
            "sessions ->",
            "skills/",
            "skills/review/",
            "skills/review/notes.md",
            "skills/review/SKILL.md",
            "trusted_folders.toml ->",
        ]
    );
    assert_eq!(read(&p.staging("AGENTS.md")).await, "Be brief.\n");
    assert_eq!(read(&p.staging("commands/git/pr.md")).await, "---\ndescription: Open a PR\n---\nOpen a PR.\n");
    // History and folder trust are the Global ones; there is no credential in the home.
    for link in ["sessions", "trusted_folders.toml"] {
        assert_eq!(fs::readlink(&p.staging(link)).await.unwrap(), join(&[&fixture.global_home, link]));
    }
    assert!(fs::lstat(&p.staging("auth.json")).await.is_err());
    // The profile's hooks ship as a plugin; Orquester's own status hooks as in a Global home.
    assert_eq!(
        read_json(&p.staging("profile/hooks-plugin/orquester-profile-hooks/hooks/hooks.json")),
        json!({"hooks": {
            "PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "echo pre", "timeout": 5}]}],
            "Stop": [{"hooks": [{"type": "command", "command": "echo stop"}]}],
        }})
    );
    let plugin = read_json(&p.staging("profile/hooks-plugin/orquester-profile-hooks/plugin.json"));
    assert_eq!(plugin["name"], "orquester-profile-hooks");
    let managed = read_json(&p.staging("hooks/orquester.json"));
    let script = join(&[&fixture.appdir, "daemon", "hooks", "agent-hook.sh"]);
    assert_eq!(managed["hooks"]["Stop"][0]["hooks"][0]["command"], json!(format!("'{script}' grok Stop")));
    assert_eq!(mode(&script).await, 0o755, "the managed hook script exists");
    let warnings = fixture.warnings.borrow().clone();
    assert!(warnings.iter().any(|line| line.contains("\"orquester\"")), "Orquester's own server name is refused, with a warning");
    assert!(warnings.iter().all(|line| !line.contains(GROK_FIXTURE_SECRETS.env)));
    for file in ["profile/config.base.toml", "config.toml", "AGENTS.md"] {
        assert_eq!(mode(&p.staging(file)).await, 0o600, "{file}");
    }
    assert_eq!(mode(&p.staging("profile")).await, 0o700);
    fs::write_file(&join(&[&fixture.plugin_cache_dir, "skills", "lint", "SKILL.md"]), "changed\n").await.unwrap();
    assert_eq!(
        read(&p.staging("profile/plugins/pl1/toolbox/skills/lint/SKILL.md")).await,
        "---\nname: lint\ndescription: Lint\n---\nLint.\n"
    );
}

/// carries the Global runtime settings over, minus the item sections, plus the profile's MCP servers
#[rt::test]
async fn carries_the_global_runtime_settings_over() {
    let p = prepare(FIXTURE_SETTINGS).await;
    assert_eq!(
        read_toml(&p.staging("profile/config.base.toml")).await,
        json!({
            "cli": {"installer": "npm", "auto_update": true},
            "ui": {"permission_mode": "always-approve"},
            "marketplace": {
                "official_marketplace_auto_installed": true,
                "sources": [{"name": "xAI Official", "git": "https://github.com/xai-org/plugin-marketplace.git"}],
            },
            "future_section": {"keep": "me"},
            "mcp_servers": {
                "search": {"command": "search-mcp", "args": ["--fast"], "env": {"API_KEY": GROK_FIXTURE_SECRETS.env}, "startup_timeout_sec": 20},
                "docs": {"url": "https://docs.example/sse", "type": "sse", "headers": {"Authorization": GROK_FIXTURE_SECRETS.header}},
            },
        })
    );
}

/// writes a first config.toml with the recipe, the exclusion lists as of now and no plugin deny list yet
#[rt::test]
async fn writes_a_first_config_with_the_recipe() {
    let p = prepare(FIXTURE_SETTINGS).await;
    let config = read_toml(&p.staging("config.toml")).await;
    assert_eq!(config["cli"], json!({"installer": "npm", "auto_update": false, "use_leader": false}));
    assert_eq!(
        config["compat"],
        json!({
            "claude": {"skills": true, "rules": false, "agents": false, "mcps": false, "hooks": false},
            "cursor": {"skills": false, "rules": false, "agents": false, "mcps": false, "hooks": false},
        })
    );
    let skills = join(&[&p.fixture.home, ".claude", "skills"]);
    assert_eq!(
        config["skills"]["ignore"],
        json!([
            "~/.claude/skills",
            "~/.agents/skills",
            "~/.agents/commands",
            "~/.claude/commands",
            join(&[&skills, "dangling"]),
            join(&[&skills, "linked-one"]),
            join(&[&p.fixture.root, "shared-skills", "linked-one"]),
            join(&[&skills, "real-one"]),
            join(&[PREPARED_DIR, "bundled", "skills"]),
        ])
    );
    assert_eq!(config["plugins"], json!({"disabled": []}));
    assert_eq!(config["mcp_servers"].as_object().unwrap().keys().collect::<Vec<_>>(), ["search", "docs"]);
}

/// showing built-in skills leaves bundled skills out of the ignore list
#[rt::test]
async fn showing_builtin_skills_leaves_bundled_skills_out() {
    let p = prepare(ResolvedAgentSettings { hide_builtin_skills: false, ..FIXTURE_SETTINGS }).await;
    assert_eq!(p.section["hideBundledSkills"], false);
    let config = read_toml(&p.staging("config.toml")).await;
    assert!(!config["skills"]["ignore"].as_array().unwrap().contains(&json!(join(&[PREPARED_DIR, "bundled", "skills"]))));
}

/// an empty profile still gets the recipe, the managed hooks and the shared links — nothing else
#[rt::test]
async fn an_empty_profile_gets_only_the_recipe() {
    let root = Root::new("orq-grok-preparer-", &[]);
    let mut fixture = make_grok_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
    let resolved = &mut fixture.resolved;
    (resolved.skills, resolved.commands, resolved.mcp_servers) = (vec![], vec![], vec![]);
    (resolved.hooks, resolved.plugins, resolved.instructions) = (vec![], vec![], "  ".into());
    fs::rm(&join(&[&fixture.global_home, "trusted_folders.toml"]), RmOptions::new()).await.unwrap();
    let staging_dir = root.join("staging");
    fs::mkdir(&staging_dir, MkdirOptions::new()).await.unwrap();
    let section = prepare_section(&fixture, &staging_dir, "/x/v-2").await;
    assert_eq!(
        section,
        json!({"configBase": "profile/config.base.toml", "hideBundledSkills": true, "plugins": [], "mcpServerNames": []})
    );
    assert_eq!(
        tree(&staging_dir).await,
        ["config.toml", "hooks/", "hooks/orquester.json", "profile/", "profile/config.base.toml", "sessions ->"]
    );
}

/// fails with the reason when the Global config does not parse, and quotes none of it
#[rt::test]
async fn fails_when_the_global_config_does_not_parse() {
    let root = Root::new("orq-grok-preparer-", &[]);
    let fixture = make_grok_profile_fixture(&root.path, FIXTURE_SETTINGS).await.unwrap();
    fs::write_file(&join(&[&fixture.global_home, "config.toml"]), "[mcp_servers.x.env]\nTOKEN = sekret-value\n").await.unwrap();
    let staging_dir = root.join("staging");
    fs::mkdir(&staging_dir, MkdirOptions::new()).await.unwrap();
    let error = GrokPreparer.prepare(&fixture.context(&staging_dir, "/x/v-3")).await.unwrap_err();
    crate::assert_matches_re!(error.message(), r"^The Global Grok config .* does not parse: Not valid TOML \(line 2, column \d+\)\.$");
}
