//! Port of apps/daemon/src/agent-profile/adapters/claude/index.test.ts
use super::{ClaudeProfileAdapter, ClaudeProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterMutationResult, AdapterSnapshot, AgentHomes, KeepBothRequest, KeepBothTaken, PortableItem, ProfileAdapter, ProfileAdapterContext,
    ProfileLogger,
};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_2::agent_profile::infra::{
    FrontmatterYamlOptions, MarkdownDocument, ProfileBackups, ProfileBackupsOptions, ProfileStash, ProfileStashOptions, frontmatter_to_json,
    parse_markdown_document,
};
use orq_api_5::api_pkg::{
    HookView, MarketplacePluginEntry, McpServerView, ProfileConflictPolicy, ProfileCopyableKind, ProfileItem, ProfileItemDetail, ProfileItemDraft,
    ProfileItemKind, ProfileItemSourceType,
};
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_stash_dir};
use rt::date::Date;
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Value};
use rt::path::{dirname, join};
use rt::process::exec_file;
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::collections::HashSet;
use std::fmt::Debug;
use std::rc::Rc;

use ProfileConflictPolicy::{Fail, KeepBoth, Replace};

// Placeholder secrets: the fixture's env and header values. None may ever appear in a snapshot, a readItem answer or an error message.
const SECRETS: [&str; 3] = ["centur-password-PLACEHOLDER", "jira-token-PLACEHOLDER", "Bearer remote-token-PLACEHOLDER"];

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

struct Fixture {
    _dir: TempDir,
    root: String,
    home: String,
    claude_dir: String,
    claude_json: String,
    settings_path: String,
    appdir: String,
    bin: String,
    adapter: ClaudeProfileAdapter,
    managed_hook_script: String,
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn read_json(path: &str) -> Value {
    json::parse(&read(path).await).unwrap()
}
async fn write_text(path: &str, text: &str) {
    fs::mkdir(&dirname(path), MkdirOptions::RECURSIVE).await.unwrap();
    fs::write_file(path, text).await.unwrap();
}
async fn write_json(path: &str, value: &Value) {
    write_text(path, &format!("{}\n", json::stringify_pretty(value, 2))).await;
}
async fn write_json_0600(path: &str, value: &Value) {
    write_json(path, value).await;
    fs::chmod(path, 0o600).await.unwrap();
}
async fn is_gone(path: &str) -> bool {
    fs::stat(path).await.is_err_and(|error| error.code() == Some("ENOENT"))
}
fn document(text: &str) -> MarkdownDocument {
    parse_markdown_document(text, FrontmatterYamlOptions::default()).unwrap()
}
async fn frontmatter(path: &str) -> Value {
    frontmatter_to_json(&document(&read(path).await).frontmatter).into()
}

/// A fake `claude` CLI: appends `{argv, home, cwd, claudeConfigDir}` to `$HOME/argv.log` and mimics what the real CLI changes on disk.
const FAKE_CLAUDE_SCRIPT: &str = r#"#!/usr/bin/env node
const fs = require("node:fs");
const path = require("node:path");
const args = process.argv.slice(2);
const home = process.env.HOME;
fs.appendFileSync(path.join(home, "argv.log"), JSON.stringify({ argv: args, home, cwd: process.cwd(), claudeConfigDir: process.env.CLAUDE_CONFIG_DIR ?? null }) + "\n");
const pluginsDir = path.join(home, ".claude", "plugins");
const installedPath = path.join(pluginsDir, "installed_plugins.json");
const knownPath = path.join(pluginsDir, "known_marketplaces.json");
const read = (p) => JSON.parse(fs.readFileSync(p, "utf8"));
const write = (p, v) => fs.writeFileSync(p, JSON.stringify(v, null, 2));
if (args[0] === "plugin" && args[1] === "install") {
  if (args[2] === "broken@claude-plugins-official") { process.stderr.write("Plugin not found; token=abc123secret\n"); process.exit(1); }
  const doc = read(installedPath);
  const [name, mp] = args[2].split("@");
  const installPath = path.join(pluginsDir, "cache", mp, name, "1.0.0");
  fs.mkdirSync(path.join(installPath, ".claude-plugin"), { recursive: true });
  fs.writeFileSync(path.join(installPath, ".claude-plugin", "plugin.json"), JSON.stringify({ name, version: "1.0.0", description: "Installed by the fake" }));
  doc.plugins[args[2]] = [{ scope: "user", installPath, version: "1.0.0", installedAt: "2026-09-28T00:00:00.000Z", lastUpdated: "2026-09-28T00:00:00.000Z" }];
  write(installedPath, doc);
} else if (args[0] === "plugin" && args[1] === "uninstall") {
  const doc = read(installedPath);
  delete doc.plugins[args[2]];
  write(installedPath, doc);
} else if (args[0] === "plugin" && args[1] === "marketplace" && args[2] === "add") {
  const doc = read(knownPath);
  doc["acme-tools"] = { source: { source: "github", repo: args[3] }, installLocation: path.join(pluginsDir, "marketplaces", "acme-tools"), lastUpdated: "2026-09-28T00:00:00.000Z" };
  write(knownPath, doc);
} else if (args[0] === "plugin" && args[1] === "marketplace" && args[2] === "remove") {
  const doc = read(knownPath);
  delete doc[args[3]];
  write(knownPath, doc);
}
"#;

async fn fixture() -> Fixture {
    let dir = temp_dir("orquester-claude-profile-");
    let root = fs::realpath(&dir).await.unwrap();
    let home = join(&[&root, "home"]);
    let claude_dir = join(&[&home, ".claude"]);
    let claude_json = join(&[&home, ".claude.json"]);
    let appdir = join(&[&root, "appdir"]);
    let settings_path = join(&[&claude_dir, "settings.json"]);
    let managed_hook_script = join(&[&appdir, "daemon", "hooks", "agent-hook.sh"]);
    let managed_hooks = |event: &str| json!([{ "type": "command", "command": format!("'{managed_hook_script}' claude {event}"), "timeout": 10 }]);

    // ~/.claude.json: Claude's live state, shaped like a real host's (values replaced).
    let live = json!({
        "numStartups": 312,
        "installMethod": "native",
        "autoUpdates": false,
        "projects": { "/srv/app": { "allowedTools": [], "hasTrustDialogAccepted": true, "mcpServers": {} } },
        "mcpServers": {
            "centur": {
                "type": "stdio",
                "command": "/usr/bin/node",
                "args": ["/opt/mcp/centur-mcp/dist/index.js"],
                "env": { "CENTUR_EMAIL": "owner@example.com", "CENTUR_PASSWORD": SECRETS[0], "CENTUR_API_URL": "https://centur.example" }
            },
            "jira-cloud": {
                "type": "stdio",
                "command": "/usr/bin/node",
                "args": ["/opt/mcp/jira/build/index.js"],
                "env": { "JIRA_API_TOKEN": SECRETS[1], "JIRA_EMAIL": "owner@example.com", "JIRA_HOST": "https://example.atlassian.net" }
            },
            "remote": {
                "type": "streamable-http",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": SECRETS[2] },
                "oauth": { "clientId": "x" }
            }
        },
        "oauthAccount": { "emailAddress": "owner@example.com", "organizationUuid": "00000000-0000-0000-0000-000000000000" },
        "skillUsage": { "handoff": { "usageCount": 3 } }
    });
    write_json_0600(&claude_json, &live).await;

    // settings.json: Orquester's managed groups, a user hook, and keys the adapter does not own.
    let settings = json!({
        "skillListingBudgetFraction": 0.02,
        "env": { "MCP_TIMEOUT": "60000" },
        "attribution": { "commit": "", "pr": "", "sessionUrl": false },
        "model": "opus",
        "deniedMcpServers": [{ "serverName": "claude.ai Gmail" }, { "serverName": "claude.ai Google Drive" }],
        "hooks": {
            "UserPromptSubmit": [
                { "matcher": "", "hooks": [{ "type": "command", "command": "python3 $HOME/.claude/hooks/reinject-claude-md.py", "timeout": 10 }] },
                { "hooks": managed_hooks("UserPromptSubmit") }
            ],
            "PreToolUse": [{ "matcher": "*", "hooks": managed_hooks("PreToolUse") }],
            "Stop": [{ "hooks": managed_hooks("Stop") }]
        },
        "enabledPlugins": { "superpowers@claude-plugins-official": true, "rust-analyzer-lsp@claude-plugins-official": false },
        "extraKnownMarketplaces": {
            "claude-plugins-official": { "source": { "source": "github", "repo": "anthropics/claude-plugins-official" } }
        },
        "tui": "fullscreen",
        "theme": "dark"
    });
    write_json_0600(&settings_path, &settings).await;

    write_text(&join(&[&claude_dir, "CLAUDE.md"]), "# Global rules\n\nBe brief.\n").await;

    // Skills: a plain one, a symlinked one, and Claude's own synced/ directory.
    let handoff = "---\nname: handoff\ndescription: Creates a handoff document\n---\nWrite the handoff.\n";
    write_text(&join(&[&claude_dir, "skills/handoff/SKILL.md"]), handoff).await;
    let shared_skill = join(&[&root, "skill-sources", "chdb-sql"]);
    write_text(&join(&[&shared_skill, "SKILL.md"]), "---\nname: chdb-sql\ndescription: SQL on files\n---\nUse chDB.\n").await;
    write_text(&join(&[&shared_skill, "references/functions.md"]), "fns\n").await;
    fs::symlink(&shared_skill, &join(&[&claude_dir, "skills/chdb-sql"])).await.unwrap();
    write_text(&join(&[&claude_dir, "skills/synced/.bucket-0c8117d0"]), "").await;

    // Commands.
    write_text(&join(&[&claude_dir, "commands/review.md"]), "---\ndescription: Review the diff\n---\nReview $ARGUMENTS\n").await;
    write_text(&join(&[&claude_dir, "commands/git/pr.md"]), "Open a PR.\n").await;

    // Plugins: installed, enabled by default, explicitly off, and one whose cache is gone.
    let plugins_dir = join(&[&claude_dir, "plugins"]);
    let cache = |name: &str, version: &str| join(&[&plugins_dir, "cache/claude-plugins-official", name, version]);
    let superpowers = cache("superpowers", "6.4.1");
    let manifest = json!({ "name": "superpowers", "description": "Core skills library", "version": "6.4.1" });
    write_json(&join(&[&superpowers, ".claude-plugin/plugin.json"]), &manifest).await;
    let brainstorming = "---\nname: brainstorming\ndescription: Explore intent first\n---\nBody\n";
    write_text(&join(&[&superpowers, "skills/brainstorming/SKILL.md"]), brainstorming).await;
    let start = json!({ "type": "command", "command": "${CLAUDE_PLUGIN_ROOT}/hooks/start" });
    let hooks = json!({ "hooks": { "SessionStart": [{ "matcher": "startup", "hooks": [start] }] } });
    write_json(&join(&[&superpowers, "hooks/hooks.json"]), &hooks).await;
    let hookify = cache("hookify", "fbe07fb6ce7d");
    write_json(&join(&[&hookify, ".claude-plugin/plugin.json"]), &json!({ "name": "hookify", "description": "Hook rules" })).await;
    write_text(&join(&[&hookify, "commands/hookify.md"]), "---\ndescription: Create a rule\n---\nBody\n").await;
    write_text(&join(&[&hookify, "agents/analyzer.md"]), "agent\n").await;
    let rules = json!({ "mcpServers": { "rules": { "command": "node", "args": ["server.js"], "env": { "RULES_KEY": "k" } } } });
    write_json(&join(&[&hookify, ".mcp.json"]), &rules).await;
    let rust = cache("rust-analyzer-lsp", "1.0.0");
    write_json(&join(&[&rust, ".claude-plugin/plugin.json"]), &json!({ "name": "rust-analyzer-lsp", "version": "1.0.0" })).await;
    let record = |install_path: &str, version: &str| {
        json!([{
            "scope": "user", "installPath": install_path, "version": version,
            "installedAt": "2026-06-20T18:21:13.069Z", "lastUpdated": "2026-09-28T13:39:46.832Z"
        }])
    };
    let installed = json!({
        "version": 2,
        "plugins": {
            "superpowers@claude-plugins-official": record(&superpowers, "6.4.1"),
            "hookify@claude-plugins-official": record(&hookify, "fbe07fb6ce7d"),
            "rust-analyzer-lsp@claude-plugins-official": record(&rust, "1.0.0"),
            "codex@openai-codex": record(&join(&[&root, "gone/codex/1.0.6"]), "1.0.6"),
            "project-only@claude-plugins-official": [{ "scope": "project", "projectPath": "/srv/app", "installPath": rust, "version": "1.0.0" }]
        }
    });
    write_json(&join(&[&plugins_dir, "installed_plugins.json"]), &installed).await;
    let official_dir = join(&[&plugins_dir, "marketplaces/claude-plugins-official"]);
    let catalog = json!({
        "name": "claude-plugins-official",
        "plugins": [
            { "name": "superpowers", "description": "Core skills library", "source": "./plugins/superpowers" },
            { "name": "frontend-design", "description": "Design guidance", "version": "1.2.0" },
            { "name": "hookify" }
        ]
    });
    write_json(&join(&[&official_dir, ".claude-plugin/marketplace.json"]), &catalog).await;
    let known = json!({
        "claude-plugins-official": {
            "source": { "source": "github", "repo": "anthropics/claude-plugins-official" },
            "installLocation": official_dir,
            "lastUpdated": "2026-09-28T17:19:04.445Z"
        },
        "openai-codex": {
            "source": { "source": "github", "repo": "openai/codex-plugin-cc" },
            "installLocation": join(&[&root, "gone/openai-codex"]),
            "lastUpdated": "2026-07-25T01:55:01.803Z"
        }
    });
    write_json(&join(&[&plugins_dir, "known_marketplaces.json"]), &known).await;

    // The fake CLI. Another process writes the executable: a child forked by a parallel test would briefly hold our own write descriptor
    // (ETXTBSY).
    let (source, bin) = (join(&[&root, "bin/source"]), join(&[&root, "bin/claude"]));
    write_text(&source, FAKE_CLAUDE_SCRIPT).await;
    exec_file("install", &["-m", "755", &source, &bin], Default::default()).await.unwrap();

    let adapter = make_adapter(&home, &claude_dir, &appdir, Some(&bin));
    Fixture { _dir: dir, root, home, claude_dir, claude_json, settings_path, appdir, bin, adapter, managed_hook_script }
}

fn make_adapter(home: &str, claude_dir: &str, appdir: &str, bin: Option<&str>) -> ClaudeProfileAdapter {
    let ctx = ProfileAdapterContext {
        homes: AgentHomes {
            home: home.to_owned(),
            claude_dir: claude_dir.to_owned(),
            claude_json: join(&[home, ".claude.json"]),
            codex_home: join(&[home, ".codex"]),
            grok_home: join(&[home, ".grok"]),
            opencode_dir: join(&[home, ".config", "opencode"]),
            agents_skills_dir: join(&[home, ".agents", "skills"]),
        },
        appdir: appdir.to_owned(),
        bin: bin.map(str::to_owned),
        account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
        logger: Rc::new(Quiet),
        now: Rc::new(|| Date::parse("2026-09-28T12:00:00.000Z")),
    };
    let backups = ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(appdir), now: None });
    ClaudeProfileAdapter::new(ctx, ClaudeProfileAdapterDeps::new(Rc::new(backups), Rc::new(stash_of(appdir))))
}
fn stash_of(appdir: &str) -> ProfileStash {
    ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(appdir), ..Default::default() })
}

