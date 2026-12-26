//! Port of apps/daemon/src/session-profiles/preparers/codex.test.ts
use super::*;
use crate::session_profiles::contributions::codex::codex_profile_launch_contribution;
use crate::session_profiles::launch::ProfileLaunchContribution;
use crate::session_profiles::lifecycle::lifecycle_test::{Logs, homes_in};
use crate::session_profiles::manifest::codex::CODEX_PREPARED_SECTION_SCHEMA;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_agent_profile_infra_1::agent_profile::infra::frontmatter::frontmatter_to_json;
use orq_root_3::session_profiles::resolve::ResolvedAgentProfile;
use rt::testing::{TempDir, fixture_path, temp_dir};
use serde_json::json;

const SECRET: &str = "ghp_PROFILE_SECRET_VALUE";

const GLOBAL_CONFIG: &str = r#"model = "gpt-5.5"
approval_policy = "on-request"
sqlite_home = "/somewhere/else"
notify = ["notify-send"]

[features]
apps = true
codex_hooks = true

[projects."/work/repo"]
trust_level = "trusted"

[mcp_servers.global-db]
command = "db-mcp"

[plugins."superpowers@openai-curated"]
enabled = true

[[skills.config]]
path = "/home/u/.agents/skills/pdf/SKILL.md"
enabled = false

[hooks.state."/home/u/.codex/hooks.json:stop:0:0"]
enabled = true
trusted_hash = "sha256:global"
"#;

/// Each test's own daemon user, account and profile (TS shares one).
struct Fixture {
    root: TempDir,
    homes: AgentHomes,
}

impl Fixture {
    fn new() -> Self {
        let root = temp_dir("codex-preparer-");
        let homes = homes_in(&root.join("home"));
        root.write("home/.codex/sessions/rollout-old.jsonl", "{}\n");
        root.write("home/.codex/config.toml", GLOBAL_CONFIG);
        root.write("home/.codex/auth.json", "{\"system\":true}\n");
        root.write("home/.codex/.personality_migration", "v1\n");
        // A managed account home: its own login, `sessions` linked to the shared one (agent_accounts.rs).
        root.write("appdir/daemon/agent-accounts/codex/acc1/home/auth.json", "{\"account\":\"acc1\"}\n");
        let fixture = Self { root, homes };
        fs::sync::symlink(&join(&[&fixture.homes.codex_home, "sessions"]), &join(&[&fixture.account_home(), "sessions"])).unwrap();

        // The profile's source items.
        let root = &fixture.root;
        root.write("profile/skills/s1/SKILL.md", "---\nname: video-cut\ndescription: Cut video\n---\nCut it.\n");
        root.write("profile/skills/s1/scripts/run.sh", "echo cut\n");
        let command = "---\ndescription: Open a PR\nargument-hint: '[title]'\n---\nOpen a pull request for $ARGUMENTS.\n";
        root.write("profile/commands/c1.md", command);
        root.write("profile/plugins/p1/.codex-plugin/plugin.json", "{\"name\":\"render\"}\n");
        fixture.fake_codex("codex", &format!("FAKE_SEED_LOG='{}'", root.join("seed.log")));
        fixture
    }

    /// A `codex` that runs the seeding fake with `env`; its path.
    fn fake_codex(&self, name: &str, env: &str) -> String {
        let (node, fake) = (rt::process::node_path(), fixture_path("agent-isolation/testing/fake-codex-seed.mjs"));
        let bin = self.root.write(name, format!("#!/bin/sh\n{env} exec '{node}' '{fake}' \"$@\"\n"));
        fs::sync::chmod(&bin, 0o755).unwrap();
        bin
    }

    fn account_home(&self) -> String {
        self.root.join("appdir/daemon/agent-accounts/codex/acc1/home")
    }

    fn resolved(&self, overrides: Value) -> ResolvedAgentProfile {
        let profile = |path: &str| self.root.join(&format!("profile/{path}"));
        let mut resolved = json!({
            "profileId": "editor",
            "revision": "3",
            "name": "Editor",
            "agent": "codex",
            "settings": { "hideBuiltinSkills": true, "claudeWorkflowTool": true },
            "instructions": "# Editor\nYou edit videos.\n",
            "skills": [{ "id": "s1", "name": "video-cut", "dir": profile("skills/s1"), "skillFile": profile("skills/s1/SKILL.md") }],
            "commands": [{ "id": "c1", "name": "git/pr", "file": profile("commands/c1.md") }],
            "mcpServers": [
                {
                    "id": "m1", "name": "github", "transport": "stdio", "command": "gh-mcp", "args": ["--stdio"],
                    "env": { "GITHUB_TOKEN": SECRET }, "headers": {}, "advanced": {},
                },
                {
                    "id": "m2", "name": "docs", "transport": "http", "url": "https://docs.example/mcp",
                    "env": {}, "headers": { "Authorization": format!("Bearer {SECRET}") }, "advanced": { "tool_timeout_sec": 30 },
                },
            ],
            "hooks": [{ "id": "h1", "name": "lint", "event": "PostToolUse", "matcher": "apply_patch", "command": "lint.sh", "timeoutSec": 20 }],
            "plugins": [{ "id": "p1", "name": "render", "marketplace": "studio", "version": "1.2.0", "cacheDir": profile("plugins/p1") }],
            "skipped": [],
        });
        json::spread(resolved.as_object_mut().unwrap(), &overrides);
        json::from_value(resolved).unwrap()
    }

