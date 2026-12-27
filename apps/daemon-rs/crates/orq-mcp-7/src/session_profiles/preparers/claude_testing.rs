//! Port of apps/daemon/src/session-profiles/preparers/claude.testing.ts
//!
//! Test fixture for Claude's preparer and launch (not a test itself): a profile source on disk (a skill with an extra file, a nested command,
//! a Claude plugin in the profile's cache with its own skill, command and `.mcp.json`, MCP servers with secret values, hooks and
//! instructions) and the [`ResolvedAgentProfile`] `resolve_for_agent` would answer for it, plus a prepare context.
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{McpTransport, SessionProfileAgentId};
use orq_root_3::session_profiles::resolve::{
    ResolvedAgentProfile, ResolvedAgentSettings, ResolvedCommand, ResolvedHook, ResolvedMcpServer, ResolvedPlugin, ResolvedSkill,
};
use orq_session_profiles_3::session_profiles::preparer::{SessionProfilePrepareContext, SessionProfilePrepareLogger};
use rt::Result;
use rt::fs::{self, MkdirOptions};
use rt::json::{self, Map, Value};
use rt::path::join;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

/// The secret values a fixture's MCP servers carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FixtureSecrets {
    pub env: &'static str,
    pub header: &'static str,
}

pub const FIXTURE_SECRETS: FixtureSecrets = FixtureSecrets { env: "sekret-env-value-1", header: "Bearer sekret-header-value-2" };

/// The settings a fixture has when the test overrides none (TS's `settings = {}`): `ResolvedAgentSettings { …, ..FIXTURE_SETTINGS }`.
pub const FIXTURE_SETTINGS: ResolvedAgentSettings =
    ResolvedAgentSettings { hide_builtin_skills: true, claude_workflow_tool: true, claude_builtin_tools: None };

/// What [`make_claude_profile_fixture`] makes.
#[derive(Clone)]
pub struct ClaudeProfileFixture {
    pub root: String,
    /// A test may change it before it asks for a context.
    pub resolved: ResolvedAgentProfile,
    pub plugin_cache_dir: String,
    /// What the context's logger was warned of, in order.
    pub warnings: Rc<RefCell<Vec<String>>>,
}

impl ClaudeProfileFixture {
    /// A prepare context for `resolved` as it is now: the shared account key, homes under `<root>/home`, a logger that fills `warnings`.
    pub fn context(&self, staging_dir: &str, prepared_dir: &str) -> SessionProfilePrepareContext {
        SessionProfilePrepareContext {
            resolved: self.resolved.clone(),
            agent: SessionProfileAgentId::Claude,
            account_key: "shared".to_owned(),
            account_home: None,
            system_homes: system_homes(&join(&[&self.root, "home"])),
            staging_dir: staging_dir.to_owned(),
            prepared_dir: prepared_dir.to_owned(),
            previous_prepared_dir: None,
            appdir: join(&[&self.root, "appdir"]),
            cli_bin: None,
            logger: Rc::new(FixtureLogger(self.warnings.clone())),
            signal: None,
        }
    }
}

/// A context's logger: what it is warned of goes to the fixture.
pub(super) struct FixtureLogger(pub Rc<RefCell<Vec<String>>>);
impl SessionProfilePrepareLogger for FixtureLogger {
    fn info(&self, _message: &str) {}
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
}

/// Every agent's home under a daemon user's `home`.
pub(super) fn system_homes(home: &str) -> AgentHomes {
    AgentHomes {
        home: home.to_owned(),
        claude_dir: join(&[home, ".claude"]),
        claude_json: join(&[home, ".claude.json"]),
        codex_home: join(&[home, ".codex"]),
        grok_home: join(&[home, ".grok"]),
        opencode_dir: join(&[home, ".config", "opencode"]),
        agents_skills_dir: join(&[home, ".agents", "skills"]),
    }
}

pub(super) async fn write(path: &str, text: &str) -> Result<()> {
    fs::mkdir(&join(&[path, ".."]), MkdirOptions { recursive: true, ..Default::default() }).await?;
    fs::write_file(path, text).await
}

/// A hook of the fixtures.
pub(super) fn hook(id: &str, name: &str, event: &str, matcher: Option<&str>, command: &str, timeout_sec: Option<f64>) -> ResolvedHook {
    ResolvedHook {
        id: id.to_owned(),
        name: name.to_owned(),
        event: event.to_owned(),
        matcher: matcher.map(str::to_owned),
        command: command.to_owned(),
        timeout_sec,
    }
}

/// An MCP server the fixtures start by a command.
pub(super) fn stdio_server(id: &str, name: &str, command: &str) -> ResolvedMcpServer {
    ResolvedMcpServer {
        id: id.to_owned(),
        name: name.to_owned(),
        transport: McpTransport::Stdio,
        command: Some(command.to_owned()),
        args: None,
        cwd: None,
        env: IndexMap::new(),
        url: None,
        headers: IndexMap::new(),
        advanced: Map::new(),
    }
}