fn draft(value: Value) -> ProfileItemDraft {
    json::from_value(value).unwrap()
}
fn by_id(snapshot: &AdapterSnapshot, id: &str) -> ProfileItem {
    let ids = || snapshot.items.iter().map(|item| item.id.as_str()).collect::<Vec<_>>().join(", ");
    snapshot.items.iter().find(|item| item.id == id).cloned().unwrap_or_else(|| panic!("expected item {id} in {}", ids()))
}

impl Fixture {
    fn path(&self, relative: &str) -> String {
        join(&[&self.claude_dir, relative])
    }
    async fn snapshot(&self) -> AdapterSnapshot {
        self.adapter.snapshot().await.unwrap()
    }
    async fn item(&self, id: &str) -> ProfileItem {
        by_id(&self.snapshot().await, id)
    }
    async fn has(&self, id: &str) -> bool {
        self.snapshot().await.items.iter().any(|item| item.id == id)
    }
    async fn settings(&self) -> Value {
        read_json(&self.settings_path).await
    }
    async fn live(&self) -> Value {
        read_json(&self.claude_json).await
    }
    async fn try_create(&self, value: Value, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        self.adapter.create(draft(value), on_conflict).await
    }
    async fn create(&self, value: Value, on_conflict: ProfileConflictPolicy) -> AdapterMutationResult {
        self.try_create(value, on_conflict).await.unwrap()
    }
    async fn try_update(&self, item: &ProfileItem, value: Value) -> rt::Result<AdapterMutationResult> {
        self.adapter.update(&item.id, &item.revision, draft(value)).await
    }
    async fn update(&self, item: &ProfileItem, value: Value) -> AdapterMutationResult {
        self.try_update(item, value).await.unwrap()
    }
    async fn try_set(&self, item: &ProfileItem, enabled: bool) -> rt::Result<AdapterMutationResult> {
        self.adapter.set_enabled(&item.id, &item.revision, enabled).await
    }
    async fn set(&self, item: &ProfileItem, enabled: bool) -> AdapterMutationResult {
        self.try_set(item, enabled).await.unwrap()
    }
    /// The item as listed now, turned on or off.
    async fn turn(&self, id: &str, enabled: bool) -> AdapterMutationResult {
        self.set(&self.item(id).await, enabled).await
    }
    async fn try_remove(&self, item: &ProfileItem) -> rt::Result<AdapterMutationResult> {
        self.adapter.remove(&item.id, &item.revision).await
    }
    async fn remove(&self, item: &ProfileItem) -> AdapterMutationResult {
        self.try_remove(item).await.unwrap()
    }
    async fn argv_log(&self) -> Vec<Value> {
        let text = fs::read_file_to_string(&join(&[&self.home, "argv.log"])).await.unwrap_or_default();
        text.lines().map(|line| json::parse(line).unwrap()).collect()
    }
    async fn last_argv(&self) -> Value {
        self.argv_log().await.last().unwrap()["argv"].clone()
    }
    async fn marketplace_plugins(&self, marketplace: &str) -> rt::Result<Vec<MarketplacePluginEntry>> {
        self.adapter.list_marketplace_plugins(marketplace).unwrap().await
    }
    async fn keep_both(&self, requests: &[(ProfileCopyableKind, &str)], also_taken: Option<KeepBothTaken>) -> rt::Result<Vec<String>> {
        let requests: Vec<_> = requests.iter().map(|(kind, name)| KeepBothRequest { kind: *kind, name: (*name).to_owned() }).collect();
        self.adapter.keep_both_names(&requests, also_taken.as_ref()).unwrap().await
    }
}