    fn context(&self, resolved: Value) -> SessionProfilePrepareContext {
        let staging_dir = self.root.join("appdir/daemon/session-profiles/staging/editor.codex.1");
        fs::sync::mkdir(&staging_dir, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
        SessionProfilePrepareContext {
            resolved: self.resolved(resolved),
            agent: SessionProfileAgentId::Codex,
            account_key: "acc1".into(),
            account_home: Some(self.account_home()),
            system_homes: self.homes.clone(),
            staging_dir,
            prepared_dir: self.root.join("appdir/daemon/session-profiles/prepared/editor/codex/acc1/v-1"),
            previous_prepared_dir: None,
            appdir: self.root.join("appdir"),
            cli_bin: Some(self.root.join("codex")),
            logger: Rc::new(Logs::default()),
            signal: None,
        }
    }
}

async fn read(path: &[&str]) -> String {
    fs::read_file_to_string(&join(path)).await.unwrap()
}

async fn config_of(ctx: &SessionProfilePrepareContext) -> Value {
    parse_toml(&read(&[&ctx.staging_dir, "config.toml"]).await).unwrap().to_json().unwrap().into()
}

async fn unusable(home: &str) -> Option<String> {
    CodexPreparer.unusable_reason(home).await.unwrap()
}

/// prepares per account and tracks the Global config.toml
#[test]
fn prepares_per_account_and_tracks_the_global_config() {
    assert!(CodexPreparer.per_account());
    let system_homes = homes_in("/home/u");
    let ctx = SessionProfilePrepareInputsContext {
        agent: SessionProfileAgentId::Codex,
        account_key: "acc1".into(),
        account_home: Some("/acc1".into()),
        system_homes,
        appdir: "/appdir".into(),
    };
    assert_eq!(CodexPreparer.inputs(&ctx), ["/home/u/.codex/config.toml"]);
}

/// builds the isolated home: config, instructions, skills, commands as skills, hooks with trust, plugins, links, seeded DB
#[rt::test]
async fn builds_the_isolated_home() {
    let fx = Fixture::new();
    let ctx = fx.context(json!({}));
    let section = CodexPreparer.prepare(&ctx).await.unwrap();
    CodexPreparer.validate(&ctx).await.unwrap();
    let home = ctx.staging_dir.as_str();

    // The manifest section.
    assert_eq!(
        CODEX_PREPARED_SECTION_SCHEMA.parse(&json::to_value(&section)).unwrap(),
        json!({
            "stateDbFile": CODEX_STATE_DB_FILE,
            "hideBuiltinSkills": true,
            "skills": ["video-cut", "git-pr"],
            "mcpServers": ["github", "docs"],
            "plugins": ["render@studio"],
            "hooks": 1,
            "userSkillRoots": [fx.root.join("home/.agents/skills"), fx.root.join("home/.agents/plugins")],
        })
    );

    // config.toml: Global's runtime settings, none of its items, the recipe and the profile's items.
    let config_text = read(&[home, "config.toml"]).await;
    assert_eq!(fs::stat(&join(&[home, "config.toml"])).await.unwrap().mode & 0o777, 0o600);
    let hooks_path = join(&[&ctx.prepared_dir, "hooks.json"]);
    let script_path = agent_hook_script_path(&daemon_config_dir(&ctx.appdir));
    let trust = |label: &str, handler: Value, matcher: Option<&str>| {
        json!({ "enabled": true, "trusted_hash": codex_hook_hash(label, handler.as_object().unwrap(), matcher).unwrap() })
    };
    let lint = json!({ "type": "command", "command": "lint.sh", "timeout": 20 });
    let mut state = Map::from_iter([(format!("{hooks_path}:post_tool_use:0:0"), trust("post_tool_use", lint, Some("apply_patch")))]);
    for (event, label, matcher) in [
        ("PostToolUse", "post_tool_use", Some("*")),
        ("SessionStart", "session_start", None),
        ("UserPromptSubmit", "user_prompt_submit", None),
        ("PreToolUse", "pre_tool_use", Some("*")),
        ("PermissionRequest", "permission_request", Some("*")),
        ("Stop", "stop", None),
    ] {
        let handler = json!({ "type": "command", "command": format!("'{script_path}' codex {event}"), "timeout": 10 });
        let group = usize::from(label == "post_tool_use");
        state.insert(format!("{hooks_path}:{label}:{group}:0"), trust(label, handler, matcher));
    }
    let expected = json!({
        "model": "gpt-5.5",
        "approval_policy": "on-request",
        "notify": ["notify-send"],
        "features": { "apps": false, "codex_hooks": true, "remote_plugin": false },
        "projects": { "/work/repo": { "trust_level": "trusted" } },
        "skills": { "bundled": { "enabled": false } },
        "mcp_servers": {
            "github": { "command": "gh-mcp", "args": ["--stdio"], "env": { "GITHUB_TOKEN": SECRET } },
            "docs": { "url": "https://docs.example/mcp", "http_headers": { "Authorization": format!("Bearer {SECRET}") }, "tool_timeout_sec": 30 },
        },
        "plugins": { "render@studio": { "enabled": true } },
        "hooks": { "state": state },
    });
    assert!(json::deep_equal(&config_of(&ctx).await, &expected), "{config_text}");
    assert!(!config_text.contains("sqlite_home"), "never the account's DBs");
    assert!(!config_text.contains("global-db") && !config_text.contains("superpowers"), "no Global items");

    // hooks.json: the profile's hook, then Orquester's managed group.
    let hooks = json::parse(&read(&[home, "hooks.json"]).await).unwrap();
    let mut events = json::keys(hooks["hooks"].as_object().unwrap());
    events.sort_unstable();
    assert_eq!(events, ["PermissionRequest", "PostToolUse", "PreToolUse", "SessionStart", "Stop", "UserPromptSubmit"]);
    let commands: Vec<_> =
        hooks["hooks"]["PostToolUse"].as_array().unwrap().iter().map(|group| group["hooks"][0]["command"].as_str().unwrap()).collect();
    assert_eq!(commands, ["lint.sh", &format!("'{script_path}' codex PostToolUse")]);
    assert!(fs::stat(&script_path).await.unwrap().is_file(), "the managed hook script exists");

    // Instructions, skills, commands as skills.
    assert_eq!(read(&[home, "AGENTS.md"]).await, "# Editor\nYou edit videos.\n");
    let mut skills = fs::readdir(&join(&[home, "skills"])).await.unwrap();
    skills.sort();
    assert_eq!(skills, ["git-pr", "video-cut"]);
    assert_eq!(read(&[home, "skills/video-cut/scripts/run.sh"]).await, "echo cut\n");
    let pr = parse_markdown_document(&read(&[home, "skills/git-pr/SKILL.md"]).await, FrontmatterYamlOptions::default()).unwrap();
    assert_eq!(Value::Object(frontmatter_to_json(&pr.frontmatter)), json!({ "name": "git-pr", "description": "Open a PR" }));
    assert_eq!(str16::trim(&pr.body), "Open a pull request for $ARGUMENTS.");

    // The plugin, copied into the cache layout Codex reads.
    assert_eq!(read(&[home, "plugins/cache/studio/render/1.2.0/.codex-plugin/plugin.json"]).await, "{\"name\":\"render\"}\n");

    // Links: the account's login and its sessions; the DB seeded against an EMPTY real sessions/ with no login in the home yet.
    let account_home = fx.account_home();
    assert_eq!(fs::readlink(&join(&[home, "auth.json"])).await.unwrap(), join(&[&account_home, "auth.json"]));
    assert_eq!(fs::readlink(&join(&[home, "sessions"])).await.unwrap(), join(&[&account_home, "sessions"]));
    assert!(fs::lstat(&join(&[home, CODEX_STATE_DB_FILE])).await.unwrap().is_file());
    let log = read(&[&fx.root, "seed.log"]).await;
    let events = log.lines().filter(|line| !line.is_empty()).map(|line| json::parse(line).unwrap());
    let init = events.rev().find(|line| line["event"] == "initialize").unwrap();
    assert_eq!((&init["sessions"], &init["auth"]), (&json!("empty-dir"), &json!(false)));
    assert_eq!(read(&[home, ".personality_migration"]).await, "v1\n");

    // Global untouched.
    assert_eq!(read(&[&fx.homes.codex_home, "config.toml"]).await, GLOBAL_CONFIG);
    assert_eq!(read(&[&account_home, "auth.json"]).await, "{\"account\":\"acc1\"}\n");
    assert_eq!(fs::readdir(&join(&[&fx.homes.codex_home, "sessions"])).await.unwrap(), ["rollout-old.jsonl"]);

    // Usable while seeded; not once the DB is gone.
    assert_eq!(unusable(home).await, None);
    let profile = HostThreadProfile { profile_id: "editor".into(), revision: "3".into(), prepared_dir: home.into() };
    let env = Some(Env::from([("CODEX_HOME".to_owned(), home.to_owned())]));
    let contribution = ProfileLaunchContribution { env, home_path: Some(home.into()), ..Default::default() };
    assert_eq!(codex_profile_launch_contribution(&profile).await.unwrap(), contribution);
    fs::unlink(&join(&[home, CODEX_STATE_DB_FILE])).await.unwrap();
    assert!(unusable(home).await.unwrap().contains("state DB"));
    assert!(codex_profile_launch_contribution(&profile).await.unwrap_err().message().contains("not seeded"));
}

/// without Codex plugins: plugins feature off; built-ins shown when the profile says so; no instructions file
#[rt::test]
async fn without_codex_plugins_the_plugins_feature_is_off() {
    let fx = Fixture::new();
    let ctx = fx.context(json!({
        "plugins": [], "instructions": "", "settings": { "hideBuiltinSkills": false, "claudeWorkflowTool": true }, "hooks": [], "mcpServers": [],
    }));
    CodexPreparer.prepare(&ctx).await.unwrap();
    let config = config_of(&ctx).await;
    let features = json!({ "apps": false, "codex_hooks": true, "remote_plugin": false, "plugins": false });
    assert!(json::deep_equal(&config["features"], &features), "{config}");
    for absent in ["skills", "mcp_servers", "plugins"] {
        assert_eq!(config.get(absent), None, "{absent}");
    }
    assert!(!exists(&join(&[&ctx.staging_dir, "AGENTS.md"])).await);
}

/// the System account links the system home's login and history
#[rt::test]
async fn the_system_account_links_the_system_homes_login_and_history() {
    let fx = Fixture::new();
    let ctx = SessionProfilePrepareContext { account_home: Some(fx.homes.codex_home.clone()), ..fx.context(json!({})) };
    CodexPreparer.prepare(&ctx).await.unwrap();
    CodexPreparer.validate(&ctx).await.unwrap();
    for name in ["auth.json", "sessions"] {
        assert_eq!(fs::readlink(&join(&[&ctx.staging_dir, name])).await.unwrap(), join(&[&fx.homes.codex_home, name]));
    }
}

/// an account home without sessions/ yet links the shared one every account home links to
#[rt::test]
async fn an_account_home_without_sessions_links_the_shared_one() {
    let fx = Fixture::new();
    let fresh = fx.root.join("fresh-account/home");
    fs::mkdir(&fresh, MkdirOptions::RECURSIVE).await.unwrap();
    let ctx = SessionProfilePrepareContext { account_home: Some(fresh.clone()), ..fx.context(json!({})) };
    CodexPreparer.prepare(&ctx).await.unwrap();
    assert_eq!(fs::readlink(&join(&[&ctx.staging_dir, "sessions"])).await.unwrap(), join(&[&fx.homes.codex_home, "sessions"]));
    assert_eq!(fs::readlink(&join(&[&ctx.staging_dir, "auth.json"])).await.unwrap(), join(&[&fresh, "auth.json"]));
}

/// fails without a codex binary, and when the seed cannot create the state DB
#[rt::test]
async fn fails_without_a_codex_binary_and_when_the_seed_cannot_create_the_state_db() {
    let fx = Fixture::new();
    let ctx = SessionProfilePrepareContext { cli_bin: None, ..fx.context(json!({})) };
    assert!(CodexPreparer.prepare(&ctx).await.unwrap_err().message().contains("not installed"));
    let ctx = SessionProfilePrepareContext { cli_bin: Some(fx.fake_codex("codex-nodb", "FAKE_SEED_DB=")), ..ctx };
    let error = CodexPreparer.prepare(&ctx).await.unwrap_err();
    assert!(error.message().contains("state DB name may have changed"), "{error}");
    assert!(!exists(&join(&[&ctx.staging_dir, "auth.json"])).await, "no login linked into a failed home");
}

/// never leaves a secret value in a failure reason or a log line
#[rt::test]
async fn never_leaves_a_secret_value_in_a_log_line() {
    let fx = Fixture::new();
    let bad = json!({ "id": "m3", "name": "bad", "transport": "stdio", "command": "", "env": { "TOKEN": SECRET }, "headers": {}, "advanced": {} });
    let logs = Rc::new(Logs::default());
    let ctx = SessionProfilePrepareContext { logger: logs.clone(), ..fx.context(json!({ "mcpServers": [bad] })) };
    CodexPreparer.prepare(&ctx).await.unwrap();
    let lines = logs.lines();
    assert!(lines.iter().any(|line| line.contains("\"bad\"")));
    assert!(!lines.join("\n").contains(SECRET));
    assert_eq!(config_of(&ctx).await.get("mcp_servers"), None);
}