/// One entry of an env or header map.
pub(super) fn entry(key: &str, value: &str) -> IndexMap<String, String> {
    IndexMap::from([(key.to_owned(), value.to_owned())])
}

/// The keys of an object literal.
pub(super) fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(fields) => fields,
        _ => Map::new(),
    }
}

/// The profile's own files that both fixtures have: a skill with an extra file, and a command.
pub(super) async fn write_skill_and_command(profile_dir: &str) -> Result<(ResolvedSkill, ResolvedCommand)> {
    let skill_dir = join(&[profile_dir, "skills", "sk1"]);
    let skill_file = join(&[&skill_dir, "SKILL.md"]);
    write(&skill_file, "---\nname: review\ndescription: Review code\n---\nReview it.\n").await?;
    write(&join(&[&skill_dir, "notes.md"]), "notes\n").await?;
    let command_file = join(&[profile_dir, "commands", "c1.md"]);
    write(&command_file, "---\ndescription: Open a PR\n---\nOpen a PR.\n").await?;
    let skill = ResolvedSkill {
        id: "sk1".to_owned(),
        name: "review".to_owned(),
        description: Some("Review code".to_owned()),
        dir: skill_dir,
        skill_file,
    };
    let command =
        ResolvedCommand { id: "c1".to_owned(), name: "git/pr".to_owned(), description: Some("Open a PR".to_owned()), file: command_file };
    Ok((skill, command))
}

/// Writes the fixture's files under `root`.
pub async fn make_claude_profile_fixture(root: &str, settings: ResolvedAgentSettings) -> Result<ClaudeProfileFixture> {
    let profile_dir = join(&[root, "profile"]);
    let (skill, command) = write_skill_and_command(&profile_dir).await?;

    let plugin_cache_dir = join(&[&profile_dir, "plugins", "pl1"]);
    let plugin = |parts: &[&str]| join(&[&[plugin_cache_dir.as_str()], parts].concat());
    let manifest = json::stringify(&json!({ "name": "toolbox", "version": "1.2.0" }));
    write(&plugin(&[".claude-plugin", "plugin.json"]), &format!("{manifest}\n")).await?;
    write(&plugin(&["skills", "lint", "SKILL.md"]), "---\nname: lint\ndescription: Lint\n---\nLint.\n").await?;
    write(&plugin(&["commands", "fmt.md"]), "---\ndescription: Format\n---\nFormat.\n").await?;
    write(&plugin(&["bin", "db"]), "#!/bin/sh\n").await?;
    let db = json!({ "command": "${CLAUDE_PLUGIN_ROOT}/bin/db", "args": ["--data", "${CLAUDE_PLUGIN_DATA}", "${HOME}"] });
    write(&plugin(&[".mcp.json"]), &format!("{}\n", json::stringify(&json!({ "mcpServers": { "db": db } })))).await?;

    let resolved = ResolvedAgentProfile {
        profile_id: "p1".to_owned(),
        revision: "3".to_owned(),
        name: "Dev Kit".to_owned(),
        agent: SessionProfileAgentId::Claude,
        settings,
        instructions: "Be brief.\n".to_owned(),
        skills: vec![skill],
        commands: vec![command],
        mcp_servers: vec![
            ResolvedMcpServer {
                args: Some(vec!["--fast".to_owned()]),
                env: entry("API_KEY", FIXTURE_SECRETS.env),
                ..stdio_server("m1", "search", "search-mcp")
            },
            ResolvedMcpServer {
                transport: McpTransport::Http,
                command: None,
                url: Some("https://docs.example/mcp".to_owned()),
                headers: entry("Authorization", FIXTURE_SECRETS.header),
                advanced: fields(json!({ "timeout": 5000 })),
                ..stdio_server("m2", "docs", "")
            },
            stdio_server("m3", "orquester", "fake"),
        ],
        hooks: vec![
            hook("h1", "pre", "PreToolUse", Some("Bash"), "echo pre", Some(5.0)),
            hook("h2", "pre2", "PreToolUse", Some("Bash"), "echo two", None),
            hook("h3", "stop", "Stop", None, "echo stop", None),
        ],
        plugins: vec![ResolvedPlugin {
            id: "pl1".to_owned(),
            name: "toolbox-item".to_owned(),
            marketplace: Some("mkt".to_owned()),
            version: Some("1.2.0".to_owned()),
            cache_dir: plugin_cache_dir.clone(),
        }],
        skipped: vec![],
    };
    Ok(ClaudeProfileFixture { root: root.to_owned(), resolved, plugin_cache_dir, warnings: Rc::default() })
}