/// The refusal's code, and no secret in its message, which is answered.
#[track_caller]
fn refused<T: Debug>(result: rt::Result<T>, code: &str) -> String {
    let error = result.expect_err("a refusal");
    let refusal = error.downcast_ref::<AgentProfileError>().unwrap_or_else(|| panic!("expected an AgentProfileError, got {error}"));
    assert_eq!(refusal.code.as_str(), code, "{}", refusal.message);
    for secret in SECRETS {
        assert!(!refusal.message.contains(secret), "no secret in an error");
    }
    refusal.message.clone()
}
#[track_caller]
fn assert_no_secrets(text: &str) {
    for secret in SECRETS {
        assert!(!text.contains(secret), "secret leaked: {secret}");
    }
}
fn snapshot_text(snapshot: &AdapterSnapshot) -> String {
    [json::stringify(&snapshot.instructions), json::stringify(&snapshot.items), json::stringify(&snapshot.file_errors)].concat()
}
fn warning_codes(item: &ProfileItem) -> Vec<&str> {
    item.warnings.iter().map(|warning| warning.code.as_str()).collect()
}
fn meta<'a>(item: &'a ProfileItem, key: &str) -> Option<&'a str> {
    item.meta.as_ref()?.get(key).map(String::as_str)
}
fn mcp_view(detail: ProfileItemDetail) -> McpServerView {
    assert_no_secrets(&json::stringify(&detail));
    let ProfileItemDetail::Mcp { mcp, .. } = detail else { panic!("not an mcp detail") };
    mcp
}
fn hook_view(detail: ProfileItemDetail) -> HookView {
    let ProfileItemDetail::Hook { hook, .. } = detail else { panic!("not a hook detail") };
    hook
}

