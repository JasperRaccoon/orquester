//! Port of apps/daemon/src/session-profiles/preparers/grok.testing.ts
//!
//! Test fixture for Grok's preparer and launch (not a test itself): a fake daemon-user HOME with a Global `~/.grok` (a `config.toml` with
//! runtime settings AND item sections, shared `sessions/` and `trusted_folders.toml`) and `~/.claude/skills` holding a real, a symlinked and
//! a dangling entry; a profile source (instructions, a skill, a nested command, a Grok plugin in the profile's cache, MCP servers with secret
//! values, hooks) and the [`ResolvedAgentProfile`] `resolve_for_agent` would answer for it, plus a prepare context.
use super::claude_testing::{FixtureLogger, entry, fields, hook, stdio_server, system_homes, write, write_skill_and_command};
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId};
use orq_root_3::session_profiles::resolve::{ResolvedAgentProfile, ResolvedAgentSettings, ResolvedMcpServer, ResolvedPlugin};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePrepareContext;
use rt::Result;
use rt::fs::{self, MkdirOptions};
use rt::json;
use rt::path::join;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

pub use super::claude_testing::{FIXTURE_SETTINGS, FixtureSecrets};

pub const GROK_FIXTURE_SECRETS: FixtureSecrets = FixtureSecrets { env: "sekret-grok-env-1", header: "Bearer sekret-grok-header-2" };

pub const GROK_FIXTURE_GLOBAL_CONFIG: &str = r#"[cli]
installer = "npm"
auto_update = true

[ui]
permission_mode = "always-approve"

[marketplace]
official_marketplace_auto_installed = true

[[marketplace.sources]]
name = "xAI Official"
git = "https://github.com/xai-org/plugin-marketplace.git"

[compat.claude]
hooks = false

[plugins]
enabled = ["superpowers"]

[skills]
disabled = ["x"]

[mcp_servers.global-one]
command = "global-mcp"

[future_section]
keep = "me"
"#;

/// What [`make_grok_profile_fixture`] makes.
#[derive(Clone)]
pub struct GrokProfileFixture {
    pub root: String,
    pub home: String,
    /// `<home>/.grok`.
    pub global_home: String,
    pub appdir: String,
    /// A test may change it before it asks for a context.
    pub resolved: ResolvedAgentProfile,
    pub plugin_cache_dir: String,
    /// What the context's logger was warned of, in order.
    pub warnings: Rc<RefCell<Vec<String>>>,
}

impl GrokProfileFixture {
    /// A prepare context for `resolved` as it is now: the shared account key, the fixture's homes, a logger that fills `warnings`.
    pub fn context(&self, staging_dir: &str, prepared_dir: &str) -> SessionProfilePrepareContext {
        SessionProfilePrepareContext {
            resolved: self.resolved.clone(),
            agent: SessionProfileAgentId::Grok,
            account_key: "shared".to_owned(),
            account_home: None,
            system_homes: AgentHomes { grok_home: self.global_home.clone(), ..system_homes(&self.home) },
            staging_dir: staging_dir.to_owned(),
            prepared_dir: prepared_dir.to_owned(),
            previous_prepared_dir: None,
            appdir: self.appdir.clone(),
            cli_bin: None,
            logger: Rc::new(FixtureLogger(self.warnings.clone())),
            signal: None,
        }
    }
}

/// Writes the fixture's files under `root`. Every setting a test does not override is [`FIXTURE_SETTINGS`]'s.
pub async fn make_grok_profile_fixture(root: &str, settings: ResolvedAgentSettings) -> Result<GrokProfileFixture> {
    let home = join(&[root, "home"]);
    let global_home = join(&[&home, ".grok"]);
    write(&join(&[&global_home, "config.toml"]), GROK_FIXTURE_GLOBAL_CONFIG).await?;
    fs::mkdir(&join(&[&global_home, "sessions"]), MkdirOptions { recursive: true, ..Default::default() }).await?;
    write(&join(&[&global_home, "trusted_folders.toml"]), "").await?;
    // ~/.claude/skills: a real entry, a symlinked one (Grok follows it) and a dangling link.
    let claude_skills = join(&[&home, ".claude", "skills"]);
    let linked = join(&[root, "shared-skills", "linked-one"]);
    write(&join(&[&claude_skills, "real-one", "SKILL.md"]), "---\nname: real-one\n---\n").await?;
    write(&join(&[&linked, "SKILL.md"]), "---\nname: linked-one\n---\n").await?;
    fs::symlink(&linked, &join(&[&claude_skills, "linked-one"])).await?;
    fs::symlink(&join(&[root, "gone"]), &join(&[&claude_skills, "dangling"])).await?;

    let profile_dir = join(&[root, "profile"]);
    let (skill, command) = write_skill_and_command(&profile_dir).await?;
    let plugin_cache_dir = join(&[&profile_dir, "plugins", "pl1"]);
    let manifest = json::stringify(&json!({ "name": "toolbox", "version": "1.2.0" }));
    write(&join(&[&plugin_cache_dir, ".grok-plugin", "plugin.json"]), &format!("{manifest}\n")).await?;
    let lint = "---\nname: lint\ndescription: Lint\n---\nLint.\n";
    write(&join(&[&plugin_cache_dir, "skills", "lint", "SKILL.md"]), lint).await?;

    let resolved = ResolvedAgentProfile {
        profile_id: "p1".to_owned(),
        revision: "4".to_owned(),
        name: "Dev Kit".to_owned(),
        agent: SessionProfileAgentId::Grok,
        settings,
        instructions: "Be brief.\n".to_owned(),
        skills: vec![skill],
        commands: vec![command],
        mcp_servers: vec![
            ResolvedMcpServer {
                args: Some(vec!["--fast".to_owned()]),
                env: entry("API_KEY", GROK_FIXTURE_SECRETS.env),
                advanced: fields(json!({ "startup_timeout_sec": 20, "unknown_key": 1 })),
                ..stdio_server("m1", "search", "search-mcp")
            },
            ResolvedMcpServer {
                transport: McpTransport::Sse,
                command: None,
                url: Some("https://docs.example/sse".to_owned()),
                headers: entry("Authorization", GROK_FIXTURE_SECRETS.header),
                ..stdio_server("m2", "docs", "")
            },
            stdio_server("m3", "orquester", "fake"),
        ],
        hooks: vec![
            hook("h1", "pre", "PreToolUse", Some("Bash"), "echo pre", Some(5.0)),
            hook("h2", "stop", "Stop", None, "echo stop", None),
        ],
        plugins: vec![ResolvedPlugin {
            id: "pl1".to_owned(),
            name: "toolbox-item".to_owned(),
            marketplace: Some("mkt".to_owned()),
            version: None,
            cache_dir: plugin_cache_dir.clone(),
        }],
        skipped: vec![],
    };
    Ok(GrokProfileFixture {
        root: root.to_owned(),
        home,
        global_home,
        appdir: join(&[root, "appdir"]),
        resolved,
        plugin_cache_dir,
        warnings: Rc::default(),
    })
}