/// the snapshot lists every kind from a realistic ~/.claude, secrets masked
#[rt::test]
async fn the_snapshot_lists_every_kind_from_a_realistic_claude_dir_secrets_masked() {
    let f = fixture().await;
    let snapshot = f.snapshot().await;
    assert_eq!(snapshot.file_errors, []);
    assert_no_secrets(&snapshot_text(&snapshot));

    // Each row's keys go out in the order of the literal that makes it.
    let keys = |id: &str| {
        let row = json::to_value(snapshot.items.iter().find(|item| item.id == id).unwrap());
        row.as_object().unwrap().keys().cloned().collect::<Vec<_>>().join(" ")
    };
    assert_eq!(keys("mcp:centur"), "id kind name enabled toggleable editable deletable source path meta locked warnings revision");
    assert_eq!(keys("mcp:plugin:hookify:rules"), "id kind name toggleable editable deletable source enabled path meta locked warnings revision");

    let ids: Vec<&str> = snapshot.items.iter().map(|item| item.id.as_str()).collect();
    for id in [
        "mcp:centur",
        "mcp:jira-cloud",
        "mcp:remote",
        "mcp:plugin:hookify:rules",
        "skill:handoff",
        "skill:chdb-sql",
        "skill:superpowers:brainstorming",
        "plugin:superpowers@claude-plugins-official",
        "plugin:hookify@claude-plugins-official",
        "plugin:rust-analyzer-lsp@claude-plugins-official",
        "plugin:codex@openai-codex",
        "marketplace:claude-plugins-official",
        "marketplace:openai-codex",
        "command:review",
        "command:git/pr",
        "command:hookify:hookify",
    ] {
        assert!(ids.contains(&id), "missing {id}");
    }
    assert!(!ids.iter().any(|id| id.contains("synced")), "the CLI-owned synced/ dir is not listed");
    assert!(!ids.contains(&"plugin:project-only@claude-plugins-official"), "project-scope plugins are not global");
    assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len(), "ids are unique");

    let centur = by_id(&snapshot, "mcp:centur");
    assert!(centur.enabled);
    assert_eq!(meta(&centur, "transport"), Some("stdio"));
    assert_eq!(meta(&by_id(&snapshot, "mcp:remote"), "transport"), Some("http"), "streamable-http is http");
    let plugin_mcp = by_id(&snapshot, "mcp:plugin:hookify:rules");
    assert_eq!(plugin_mcp.source.r#type, ProfileItemSourceType::Plugin);
    assert_eq!([plugin_mcp.toggleable, plugin_mcp.editable, plugin_mcp.deletable], [false; 3]);

    assert_eq!(meta(&by_id(&snapshot, "skill:chdb-sql"), "symlink"), Some("true"));
    assert_eq!(by_id(&snapshot, "skill:handoff").description.as_deref(), Some("Creates a handoff document"));
    assert!(!by_id(&snapshot, "skill:superpowers:brainstorming").toggleable, "skillOverrides ignores plugin skills");

    assert!(by_id(&snapshot, "plugin:superpowers@claude-plugins-official").enabled);
    assert!(by_id(&snapshot, "plugin:hookify@claude-plugins-official").enabled, "no enabledPlugins entry = default on");
    assert!(!by_id(&snapshot, "plugin:rust-analyzer-lsp@claude-plugins-official").enabled);
    assert_eq!(warning_codes(&by_id(&snapshot, "plugin:codex@openai-codex")), ["plugin-cache-missing"]);
    for (id, want) in [
        ("plugin:hookify@claude-plugins-official", json!({ "commands": 1, "mcpServers": 1, "agents": 1 })),
        ("plugin:superpowers@claude-plugins-official", json!({ "skills": 1, "hooks": 1 })),
    ] {
        let ProfileItemDetail::Plugin { plugin, .. } = f.adapter.read_item(id).await.unwrap() else { panic!("not a plugin detail") };
        assert_eq!(json::to_value(&plugin.provides), want);
    }

    let hooks: Vec<&ProfileItem> = snapshot.items.iter().filter(|item| item.kind == ProfileItemKind::Hook).collect();
    assert_eq!(hooks.len(), 4);
    let (locked, user): (Vec<&ProfileItem>, Vec<_>) = hooks.into_iter().partition(|hook| hook.locked);
    assert_eq!(locked.len(), 3, "every agent-hook.sh group is locked");
    for hook in locked {
        assert_eq!(hook.source.r#type, ProfileItemSourceType::Orquester);
        assert_eq!([hook.toggleable, hook.editable, hook.deletable], [false; 3]);
    }
    let user_hook = user[0];
    assert_eq!(user_hook.name, "python3 $HOME/.claude/hooks/reinject-claude-md.py");
    assert_eq!(meta(user_hook, "event"), Some("UserPromptSubmit"));
    assert!(rt::re!(r"^hook:UserPromptSubmit:[0-9a-f]{16}$").test(&user_hook.id));

    let market = by_id(&snapshot, "marketplace:claude-plugins-official");
    assert_eq!(meta(&market, "source"), Some("anthropics/claude-plugins-official"));
    assert!(!market.toggleable);

    let instructions = &snapshot.instructions;
    assert_eq!((instructions.exists, instructions.lines, &instructions.path), (true, 3, &f.path("CLAUDE.md")));

    let plugins = f.marketplace_plugins("claude-plugins-official").await.unwrap();
    assert_eq!(
        json::to_value(&plugins),
        json!([
            { "name": "superpowers", "description": "Core skills library", "installed": true },
            { "name": "frontend-design", "description": "Design guidance", "version": "1.2.0", "installed": false },
            { "name": "hookify", "installed": true }
        ])
    );
    refused(f.marketplace_plugins("openai-codex").await, "CONFIG_UNREADABLE");
    refused(f.marketplace_plugins("nope").await, "ITEM_NOT_FOUND");
}

/// MCP: create, edit with kept and replaced secrets, rename, off/on through deniedMcpServers, delete
#[rt::test]
async fn mcp_create_edit_with_kept_and_replaced_secrets_rename_off_on_delete() {
    let f = fixture().await;
    let live_before = f.live().await;

    let grafana = json!({
        "kind": "mcp",
        "mcp": {
            "name": "grafana",
            "transport": "stdio",
            "command": "npx",
            "args": ["-y", "mcp-grafana"],
            "env": [{ "key": "GRAFANA_TOKEN", "value": "grafana-SECRET-1" }]
        }
    });
    f.create(grafana, Fail).await;
    let live = f.live().await;
    assert_eq!(
        live["mcpServers"]["grafana"],
        json!({ "type": "stdio", "command": "npx", "args": ["-y", "mcp-grafana"], "env": { "GRAFANA_TOKEN": "grafana-SECRET-1" } })
    );
    for (key, before) in live_before.as_object().unwrap().iter().filter(|(key, _)| *key != "mcpServers") {
        assert_eq!(&live[key], before, "{key} kept");
    }
    assert_eq!(fs::stat(&f.claude_json).await.unwrap().mode & 0o777, 0o600);

    let twin = json!({ "kind": "mcp", "mcp": { "name": "grafana", "transport": "stdio", "command": "x" } });
    refused(f.try_create(twin, Fail).await, "ITEM_EXISTS");
    let both = json!({ "kind": "mcp", "mcp": { "name": "grafana", "transport": "http", "url": "https://g.example/mcp" } });
    assert_eq!(f.create(both, KeepBoth).await.item_ids, ["mcp:grafana-2"]);

    // read_item: keys only.
    let centur = mcp_view(f.adapter.read_item("mcp:centur").await.unwrap());
    assert_eq!(
        json::to_value(&centur.env),
        json!([{ "key": "CENTUR_EMAIL", "set": true }, { "key": "CENTUR_PASSWORD", "set": true }, { "key": "CENTUR_API_URL", "set": true }])
    );
    let remote = mcp_view(f.adapter.read_item("mcp:remote").await.unwrap());
    assert_eq!(json::to_value(&remote.headers), json!([{ "key": "Authorization", "set": true }]));

    // Edit: keep the password, replace the URL, drop the email.
    let edit = json!({
        "kind": "mcp",
        "mcp": {
            "name": "centur",
            "transport": "stdio",
            "command": "/usr/bin/node",
            "args": ["/opt/mcp/centur-mcp/dist/index.js", "--verbose"],
            "env": [{ "key": "CENTUR_PASSWORD", "keep": true }, { "key": "CENTUR_API_URL", "value": "https://centur2.example" }],
            "advanced": { "timeout": 30000 }
        }
    });
    f.update(&f.item("mcp:centur").await, edit).await;
    assert_eq!(
        f.live().await["mcpServers"]["centur"],
        json!({
            "type": "stdio",
            "command": "/usr/bin/node",
            "args": ["/opt/mcp/centur-mcp/dist/index.js", "--verbose"],
            "env": { "CENTUR_PASSWORD": SECRETS[0], "CENTUR_API_URL": "https://centur2.example" },
            "timeout": 30000
        })
    );

    // Keeping a value that does not exist is refused without naming any value.
    let nope = json!({ "kind": "mcp", "mcp": { "name": "centur", "transport": "stdio", "command": "node", "env": [{ "key": "NOPE", "keep": true }] } });
    refused(f.try_update(&f.item("mcp:centur").await, nope).await, "INVALID_ITEM");

    // http edit keeps unknown keys (oauth) and the streamable-http spelling.
    let edit = json!({
        "kind": "mcp",
        "mcp": { "name": "remote", "transport": "http", "url": "https://mcp.example.com/v2", "headers": [{ "key": "Authorization", "keep": true }] }
    });
    f.update(&f.item("mcp:remote").await, edit).await;
    assert_eq!(
        f.live().await["mcpServers"]["remote"],
        json!({
            "type": "streamable-http",
            "url": "https://mcp.example.com/v2",
            "headers": { "Authorization": SECRETS[2] },
            "oauth": { "clientId": "x" }
        })
    );

    // Off: a deny entry; the other deny entries untouched. On: only it removed.
    let settings_before = read(&f.settings_path).await;
    let off = f.turn("mcp:jira-cloud", false).await;
    assert!(off.notes.iter().any(|note| note.contains("jira-cloud")));
    assert_eq!(
        f.settings().await["deniedMcpServers"],
        json!([{ "serverName": "claude.ai Gmail" }, { "serverName": "claude.ai Google Drive" }, { "serverName": "jira-cloud" }])
    );
    let jira = f.item("mcp:jira-cloud").await;
    assert!(!jira.enabled);

    // Rename while off: the deny entry follows.
    let rename = json!({
        "kind": "mcp",
        "mcp": {
            "name": "jira",
            "transport": "stdio",
            "command": "/usr/bin/node",
            "args": ["/opt/mcp/jira/build/index.js"],
            "env": [{ "key": "JIRA_API_TOKEN", "keep": true }]
        }
    });
    f.update(&jira, rename).await;
    let live = f.live().await;
    let names: Vec<&String> = live["mcpServers"].as_object().unwrap().keys().collect();
    assert_eq!(names, ["centur", "jira", "remote", "grafana", "grafana-2"], "renamed in place");
    assert_eq!(live["mcpServers"]["jira"]["env"]["JIRA_API_TOKEN"], SECRETS[1]);
    assert_eq!(f.settings().await["deniedMcpServers"].as_array().unwrap().last(), Some(&json!({ "serverName": "jira" })));

    let renamed = f.item("mcp:jira").await;
    assert!(!renamed.enabled);
    f.set(&renamed, true).await;
    assert_eq!(read(&f.settings_path).await, settings_before, "on/off round trip leaves settings.json byte for byte");

    // Delete.
    f.remove(&f.item("mcp:grafana").await).await;
    let live = f.live().await;
    assert!(live["mcpServers"].get("grafana").is_none());
    assert_eq!(live["numStartups"], 312);
}

/// skills: create, edit, rename, off/on through skillOverrides, delete (a symlink loses only its link)
#[rt::test]
async fn skills_create_edit_rename_off_on_delete_a_symlink_loses_only_its_link() {
    let f = fixture().await;
    let settings_before = read(&f.settings_path).await;
    let skill = |name: &str, frontmatter: Value, body: &str| json!({ "kind": "skill", "document": { "name": name, "frontmatter": frontmatter, "body": body } });

    f.create(skill("release-notes", json!({ "description": "Draft release notes" }), "Steps.\n"), Fail).await;
    let file = f.path("skills/release-notes/SKILL.md");
    assert_eq!(frontmatter(&file).await, json!({ "name": "release-notes", "description": "Draft release notes" }));
    refused(f.try_create(skill("synced", json!({}), ""), Fail).await, "INVALID_NAME");

    f.update(&f.item("skill:release-notes").await, skill("release-notes", json!({ "argument-hint": "[version]" }), "New steps.\n")).await;
    assert_eq!(
        frontmatter(&file).await,
        json!({ "name": "release-notes", "description": "Draft release notes", "argument-hint": "[version]" })
    );
    assert_eq!(document(&read(&file).await).body, "New steps.\n");

    // Off writes "off"; on deletes the key (and the emptied map).
    f.turn("skill:release-notes", false).await;
    assert_eq!(f.settings().await["skillOverrides"], json!({ "release-notes": "off" }));
    let off = f.item("skill:release-notes").await;
    assert!(!off.enabled);

    // A rename carries the override along.
    f.update(&off, skill("changelog", json!({}), "New steps.\n")).await;
    assert_eq!(f.settings().await["skillOverrides"], json!({ "changelog": "off" }));
    let renamed = f.item("skill:changelog").await;
    assert_eq!(frontmatter(&f.path("skills/changelog/SKILL.md")).await["name"], "changelog");
    f.set(&renamed, true).await;
    assert_eq!(read(&f.settings_path).await, settings_before, "skillOverrides gone again");

    // Editing a symlinked skill writes through the link.
    let shared = join(&[&f.root, "skill-sources/chdb-sql/SKILL.md"]);
    f.update(&f.item("skill:chdb-sql").await, skill("chdb-sql", json!({}), "Use chDB, edited.\n")).await;
    assert!(read(&shared).await.contains("edited"));
    let ProfileItemDetail::Skill { files, .. } = f.adapter.read_item("skill:chdb-sql").await.unwrap() else { panic!("not a skill detail") };
    assert_eq!(files.unwrap(), ["references/functions.md"]);

    // Deleting it removes the link only.
    f.remove(&f.item("skill:chdb-sql").await).await;
    assert!(fs::stat(&shared).await.unwrap().is_file());
    assert!(!f.has("skill:chdb-sql").await);

    // A plugin skill cannot be toggled, edited or deleted.
    let plugin_skill = f.item("skill:superpowers:brainstorming").await;
    refused(f.try_set(&plugin_skill, false).await, "NOT_TOGGLEABLE");
    refused(f.try_remove(&plugin_skill).await, "NOT_DELETABLE");
}

fn hook(value: Value) -> Value {
    json!({ "kind": "hook", "hook": value })
}

/// hooks: managed groups stay locked and byte-identical while user hooks are added, edited, stashed, restored and deleted
#[rt::test]
async fn hooks_managed_groups_stay_locked_and_byte_identical_while_user_hooks_change() {
    let f = fixture().await;
    let original = read(&f.settings_path).await;
    let managed_json = async || {
        let settings = f.settings().await;
        let is_managed = |group: &&Value| group["hooks"].as_array().unwrap().iter().any(|h| h["command"].as_str().unwrap().contains("agent-hook.sh"));
        let events = settings["hooks"].as_object().unwrap().iter();
        let managed = events.flat_map(|(event, groups)| groups.as_array().unwrap().iter().filter(is_managed).map(move |group| json!([event, group])));
        json::stringify(&managed.collect::<Vec<_>>())
    };
    let managed_before = managed_json().await;
    let managed = f.snapshot().await.items.into_iter().find(|item| item.kind == ProfileItemKind::Hook && item.locked).unwrap();
    refused(f.try_set(&managed, false).await, "ITEM_LOCKED");
    refused(f.try_remove(&managed).await, "ITEM_LOCKED");
    refused(f.try_update(&managed, hook(json!({ "event": "Stop", "command": "x" }))).await, "ITEM_LOCKED");

    // Create: a new group goes before the managed one.
    let guard = hook(json!({ "event": "PreToolUse", "matcher": "Bash", "command": "~/bin/guard.sh", "timeoutSec": 5 }));
    let hook_id = f.create(guard.clone(), Fail).await.item_ids.remove(0);
    let pre_tool_use = f.settings().await["hooks"]["PreToolUse"].clone();
    assert_eq!(pre_tool_use[0], json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "~/bin/guard.sh", "timeout": 5 }] }));
    assert_eq!(pre_tool_use.as_array().unwrap().len(), 2);
    refused(f.try_create(guard, Fail).await, "ITEM_EXISTS");
    refused(f.try_create(hook(json!({ "event": "BeforeEverything", "command": "x" })), Fail).await, "INVALID_ITEM");
    // A second handler with the same matcher joins the same group; a matcher on a matcher-less event is dropped.
    f.create(hook(json!({ "event": "PreToolUse", "matcher": "Bash", "command": "~/bin/audit.sh" })), Fail).await;
    f.create(hook(json!({ "event": "Stop", "matcher": "ignored", "command": "~/bin/done.sh" })), Fail).await;
    let hooks = f.settings().await["hooks"].clone();
    assert_eq!(hooks["PreToolUse"][0]["hooks"].as_array().unwrap().len(), 2);
    assert_eq!(hooks["Stop"][0], json!({ "hooks": [{ "type": "command", "command": "~/bin/done.sh" }] }));

    // Edit in place: the id moves, the handler keeps its place.
    let edit = hook(json!({ "event": "PreToolUse", "matcher": "Bash", "command": "~/bin/guard2.sh" }));
    let edited_id = f.update(&f.item(&hook_id).await, edit).await.item_ids.remove(0);
    assert_ne!(edited_id, hook_id);
    let first_group = async || f.settings().await["hooks"]["PreToolUse"][0]["hooks"].clone();
    assert_eq!(first_group().await[0], json!({ "type": "command", "command": "~/bin/guard2.sh" }));

    // Off: stashed and removed from its group; listed as stashed; on: back in the group.
    f.turn(&edited_id, false).await;
    assert_eq!(first_group().await, json!([{ "type": "command", "command": "~/bin/audit.sh" }]));
    let off = f.item(&edited_id).await;
    assert_eq!((off.enabled, off.stashed, off.editable), (false, Some(true), false));
    let stashed_view = hook_view(f.adapter.read_item(&off.id).await.unwrap());
    assert_eq!(json::to_value(&stashed_view), json!({ "event": "PreToolUse", "matcher": "Bash", "command": "~/bin/guard2.sh" }));
    f.set(&off, true).await;
    assert_eq!(
        first_group().await,
        json!([{ "type": "command", "command": "~/bin/audit.sh" }, { "type": "command", "command": "~/bin/guard2.sh" }])
    );
    assert!(f.item(&edited_id).await.enabled);

    // Delete: a stashed one from the stash, the others from settings.json.
    f.turn(&edited_id, false).await;
    for item in f.snapshot().await.items {
        if item.kind == ProfileItemKind::Hook && !item.locked && item.name != "python3 $HOME/.claude/hooks/reinject-claude-md.py" {
            f.remove(&item).await;
        }
    }
    assert_eq!(managed_json().await, managed_before, "managed groups untouched");
    assert_eq!(read(&f.settings_path).await, original, "settings.json back byte for byte, unknown keys kept");
    assert!(!f.snapshot().await.items.iter().any(|item| item.stashed == Some(true)), "stash emptied");
}

fn hello() -> Value {
    json!([{ "hooks": [{ "type": "command", "command": "~/bin/hello.sh" }] }])
}
/// A `SessionStart` hook created, turned off, and put back by hand; its id and the stashed item.
async fn hello_twice(f: &Fixture) -> (String, ProfileItem) {
    let id = f.create(hook(json!({ "event": "SessionStart", "command": "~/bin/hello.sh" })), Fail).await.item_ids.remove(0);
    f.turn(&id, false).await;
    let stashed = f.item(&id).await;
    let mut settings = f.settings().await;
    settings["hooks"]["SessionStart"] = hello();
    write_json_0600(&f.settings_path, &settings).await;
    (id, stashed)
}

/// a stashed hook whose twin is back in settings.json refuses to restore
#[rt::test]
async fn a_stashed_hook_whose_twin_is_back_in_settings_json_refuses_to_restore() {
    let f = fixture().await;
    let (id, stashed) = hello_twice(&f).await;
    // The live copy now wins the listing; the stashed one is still there to restore.
    let live = f.item(&id).await;
    assert!(live.enabled);
    assert_eq!(warning_codes(&live), ["stashed-copy"]);
    refused(f.try_set(&stashed, true).await, "STASH_CONFLICT");
    // Deleting the live copy brings the stashed one back into the list, and it restores.
    f.remove(&live).await;
    let back = f.item(&id).await;
    assert_eq!(back.stashed, Some(true));
    f.set(&back, true).await;
    assert_eq!(f.settings().await["hooks"]["SessionStart"], hello());
}

fn command(name: &str, frontmatter: Value, body: &str) -> Value {
    json!({ "kind": "command", "document": { "name": name, "frontmatter": frontmatter, "body": body } })
}

/// commands: create, edit, rename, off/on by stash, restore conflict, delete
#[rt::test]
async fn commands_create_edit_rename_off_on_by_stash_restore_conflict_delete() {
    let f = fixture().await;
    f.create(command("git/rebase", json!({ "description": "Rebase" }), "Rebase onto $1\n"), Fail).await;
    let file = f.path("commands/git/rebase.md");
    assert_eq!(read(&file).await, "---\ndescription: Rebase\n---\nRebase onto $1\n");

    let edit = command("git/rebase", json!({ "argument-hint": "[branch]" }), "Rebase onto $1 carefully\n");
    f.update(&f.item("command:git/rebase").await, edit).await;
    assert_eq!(read(&file).await, "---\ndescription: Rebase\nargument-hint: \"[branch]\"\n---\nRebase onto $1 carefully\n");

    f.update(&f.item("command:git/rebase").await, command("rebase", json!({}), "Rebase onto $1 carefully\n")).await;
    assert!(is_gone(&file).await);
    let moved = f.path("commands/rebase.md");

    // Off: moved to the stash, listed as stashed; on: back byte for byte.
    let bytes = read(&moved).await;
    f.turn("command:rebase", false).await;
    assert!(is_gone(&moved).await);
    let off = f.item("command:rebase").await;
    assert_eq!((off.enabled, off.stashed, off.description.as_deref()), (false, Some(true), Some("Rebase")));
    let ProfileItemDetail::Command { document, .. } = f.adapter.read_item(&off.id).await.unwrap() else { panic!("not a command detail") };
    assert_eq!(document.body, "Rebase onto $1 carefully\n");
    // A stashed command still holds its name.
    refused(f.try_create(command("rebase", json!({}), "x"), Fail).await, "ITEM_EXISTS");
    f.set(&off, true).await;
    assert_eq!(read(&moved).await, bytes);

    // Restore conflict: something new took the path while it was off.
    f.turn("command:rebase", false).await;
    let stashed = f.item("command:rebase").await;
    write_text(&moved, "someone else's command\n").await;
    assert_eq!(warning_codes(&f.item("command:rebase").await), ["stashed-copy"]);
    refused(f.try_set(&stashed, true).await, "STASH_CONFLICT");
    assert_eq!(read(&moved).await, "someone else's command\n", "the newcomer is untouched");
    fs::unlink(&moved).await.unwrap();
    let again = f.item("command:rebase").await;
    assert_eq!(again.stashed, Some(true));
    f.set(&again, true).await;
    assert_eq!(read(&moved).await, bytes);

    // Delete: a live file (backed up) and a stashed one.
    f.remove(&f.item("command:review").await).await;
    assert!(is_gone(&f.path("commands/review.md")).await);
    f.turn("command:rebase", false).await;
    f.remove(&f.item("command:rebase").await).await;
    assert!(!f.has("command:rebase").await);
    assert_eq!(stash_of(&f.appdir).get("claude", ProfileItemKind::Command, "command:rebase").await.unwrap(), None);
}

/// stash restore of a command whose path is taken answers STASH_CONFLICT
#[rt::test]
async fn stash_restore_of_a_command_whose_path_is_taken_answers_stash_conflict() {
    let f = fixture().await;
    let file = f.path("commands/git/pr.md");
    f.turn("command:git/pr", false).await;
    let stashed = f.item("command:git/pr").await;
    // A dangling symlink takes the path.
    fs::symlink(&join(&[&f.root, "nowhere.md"]), &file).await.unwrap();
    let listed = f.item("command:git/pr").await;
    // The broken link is listed as the live command (with its error); the stashed entry reports the clash.
    assert_eq!(listed.stashed, None);
    assert_eq!(warning_codes(&listed), ["unreadable", "stashed-copy"]);
    refused(f.try_set(&stashed, true).await, "STASH_CONFLICT");
    fs::unlink(&file).await.unwrap();
    // With the link gone the stashed copy restores.
    f.turn("command:git/pr", true).await;
    assert_eq!(read(&file).await, "Open a PR.\n");
}

fn plugin(name: &str, marketplace: &str) -> Value {
    json!({ "kind": "plugin", "plugin": { "plugin": name, "marketplace": marketplace } })
}
fn marketplace(value: Value) -> Value {
    json!({ "kind": "marketplace", "marketplace": value })
}

/// plugins and marketplaces go through the claude CLI with HOME set and no CLAUDE_CONFIG_DIR; toggles write enabledPlugins
#[rt::test]
async fn plugins_and_marketplaces_go_through_the_claude_cli_toggles_write_enabled_plugins() {
    const OFFICIAL: &str = "claude-plugins-official";
    let f = fixture().await;
    let previous = rt::env::get("CLAUDE_CONFIG_DIR");
    rt::env::set("CLAUDE_CONFIG_DIR", join(&[&f.root, "some-account-home"]));

    let installed = f.create(plugin("frontend-design", OFFICIAL), Fail).await;
    assert_eq!(installed.item_ids, ["plugin:frontend-design@claude-plugins-official"]);
    assert_eq!(
        f.argv_log().await.last().unwrap(),
        &json!({
            "argv": ["plugin", "install", "frontend-design@claude-plugins-official", "--scope", "user"],
            "home": f.home,
            "cwd": f.home,
            "claudeConfigDir": null
        })
    );
    let fd = f.item("plugin:frontend-design@claude-plugins-official").await;
    assert!(fd.enabled);
    refused(f.try_create(plugin("frontend-design", OFFICIAL), Fail).await, "ITEM_EXISTS");
    refused(f.try_create(plugin("--help", OFFICIAL), Fail).await, "INVALID_NAME");
    refused(f.try_create(json!({ "kind": "plugin", "plugin": { "spec": "npm-thing" } }), Fail).await, "INVALID_REQUEST");
    // A failing CLI: 502 with redacted stderr.
    let failed = refused(f.try_create(plugin("broken", OFFICIAL), Fail).await, "AGENT_CLI_FAILED");
    assert!(!failed.contains("abc123secret"));

    // Toggle: enabledPlugins only.
    let settings_before = f.settings().await;
    assert_eq!(f.set(&fd, false).await.item_ids, [fd.id.as_str()]);
    let mut settings = f.settings().await;
    assert_eq!(settings["enabledPlugins"]["frontend-design@claude-plugins-official"], false);
    settings["enabledPlugins"] = settings_before["enabledPlugins"].clone();
    assert_eq!(settings, settings_before);
    f.turn(&fd.id, true).await;
    assert_eq!(f.settings().await["enabledPlugins"]["frontend-design@claude-plugins-official"], true);

    // Plugins are not editable.
    let fd = f.item(&fd.id).await;
    refused(f.try_update(&fd, plugin("x", "y")).await, "NOT_EDITABLE");

    // Uninstall.
    f.remove(&fd).await;
    assert_eq!(f.last_argv().await, json!(["plugin", "uninstall", "frontend-design@claude-plugins-official", "--scope", "user"]));
    assert!(!f.has(&fd.id).await);

    // Marketplace add: the CLI names it; the new id comes from the file diff.
    let added = f.create(marketplace(json!({ "name": "mine", "source": { "type": "github", "repo": "acme/tools", "ref": "v2" } })), Fail).await;
    assert_eq!(f.last_argv().await, json!(["plugin", "marketplace", "add", "acme/tools#v2", "--scope", "user"]));
    assert_eq!(added.item_ids, ["marketplace:acme-tools"]);
    for source in [json!({ "type": "git", "url": "--upload-pack=evil" }), json!({ "type": "path", "path": "relative/dir" })] {
        refused(f.try_create(marketplace(json!({ "source": source })), Fail).await, "INVALID_REQUEST");
    }

    // Marketplace remove: a note says its plugins go too.
    let official = f.item("marketplace:claude-plugins-official").await;
    refused(f.try_set(&official, false).await, "NOT_TOGGLEABLE");
    let removed = f.remove(&official).await;
    assert_eq!(f.last_argv().await, json!(["plugin", "marketplace", "remove", OFFICIAL]));
    assert!(removed.notes.iter().any(|note| note.contains("superpowers")));
    for call in f.argv_log().await {
        assert_eq!(call["home"], f.home.as_str());
        assert_eq!(call["claudeConfigDir"], Value::Null);
    }

    // Not installed: a clear 404, no spawn.
    let no_bin = make_adapter(&f.home, &f.claude_dir, &f.appdir, None);
    refused(no_bin.create(draft(plugin("hookify", OFFICIAL)), Replace).await, "AGENT_NOT_INSTALLED");

    match previous {
        Some(previous) => rt::env::set("CLAUDE_CONFIG_DIR", previous),
        None => rt::env::delete("CLAUDE_CONFIG_DIR"),
    }
}

/// a stale revision is a conflict and nothing is written
#[rt::test]
async fn a_stale_revision_is_a_conflict_and_nothing_is_written() {
    let f = fixture().await;
    let centur = f.item("mcp:centur").await;
    // A running Claude session edits the server meanwhile.
    let mut live = f.live().await;
    live["mcpServers"]["centur"]["args"].as_array_mut().unwrap().push("--changed".into());
    write_json_0600(&f.claude_json, &live).await;
    let settings_before = read(&f.settings_path).await;
    refused(f.try_set(&centur, false).await, "PROFILE_CONFLICT");
    refused(f.try_remove(&centur).await, "PROFILE_CONFLICT");
    let edit = json!({ "kind": "mcp", "mcp": { "name": "centur", "transport": "stdio", "command": "x" } });
    refused(f.try_update(&centur, edit).await, "PROFILE_CONFLICT");
    assert_eq!(read(&f.settings_path).await, settings_before);
    assert_eq!(f.live().await["mcpServers"]["centur"]["args"].as_array().unwrap().last().unwrap(), "--changed");

    // A secret value change moves the revision too (without the revision revealing it).
    let fresh = f.item("mcp:centur").await;
    live["mcpServers"]["centur"]["env"]["CENTUR_PASSWORD"] = "another-PLACEHOLDER".into();
    write_json_0600(&f.claude_json, &live).await;
    assert_ne!(f.item("mcp:centur").await.revision, fresh.revision);

    // Unknown ids.
    refused(f.adapter.read_item("mcp:nope").await, "ITEM_NOT_FOUND");
    refused(f.adapter.remove("skill:nope", "x").await, "ITEM_NOT_FOUND");
}

fn sse(name: &str) -> Value {
    json!({ "kind": "mcp", "mcp": { "name": name, "transport": "sse", "url": "https://sse.example/sse" } })
}

/// a settings.json that does not parse: the snapshot is partial, its writes refused, other files still writable
#[rt::test]
async fn a_settings_json_that_does_not_parse_the_snapshot_is_partial_its_writes_refused() {
    let f = fixture().await;
    let broken = r#"{ "hooks": { oops"#;
    fs::write_file(&f.settings_path, broken).await.unwrap();
    let snapshot = f.snapshot().await;
    assert_eq!(snapshot.file_errors.iter().map(|error| &error.path).collect::<Vec<_>>(), [&f.settings_path]);
    assert!(!snapshot.items.iter().any(|item| item.kind == ProfileItemKind::Hook), "no hooks read from a broken file");
    refused(f.try_set(&by_id(&snapshot, "mcp:centur"), false).await, "CONFIG_UNREADABLE");
    refused(f.try_create(hook(json!({ "event": "Stop", "command": "x" })), Fail).await, "CONFIG_UNREADABLE");
    // Whether the name is off is unknown: a rename could turn it on.
    let claude_json = read(&f.claude_json).await;
    let renamed = json!({ "kind": "mcp", "mcp": { "name": "renamed", "transport": "stdio", "command": "x" } });
    refused(f.try_update(&by_id(&snapshot, "mcp:centur"), renamed).await, "CONFIG_UNREADABLE");
    assert_eq!(read(&f.claude_json).await, claude_json);
    let renamed = json!({ "kind": "skill", "document": { "name": "renamed", "frontmatter": {}, "body": "" } });
    refused(f.try_update(&by_id(&snapshot, "skill:handoff"), renamed).await, "CONFIG_UNREADABLE");
    f.item("skill:handoff").await;
    assert_eq!(read(&f.settings_path).await, broken);
    // .claude.json is its own file: MCP definitions can still be created.
    f.create(sse("ok"), Fail).await;
    assert_eq!(f.live().await["mcpServers"]["ok"], json!({ "type": "sse", "url": "https://sse.example/sse" }));

    // A broken .claude.json: no MCP rows, MCP writes refused.
    fs::write_file(&f.claude_json, "[]").await.unwrap();
    assert!(f.snapshot().await.file_errors.iter().any(|error| error.path == f.claude_json));
    refused(f.try_create(sse("x"), Fail).await, "CONFIG_UNREADABLE");
}

/// instructions: read, create, write with a revision, conflict on a stale one
#[rt::test]
async fn instructions_read_create_write_with_a_revision_conflict_on_a_stale_one() {
    let f = fixture().await;
    let read_now = f.adapter.read_instructions().await.unwrap();
    assert_eq!(read_now.text, "# Global rules\n\nBe brief.\n");
    assert_eq!(read_now.info.bytes, read_now.text.len() as i64);
    assert!(read_now.info.mtime.is_some());
    refused(f.adapter.write_instructions("x", "").await, "PROFILE_CONFLICT");
    f.adapter.write_instructions("# Rules\n", &read_now.info.revision).await.unwrap();
    assert_eq!(read(&f.path("CLAUDE.md")).await, "# Rules\n");
    refused(f.adapter.write_instructions("again", &read_now.info.revision).await, "PROFILE_CONFLICT");

    fs::unlink(&f.path("CLAUDE.md")).await.unwrap();
    let missing = f.adapter.read_instructions().await.unwrap();
    assert_eq!((missing.text.as_str(), missing.info.exists, missing.info.revision.as_str(), missing.info.lines), ("", false, "", 0));
    f.adapter.write_instructions("new\nfile", "").await.unwrap();
    assert_eq!(f.adapter.read_instructions().await.unwrap().info.lines, 2);
}

/// export and import round trip: MCP with real secrets, a skill directory, a command
#[rt::test]
async fn export_and_import_round_trip_mcp_with_real_secrets_a_skill_directory_a_command() {
    let source = fixture().await;
    let target = fixture().await;
    // Target starts without them.
    let mut target_live = target.live().await;
    target_live["mcpServers"].as_object_mut().unwrap().shift_remove("centur");
    write_json_0600(&target.claude_json, &target_live).await;
    fs::rm(&target.path("skills/handoff"), RmOptions::RECURSIVE).await.unwrap();
    fs::unlink(&target.path("commands/review.md")).await.unwrap();

    let mcp = source.adapter.export_item("mcp:centur").await.unwrap();
    let PortableItem::Mcp { server } = &mcp else { panic!("not an mcp item") };
    assert_eq!(server.env.as_ref().unwrap()["CENTUR_PASSWORD"], SECRETS[0], "export carries the real value");
    target.adapter.import_item(mcp.clone(), Fail).await.unwrap();
    assert_eq!(target.live().await["mcpServers"]["centur"], source.live().await["mcpServers"]["centur"]);
    assert_eq!(target.adapter.import_item(mcp, KeepBoth).await.unwrap().item_ids, ["mcp:centur-2"]);

    let PortableItem::Skill { name, dir } = source.adapter.export_item("skill:chdb-sql").await.unwrap() else { panic!("not a skill item") };
    assert_eq!(name, "chdb-sql");
    assert!(dir.starts_with(&source.appdir), "exported into the appdir's tmp");
    target.adapter.import_item(PortableItem::Skill { name, dir: dir.clone() }, KeepBoth).await.unwrap();
    let copied = target.path("skills/chdb-sql-2");
    assert_eq!(frontmatter(&join(&[&copied, "SKILL.md"])).await["name"], "chdb-sql-2");
    assert_eq!(read(&join(&[&copied, "references/functions.md"])).await, "fns\n");
    assert!(fs::lstat(&copied).await.unwrap().is_directory(), "copied, not linked");
    fs::rm(&dir, RmOptions::RECURSIVE).await.unwrap();

    let command = source.adapter.export_item("command:review").await.unwrap();
    let PortableItem::Command { name, frontmatter, body } = &command else { panic!("not a command item") };
    assert_eq!((name.as_str(), body.as_str()), ("review", "Review $ARGUMENTS\n"));
    assert_eq!(Value::Object(frontmatter_to_json(frontmatter)), json!({ "description": "Review the diff" }));
    target.adapter.import_item(command, Fail).await.unwrap();
    assert_eq!(read(&target.path("commands/review.md")).await, read(&source.path("commands/review.md")).await);

    refused(source.adapter.export_item("plugin:hookify@claude-plugins-official").await, "INVALID_REQUEST");
}

/// a hand-broken settings.json or ~/.claude.json never has its text (a secret) quoted in fileErrors or errors
#[rt::test]
async fn a_hand_broken_file_never_has_its_text_quoted_in_file_errors_or_errors() {
    let f = fixture().await;
    let centur = f.item("mcp:centur").await;
    // V8's SyntaxError quotes the text around a bad token: here an unquoted token value.
    fs::write_file(&f.settings_path, r#"{"env": {"ANTHROPIC_API_KEY": sk-LEAKED-PLACEHOLDER}}"#).await.unwrap();
    let snapshot = f.snapshot().await;
    assert!(snapshot.file_errors.iter().any(|error| error.path == f.settings_path));
    assert!(!snapshot_text(&snapshot).contains("sk-LEAK"), "no quoted text in the snapshot");
    let message = refused(f.try_set(&centur, false).await, "CONFIG_UNREADABLE");
    assert!(!message.contains("sk-LEAK"), "{message}");

    fs::write_file(&f.claude_json, r#"{"mcpServers": {"jira": {"env": {"JIRA_API_TOKEN": sk-LEAKED-PLACEHOLDER}}}}"#).await.unwrap();
    let snapshot = f.snapshot().await;
    assert!(snapshot.file_errors.iter().any(|error| error.path == f.claude_json));
    assert!(!snapshot_text(&snapshot).contains("sk-LEAK"), "no quoted text in the snapshot");
    let message = refused(f.try_create(sse("x"), Fail).await, "CONFIG_UNREADABLE");
    assert!(!message.contains("sk-LEAK"), "{message}");
}

/// a hook naming agent-hook.sh is refused: it would turn its user group into Orquester's managed one
#[rt::test]
async fn a_hook_naming_agent_hook_sh_is_refused() {
    let f = fixture().await;
    let before = read(&f.settings_path).await;
    // Joining the user UserPromptSubmit group would make is_managed_group() claim it, and the daemon's next hook install replaces every
    // managed group, dropping the user's reinject hook.
    let command = format!("'{}' claude SessionStart", f.managed_hook_script);
    refused(f.try_create(hook(json!({ "event": "UserPromptSubmit", "command": command })), Fail).await, "INVALID_ITEM");
    let reinject = f.snapshot().await.items.into_iter().find(|item| item.kind == ProfileItemKind::Hook && item.name.contains("reinject-claude-md.py"));
    let edit = hook(json!({ "event": "UserPromptSubmit", "command": "sh agent-hook.sh" }));
    refused(f.try_update(&reinject.unwrap(), edit).await, "INVALID_ITEM");
    assert_eq!(read(&f.settings_path).await, before);
}

/// off then on keeps a plugin's version pin and a skill's partial override
#[rt::test]
async fn off_then_on_keeps_a_plugins_version_pin_and_a_skills_partial_override() {
    const PLUGIN: &str = "superpowers@claude-plugins-official";
    const PLUGIN_ID: &str = "plugin:superpowers@claude-plugins-official";
    let f = fixture().await;
    let mut settings = f.settings().await;
    settings["enabledPlugins"][PLUGIN] = json!(["^6.0.0"]);
    settings["skillOverrides"] = json!({ "handoff": "user-invocable-only" });
    write_json_0600(&f.settings_path, &settings).await;
    let pin = async || f.settings().await["enabledPlugins"][PLUGIN].clone();

    let plugin = f.item(PLUGIN_ID).await;
    assert!(plugin.enabled, "a pin list is on");
    f.set(&plugin, false).await;
    assert_eq!(pin().await, false);
    f.turn(PLUGIN_ID, true).await;
    assert_eq!(pin().await, json!(["^6.0.0"]));

    let skill = f.item("skill:handoff").await;
    assert!(skill.enabled, "user-invocable-only is not off");
    f.set(&skill, false).await;
    assert_eq!(f.settings().await["skillOverrides"]["handoff"], "off");
    f.turn("skill:handoff", true).await;
    assert_eq!(f.settings().await["skillOverrides"], json!({ "handoff": "user-invocable-only" }));
    // Renamed while off, it still comes back with its own override.
    f.turn("skill:handoff", false).await;
    let rename = json!({ "kind": "skill", "document": { "name": "handover", "frontmatter": {}, "body": "Write it.\n" } });
    f.update(&f.item("skill:handoff").await, rename).await;
    let renamed = f.item("skill:handover").await;
    assert!(!renamed.enabled);
    f.set(&renamed, true).await;
    assert_eq!(f.settings().await["skillOverrides"], json!({ "handover": "user-invocable-only" }));

    // A value set by hand in between wins over an older memory: off (pin kept), on by hand, off, on.
    f.turn(PLUGIN_ID, false).await;
    let mut by_hand = f.settings().await;
    by_hand["enabledPlugins"][PLUGIN] = true.into();
    write_json_0600(&f.settings_path, &by_hand).await;
    f.turn(PLUGIN_ID, false).await;
    f.turn(PLUGIN_ID, true).await;
    assert_eq!(pin().await, true);
    assert!(!f.snapshot().await.items.iter().any(|item| item.stashed == Some(true)), "remembered values are not listed");
}

/// turning off a hook whose identical copy is already stashed replaces that copy instead of refusing
#[rt::test]
async fn turning_off_a_hook_whose_identical_copy_is_already_stashed_replaces_that_copy() {
    let f = fixture().await;
    // The same hook is put back by hand: the live one hides the stashed copy.
    let (id, _) = hello_twice(&f).await;
    let live = f.item(&id).await;
    assert!(live.enabled);
    f.set(&live, false).await;
    assert_eq!(f.settings().await["hooks"].get("SessionStart"), None);
    let off = f.item(&id).await;
    assert_eq!((off.enabled, off.stashed, off.warnings.len()), (false, Some(true), 0));
    f.set(&off, true).await;
    assert_eq!(f.settings().await["hooks"]["SessionStart"], hello());
}

/// the claude CLI gets CLAUDE_CONFIG_DIR only when the daemon's own moved the config dir
#[rt::test]
async fn the_claude_cli_gets_claude_config_dir_only_when_the_daemons_own_moved_the_config_dir() {
    let f = fixture().await;
    let moved = join(&[&f.root, "moved-claude"]);
    write_json(&join(&[&moved, "plugins/installed_plugins.json"]), &json!({ "version": 2, "plugins": {} })).await;
    let adapter = make_adapter(&f.home, &moved, &f.appdir, Some(&f.bin));
    adapter.create(draft(plugin("hookify", "claude-plugins-official")), Fail).await.unwrap();
    let calls = f.argv_log().await;
    let call = calls.last().unwrap();
    assert_eq!((&call["home"], &call["claudeConfigDir"]), (&json!(f.home), &json!(moved)));
}

/// a server whose name Claude accepts but the profile's naming rule does not can still be edited in place
#[rt::test]
async fn a_server_whose_name_the_naming_rule_refuses_can_still_be_edited_in_place() {
    let f = fixture().await;
    let mut live = f.live().await;
    live["mcpServers"]["1password"] = json!({ "type": "stdio", "command": "op-mcp", "args": [], "env": { "OP_TOKEN": "op-PLACEHOLDER" } });
    write_json_0600(&f.claude_json, &live).await;
    let edit = json!({
        "kind": "mcp",
        "mcp": {
            "name": "1password", "transport": "stdio", "command": "op-mcp", "args": ["--read-only"],
            "env": [{ "key": "OP_TOKEN", "keep": true }]
        }
    });
    f.update(&f.item("mcp:1password").await, edit).await;
    assert_eq!(
        f.live().await["mcpServers"]["1password"],
        json!({ "type": "stdio", "command": "op-mcp", "args": ["--read-only"], "env": { "OP_TOKEN": "op-PLACEHOLDER" } })
    );
    // A rename still has to pass the rule.
    let rename = json!({ "kind": "mcp", "mcp": { "name": "2password", "transport": "stdio", "command": "op-mcp" } });
    refused(f.try_update(&f.item("mcp:1password").await, rename).await, "INVALID_NAME");
}

/// keepBothNames: the names Claude's own writes would collide with — claude.json servers (not plugin ones), any skills/ entry, stashed commands
#[rt::test]
async fn keep_both_names_the_names_claudes_own_writes_would_collide_with() {
    use ProfileCopyableKind::{Command, Mcp, Skill};
    let f = fixture().await;
    let one = async |kind, name| f.keep_both(&[(kind, name)], None).await.map(|mut names| names.remove(0));
    // A plugin ships an MCP server named "rules": it is not in ~/.claude.json, so a new one may take the name.
    assert_eq!(one(Mcp, "rules").await.unwrap(), "rules");
    assert_eq!(one(Mcp, "centur").await.unwrap(), "centur-2");
    assert_eq!(one(Mcp, "fresh").await.unwrap(), "fresh");
    // Any directory under skills/ takes a name, a skill or not; Claude's own `synced` is never one.
    fs::mkdir(&f.path("skills/notes"), MkdirOptions::RECURSIVE).await.unwrap();
    assert_eq!(one(Skill, "notes").await.unwrap(), "notes-2");
    refused(one(Skill, "synced").await, "INVALID_NAME");
    // A command turned off (stashed) still holds its name.
    f.create(command("deploy", json!({}), "x\n"), Fail).await;
    f.turn("command:deploy", false).await;
    assert_eq!(one(Command, "deploy").await.unwrap(), "deploy-2");
    // Named in one batch, one after another: each name given is taken for the next; claimed names too.
    let batch = [(Skill, "notes"), (Skill, "notes"), (Mcp, "centur"), (Command, "fresh")];
    let also_taken = KeepBothTaken { command: vec!["fresh".to_owned()], ..Default::default() };
    assert_eq!(f.keep_both(&batch, Some(also_taken)).await.unwrap(), ["notes-2", "notes-3", "centur-2", "fresh-2"]);
    // And a keep-both create lands exactly there.
    assert_eq!(f.create(command("deploy", json!({}), "y\n"), KeepBoth).await.item_ids, ["command:deploy-2"]);
}

/// a server named like an Object.prototype member is new, and a kept env entry named like one needs a saved value
#[rt::test]
async fn a_server_named_like_an_object_prototype_member_is_new() {
    let f = fixture().await;
    let server = |name: &str, env: Value| json!({ "kind": "mcp", "mcp": { "name": name, "transport": "stdio", "command": "x", "env": env } });
    let kept = json!([{ "key": "toString", "keep": true }]);
    refused(f.try_create(server("constructor", kept), Fail).await, "INVALID_ITEM");
    assert_eq!(f.keep_both(&[(ProfileCopyableKind::Mcp, "valueOf")], None).await.unwrap(), ["valueOf"]);
    assert_eq!(f.create(server("constructor", json!([])), Fail).await.item_ids, ["mcp:constructor"]);
    let env = json!([{ "key": "__proto__", "value": "x" }, { "key": "A", "value": "1" }]);
    f.try_update(&f.item("mcp:constructor").await, server("toString", env)).await.unwrap();
    let live = f.live().await;
    assert_eq!(json::keys(live["mcpServers"].as_object().unwrap()), ["centur", "jira-cloud", "remote", "toString"]);
    assert_eq!(live["mcpServers"]["toString"], json!({ "type": "stdio", "command": "x", "args": [], "env": { "A": "1" } }));
}
