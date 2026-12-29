//! Port of apps/daemon/src/agent-profile/adapters/grok/index.test.ts
use super::toml_patch::parse_toml;
use super::{GrokProfileAdapter, GrokProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{
    AdapterMutationResult, AdapterSnapshot, AgentHomes, KeepBothRequest, PortableItem, ProfileAdapter, ProfileAdapterContext, ProfileLogger,
};
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_agent_profile_infra_2::agent_profile::infra::{
    AgentCliResult, ProfileBackups, ProfileBackupsOptions, ProfileStash, ProfileStashOptions, RunAgentCliFn, run_agent_cli_or_throw,
};
use orq_api_5::api_pkg::{
    AgentProfileAgentId, MarketplacePluginEntry, ProfileConflictPolicy, ProfileCopyableKind, ProfileItem, ProfileItemDetail, ProfileItemDraft, ProfileItemKind,
    ProfileItemSourceType,
};
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_stash_dir};
use rt::Deferred;
use rt::date::{self, Date};
use rt::fs::{self, MkdirOptions, RmOptions};
use rt::json::{self, Value};
use rt::path::join;
use rt::testing::{TempDir, read_json, temp_dir, write};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt::Debug;
use std::rc::Rc;

use ProfileConflictPolicy::{Fail, KeepBoth, Replace};

// Secrets that must never leave the files they live in.
const SERENA_SECRET: &str = "serena-secret-value-1";
const JIRA_SECRET: &str = "jira-secret-value-2";
const CLAUDE_SECRET: &str = "claude-secret-value-3";
const NEW_SECRET: &str = "brand-new-secret-4";
const SECRETS: [&str; 4] = [SERENA_SECRET, JIRA_SECRET, CLAUDE_SECRET, NEW_SECRET];

const COMPAT_BLOCK: &str = "# Claude's hooks would double-report status: keep them off.\n[compat.claude]\nhooks = false\n";

/// Shaped like this host's real `~/.grok/config.toml` (secrets replaced), plus comments and MCP servers.
const CONFIG: &str = r#"# Grok config — hand-edited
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
permission_mode = "always-approve"

# Claude's hooks would double-report status: keep them off.
[compat.claude]
hooks = false

[plugins]
enabled = [
  "demo-plug", # installed from a path
  "feature-dev"
]

# Serena, for symbol search
[mcp_servers.serena]
command = "serena"
args = ["start-mcp-server"]
env = { SERENA_TOKEN = "serena-secret-value-1" }

[mcp_servers.jira]
url = "https://jira.example/mcp"

[mcp_servers.jira.headers]
Authorization = "Bearer jira-secret-value-2"

[[hooks.PreToolUse]]
matcher = "Bash"
hooks = [ { type = "command", command = "echo toml-hook", timeout = 5 } ]
"#;

/// The fake `grok`: records argv and env, answers from state.json, never touches a real home.
const FAKE_GROK: &str = r#"const fs = require("node:fs");
const path = require("node:path");
const dir = __dirname;
const args = process.argv.slice(2);
fs.appendFileSync(path.join(dir, "argv.log"), JSON.stringify({ args, HOME: process.env.HOME, GROK_HOME: process.env.GROK_HOME, cwd: process.cwd() }) + "\n");
const state = JSON.parse(fs.readFileSync(path.join(dir, "state.json"), "utf8"));
const config = path.join(process.env.GROK_HOME, "config.toml");
const cmd = args.join(" ");
if (cmd === "inspect --json") {
  if (state.inspectFails) { process.stderr.write("inspect exploded\n"); process.exit(3); }
  process.stdout.write(JSON.stringify(state.inspect));
} else if (args[0] === "plugin" && args[1] === "install") {
  process.stdout.write("Installed 1 plugin(s) from somewhere: " + args[2].split("@")[0] + "\n");
} else if (args[0] === "plugin" && args[1] === "uninstall") {
  process.stdout.write("Uninstalled 1 plugin(s): " + args[2] + "\n");
} else if (cmd === "plugin list --json --available") {
  process.stdout.write(JSON.stringify(state.available ?? []));
} else if (args[0] === "plugin" && args[1] === "marketplace" && args[2] === "add") {
  const name = path.basename(args[3]);
  fs.appendFileSync(config, "\n[[marketplace.sources]]\nname = \"" + name + "\"\ngit = \"https://github.com/" + args[3] + ".git\"\n");
  process.stdout.write("Added marketplace source: " + name + " (" + args[3] + ")\n");
} else if (args[0] === "plugin" && args[1] === "marketplace" && args[2] === "remove") {
  process.stdout.write("Removed marketplace source and uninstalled 2 plugin(s): a, b\n");
} else {
  process.stderr.write("unexpected: " + cmd + "\n");
  process.exit(2);
}
"#;

struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

struct Fixture {
    _dir: TempDir,
    homes: AgentHomes,
    appdir: String,
    adapter: Rc<GrokProfileAdapter>,
    stash: Rc<ProfileStash>,
    argv_log: String,
    state_path: String,
    orquester_hooks: String,
    demo_plugin_path: String,
    linked_plugin_target: String,
    /// A skill another writer turns off, after `shared-skill`, while the next inspect runs.
    off_during_inspect: Rc<Cell<Option<&'static str>>>,
}
impl Drop for Fixture {
    /// Never a secret in any process argument; Orquester's hooks never touched.
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        let log = fs::sync::read_file_to_string(&self.argv_log).unwrap_or_default();
        assert!(SECRETS.iter().all(|secret| !log.contains(secret)), "a secret reached a grok argv");
        assert_eq!(fs::sync::read_file_to_string(&self.grok("hooks/orquester.json")).unwrap(), self.orquester_hooks);
    }
}

async fn read(path: &str) -> String {
    fs::read_file_to_string(path).await.unwrap()
}
async fn is_gone(path: &str) -> bool {
    fs::lstat(path).await.is_err_and(|error| error.code() == Some("ENOENT"))
}
fn draft(value: Value) -> ProfileItemDraft {
    json::from_value(value).unwrap()
}

fn inspect_report(homes: &AgentHomes, demo_plugin_path: &str) -> Value {
    let (grok, demo) = (|path: &str| join(&[&homes.grok_home, path]), |path: &str| join(&[demo_plugin_path, path]));
    let plugin = |path: &str| json!({ "type": "plugin", "plugin_name": "demo-plug", "path": path });
    json!({
        "grokVersion": "1.0.34",
        "hooks": [],
        "skills": [
            { "name": "own-skill", "source": { "type": "user", "path": grok("skills/own-skill/SKILL.md") } },
            { "name": "plug-skill", "description": "From the plugin", "source": plugin(&demo("skills/plug-skill/SKILL.md")) },
            { "name": "plug-cmd", "source": plugin(&demo("commands/plug-cmd.md")) }
        ],
        "plugins": [
            {
                "name": "demo-plug", "scope": "user", "path": demo_plugin_path, "enabled": true,
                "provides": { "skills": 1, "agents": 0, "hooks": true, "mcpServers": 1 }
            },
            { "name": "linked-plug", "scope": "user", "path": grok("plugins/linked-plug"), "enabled": true },
            { "name": "claude-plug", "scope": "user", "path": join(&[&homes.claude_dir, "plugins/cache/x/claude-plug"]), "enabled": true }
        ],
        "marketplaces": [],
        "mcpServers": [
            { "name": "serena", "transport": "stdio", "target": "serena", "source": { "type": "configToml", "path": grok("config.toml") } },
            {
                "name": "claude-srv", "transport": "stdio", "target": "node", "vendor": "claude",
                "source": { "type": "claudeJson", "path": homes.claude_json }
            },
            { "name": "plug-srv", "transport": "stdio", "target": "x", "source": plugin(demo_plugin_path) }
        ]
    })
}

fn printed(stdout: impl Into<String>) -> AgentCliResult {
    AgentCliResult { code: Some(0), signal: None, stdout: stdout.into(), stderr: String::new(), timed_out: false }
}

/// File mutations reuse the arranged native inspect report. Process-boundary cases retain real CLI argv/env and failure handling.
fn arranged_inspect(state_path: &str, config_path: &str, off_during_inspect: Rc<Cell<Option<&'static str>>>) -> RunAgentCliFn {
    let (state_path, config_path) = (state_path.to_owned(), config_path.to_owned());
    Rc::new(move |run| {
        let (state_path, config_path, off_during_inspect) = (state_path.clone(), config_path.clone(), off_during_inspect.clone());
        Box::pin(async move {
            if run.args[0] != "inspect" {
                return run_agent_cli_or_throw(run).await;
            }
            if let Some(name) = off_during_inspect.take() {
                let edited = read(&config_path).await.replace("\"shared-skill\"", &format!("\"shared-skill\", \"{name}\""));
                write(&config_path, &edited);
            }
            Ok(printed(json::stringify(&read_json(&state_path)["inspect"])))
        })
    })
}

fn context(homes: &AgentHomes, appdir: &str, bin: &str, now: Rc<Cell<i64>>) -> ProfileAdapterContext {
    ProfileAdapterContext {
        homes: homes.clone(),
        appdir: appdir.to_owned(),
        bin: Some(bin.to_owned()),
        account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
        logger: Rc::new(Quiet),
        now: Rc::new(move || Date::from_ms(now.get())),
    }
}

fn backups_of(appdir: &str) -> Rc<ProfileBackups> {
    Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(appdir), ..Default::default() }))
}

fn start_of_the_clock() -> i64 {
    date::parse_ms("2026-09-28T12:00:00Z").unwrap()
}

async fn setup() -> Fixture {
    setup_with(json!({}), false).await
}

async fn setup_with(state: Value, real_inspect: bool) -> Fixture {
    let dir = temp_dir("orquester-grok-profile-");
    let root = fs::realpath(&dir).await.unwrap();
    let home = join(&[&root, "home"]);
    let in_home = |path: &str| join(&[&home, path]);
    let homes = resolve_agent_homes(&rt::Env::new(), Some(&home));
    let grok = |path: &str| join(&[&homes.grok_home, path]);
    write(&grok("config.toml"), CONFIG);
    let own_hook = |event: &str| {
        let command = format!("'/appdir/daemon/hooks/agent-hook.sh' grok {event}");
        json!([{ "hooks": [{ "type": "command", "command": command, "timeout": 10 }] }])
    };
    let orquester_hooks = json!({ "hooks": { "Stop": own_hook("Stop"), "PreToolUse": own_hook("PreToolUse") } });
    let orquester_hooks = format!("{}\n", json::stringify_pretty(&orquester_hooks, 2));
    write(&grok("hooks/orquester.json"), &orquester_hooks);
    write(&grok("skills/own-skill/SKILL.md"), "---\nname: own-skill\ndescription: Own skill\nextra-key: kept\n---\nOwn body\n");
    write(&grok("skills/own-skill/notes.txt"), "notes\n");
    write(&grok("commands/my-cmd.md"), "---\ndescription: My command\n---\nDo the thing\n");
    write(&grok("bundled/skills/imagine/SKILL.md"), "---\nname: imagine\ndescription: Bundled\n---\nb\n");
    let claude_skill = join(&[&homes.claude_dir, "skills/claude-skill/SKILL.md"]);
    write(&claude_skill, "---\nname: claude-skill\ndescription: Claude skill\n---\nc\n");
    let shared_skill = join(&[&homes.agents_skills_dir, "shared-skill/SKILL.md"]);
    write(&shared_skill, "---\nname: shared-skill\ndescription: Shared\n---\ns\n");
    write(&grok("AGENTS.md"), "# Grok rules\n");
    write(&grok("GROK.md"), "# Old notes\nkeep me\n");
    let live = json!({
        "numStartups": 3,
        "mcpServers": { "claude-srv": { "type": "stdio", "command": "node", "args": ["srv.js"], "env": { "TOKEN": CLAUDE_SECRET } } },
        "projects": { "/x": { "mcpServers": { "project-only": { "command": "p" } } } }
    });
    write(&homes.claude_json, &json::stringify(&live));
    let demo_plugin_path = grok("installed-plugins/demo-plug-f13f37e3");
    let manifest = json!({ "name": "demo-plug", "version": "1.2.3", "description": "Demo plugin" });
    write(&join(&[&demo_plugin_path, ".claude-plugin/plugin.json"]), &json::stringify(&manifest));
    let plugin_mcp = json!({ "mcpServers": { "plug-srv": { "command": "x", "env": { "K": "v" } } } });
    write(&join(&[&demo_plugin_path, ".mcp.json"]), &json::stringify(&plugin_mcp));
    let registry = json!({
        "version": 1,
        "repos": {
            "demo-plug-f13f37e3": {
                "path": demo_plugin_path,
                "plugins": { "demo-plug": { "version": "1.2.3" } },
                "marketplace": { "source_display_name": "mkt" }
            }
        }
    });
    write(&grok("installed-plugins/registry.json"), &json::stringify(&registry));
    let linked_plugin_target = join(&[&homes.claude_dir, "plugins/cache/official/linked-plug/1.0.0"]);
    let linked = json!({ "name": "linked-plug", "version": "1.0.0" });
    write(&join(&[&linked_plugin_target, "plugin.json"]), &json::stringify(&linked));
    fs::mkdir(&grok("plugins"), MkdirOptions::RECURSIVE).await.unwrap();
    fs::symlink(&linked_plugin_target, &grok("plugins/linked-plug")).await.unwrap();

    let bin = join(&[&root, "bin/grok"]);
    write(&bin, &format!("#!{}\n{FAKE_GROK}", rt::process::node_path()));
    fs::chmod(&bin, 0o755).await.unwrap();
    let state_path = join(&[&root, "bin/state.json"]);
    let mut full_state = json!({ "inspect": inspect_report(&homes, &demo_plugin_path) });
    json::spread(full_state.as_object_mut().unwrap(), &state);
    write(&state_path, &json::stringify(&full_state));
    let appdir = join(&[&root, "appdir"]);
    let stash = Rc::new(ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(&appdir), ..Default::default() }));
    let off_during_inspect = Rc::new(Cell::new(None));
    let adapter = GrokProfileAdapter::new(
        context(&homes, &appdir, &bin, Rc::new(Cell::new(start_of_the_clock()))),
        GrokProfileAdapterDeps {
            run_cli: (!real_inspect).then(|| arranged_inspect(&state_path, &grok("config.toml"), off_during_inspect.clone())),
            ..GrokProfileAdapterDeps::new(backups_of(&appdir), stash.clone())
        },
    );
    Fixture {
        _dir: dir,
        argv_log: join(&[&root, "bin/argv.log"]),
        homes,
        appdir,
        adapter,
        stash,
        state_path,
        orquester_hooks,
        demo_plugin_path,
        linked_plugin_target,
        off_during_inspect,
    }
}

impl Fixture {
    fn grok(&self, path: &str) -> String {
        join(&[&self.homes.grok_home, path])
    }
    fn profile_hooks(&self) -> String {
        self.grok("hooks/profile.json")
    }
    async fn calls(&self) -> Vec<Value> {
        let log = fs::read_file_to_string(&self.argv_log).await.unwrap_or_default();
        log.lines().map(|line| json::parse(line).unwrap()).collect()
    }
    /// The argv of every `grok plugin …` run.
    async fn plugin_calls(&self) -> Vec<Value> {
        self.calls().await.iter().map(|call| call["args"].clone()).filter(|args| args[0] == "plugin").collect()
    }
    async fn config(&self) -> String {
        read(&self.grok("config.toml")).await
    }
    /// config.toml, parsed.
    async fn doc(&self) -> Value {
        parse_toml(&self.config().await).unwrap().to_json().unwrap().into()
    }
    async fn snapshot(&self) -> AdapterSnapshot {
        self.adapter.snapshot().await.unwrap()
    }
    async fn item(&self, id: &str) -> ProfileItem {
        self.snapshot().await.items.into_iter().find(|item| item.id == id).unwrap_or_else(|| panic!("no item {id}"))
    }
    async fn try_create(&self, value: Value, on_conflict: ProfileConflictPolicy) -> rt::Result<AdapterMutationResult> {
        self.adapter.create(draft(value), on_conflict).await
    }
    /// The ids it made.
    async fn create(&self, value: Value, on_conflict: ProfileConflictPolicy) -> Vec<String> {
        self.try_create(value, on_conflict).await.unwrap().item_ids
    }
    async fn try_update(&self, item: &ProfileItem, value: Value) -> rt::Result<AdapterMutationResult> {
        self.adapter.update(&item.id, &item.revision, draft(value)).await
    }
    /// The item as listed now, edited; the ids that changed.
    async fn update(&self, id: &str, value: Value) -> Vec<String> {
        self.try_update(&self.item(id).await, value).await.unwrap().item_ids
    }
    async fn try_set(&self, item: &ProfileItem, enabled: bool) -> rt::Result<AdapterMutationResult> {
        self.adapter.set_enabled(&item.id, &item.revision, enabled).await
    }
    /// The item as listed now, turned on or off.
    async fn turn(&self, id: &str, enabled: bool) {
        self.try_set(&self.item(id).await, enabled).await.unwrap();
    }
    async fn try_remove(&self, item: &ProfileItem) -> rt::Result<AdapterMutationResult> {
        self.adapter.remove(&item.id, &item.revision).await
    }
    async fn remove(&self, id: &str) {
        self.try_remove(&self.item(id).await).await.unwrap();
    }
    async fn migrate(&self, revision: &str) -> rt::Result<AdapterMutationResult> {
        self.adapter.migrate_legacy_instructions(revision).unwrap().await
    }
}

/// The refusal's code, and no secret in its message.
#[track_caller]
fn refused<T: Debug>(result: rt::Result<T>, code: &str) {
    let error = result.expect_err("a refusal");
    let refusal = error.downcast_ref::<AgentProfileError>().unwrap_or_else(|| panic!("not an AgentProfileError: {error}"));
    assert_eq!(refusal.code.as_str(), code, "{}", refusal.message);
    assert!(SECRETS.iter().all(|secret| !refusal.message.contains(secret)));
}
fn snapshot_text(snapshot: &AdapterSnapshot) -> String {
    [json::stringify(&snapshot.instructions), json::stringify(&snapshot.items), json::stringify(&snapshot.file_errors)].concat()
}
fn find<'a>(snapshot: &'a AdapterSnapshot, id: &str) -> &'a ProfileItem {
    snapshot.items.iter().find(|item| item.id == id).unwrap_or_else(|| panic!("no item {id}"))
}
fn meta<'a>(item: &'a ProfileItem, key: &str) -> Option<&'a str> {
    item.meta.as_ref()?.get(key).map(String::as_str)
}
/// `[toggleable, editable, deletable]`.
fn can(item: &ProfileItem) -> [bool; 3] {
    [item.toggleable, item.editable, item.deletable]
}
/// The config.toml hook of the fixture.
fn toml_hook(snapshot: &AdapterSnapshot) -> &ProfileItem {
    snapshot.items.iter().find(|item| meta(item, "file") == Some("config.toml")).expect("the config.toml hook")
}

/// the snapshot lists every kind from its real home, with sources, locks and no secret
#[rt::test]
async fn the_snapshot_lists_every_kind_with_sources_locks_and_no_secret() {
    let fx = setup_with(json!({}), true).await;
    let snap = fx.snapshot().await;
    assert_eq!(snap.file_errors, []);
    let text = snapshot_text(&snap);
    assert!(SECRETS.iter().all(|secret| !text.contains(secret)));
    let by_id = |id: &str| find(&snap, id);

    let serena = by_id("mcp:serena");
    assert_eq!(serena.source.r#type, ProfileItemSourceType::User);
    assert!(serena.editable);
    assert_eq!(meta(by_id("mcp:jira"), "transport"), Some("http"));
    let claude_srv = by_id("mcp:claude-srv");
    let claude = Some(AgentProfileAgentId::Claude);
    assert_eq!((claude_srv.source.r#type, claude_srv.source.owner_agent), (ProfileItemSourceType::Inherited, claude));
    assert_eq!(can(claude_srv), [true, false, false]);
    assert_eq!(by_id("mcp:plug-srv").source.plugin_id.as_deref(), Some("demo-plug"));
    assert!(snap.items.iter().all(|item| item.id != "mcp:project-only"));

    assert!(by_id("skill:own-skill").editable);
    assert_eq!(by_id("skill:claude/claude-skill").source.owner_agent, claude);
    assert_eq!(by_id("skill:agents/shared-skill").source.r#type, ProfileItemSourceType::Inherited);
    let imagine = by_id("skill:bundled/imagine");
    assert_eq!((imagine.source.r#type, imagine.toggleable), (ProfileItemSourceType::Bundled, true));
    assert_eq!(by_id("skill:plugin/demo-plug/plug-skill").source.plugin_id.as_deref(), Some("demo-plug"));
    assert_eq!(by_id("command:plugin/demo-plug/plug-cmd").kind, ProfileItemKind::Command);
    assert_eq!(by_id("command:my-cmd").description.as_deref(), Some("My command"));

    let locked: Vec<_> = snap.items.iter().filter(|item| item.kind == ProfileItemKind::Hook && item.locked).collect();
    assert_eq!(locked.len(), 2);
    for item in locked {
        assert_eq!((can(item), item.source.r#type), ([false; 3], ProfileItemSourceType::Orquester));
    }
    assert_eq!(toml_hook(&snap).name, "echo toml-hook");
    assert_eq!(can(toml_hook(&snap)), [false; 3]);

    let demo = by_id("plugin:demo-plug");
    assert_eq!((demo.enabled, demo.deletable, meta(demo, "version"), meta(demo, "marketplace")), (true, true, Some("1.2.3"), Some("mkt")));
    let linked = by_id("plugin:linked-plug");
    assert_eq!((linked.enabled, linked.deletable), (false, true));
    let claude_plug = by_id("plugin:claude-plug");
    assert_eq!((claude_plug.source.owner_agent, claude_plug.deletable), (claude, false));

    let market = by_id("marketplace:xAI Official");
    assert_eq!(meta(market, "source"), Some("xai-org/plugin-marketplace"));
    assert!(market.deletable);

    assert!(snap.instructions.exists);
    assert_eq!(snap.instructions.lines, 1);
    assert_eq!(snap.instructions.legacy_path, Some(fx.grok("GROK.md")));
    assert_eq!(snap.instructions.warnings[0].code, "legacy-grok-md");

    let calls = fx.calls().await;
    let run = calls.iter().find(|call| call["args"][0] == "inspect").unwrap();
    let grok_home = &fx.homes.grok_home;
    assert_eq!(*run, json!({ "args": ["inspect", "--json"], "HOME": fx.homes.home, "GROK_HOME": grok_home, "cwd": grok_home }));
}

/// MCP servers: create, read masked, edit with kept secrets, rename, delete; comments and the compat pin survive
#[rt::test]
async fn mcp_servers_create_read_masked_edit_rename_delete() {
    let fx = setup().await;
    let files = json!({
        "name": "files",
        "transport": "stdio",
        "command": "npx",
        "args": ["-y", "fs"],
        "env": [{ "key": "API_KEY", "value": NEW_SECRET }],
        "advanced": { "startup_timeout_sec": 45 }
    });
    assert_eq!(fx.create(json!({ "kind": "mcp", "mcp": files }), Fail).await, ["mcp:files"]);
    let text = fx.config().await;
    assert!(text.contains(COMPAT_BLOCK));
    assert!(text.contains("# Serena, for symbol search\n[mcp_servers.serena]"));
    assert!(text.contains("  \"demo-plug\", # installed from a path"));
    let expected = json!({ "command": "npx", "args": ["-y", "fs"], "env": { "API_KEY": NEW_SECRET }, "startup_timeout_sec": 45 });
    assert_eq!(fx.doc().await["mcp_servers"]["files"], expected);

    let detail = fx.adapter.read_item("mcp:files").await.unwrap();
    assert!(!json::stringify(&detail).contains(NEW_SECRET));
    let ProfileItemDetail::Mcp { mcp, .. } = detail else { panic!("not an mcp detail") };
    assert_eq!(json::to_value(&mcp.env), json!([{ "key": "API_KEY", "set": true }]));
    assert_eq!(json::to_value(&mcp.advanced), json!({ "startup_timeout_sec": 45 }));
    let stdio = |name: &str, command: &str| json!({ "kind": "mcp", "mcp": { "name": name, "transport": "stdio", "command": command } });
    refused(fx.try_create(stdio("files", "x"), Fail).await, "ITEM_EXISTS");
    refused(fx.try_create(stdio("bad_", "x"), Fail).await, "INVALID_NAME");
    let mut with_header = stdio("h", "x");
    with_header["mcp"]["headers"] = json!([{ "key": "A", "value": "b" }]);
    refused(fx.try_create(with_header, Fail).await, "INVALID_ITEM");

    // Edit the http server: keep its secret header, add one, set an advanced field.
    let jira = fx.item("mcp:jira").await;
    let http = |url: &str| json!({ "kind": "mcp", "mcp": { "name": "jira", "transport": "http", "url": url } });
    let mut edited = http("https://jira.example/mcp/v2");
    edited["mcp"]["headers"] = json!([{ "key": "Authorization", "keep": true }, { "key": "X-Team", "value": "core" }]);
    edited["mcp"]["advanced"] = json!({ "tool_timeout_sec": 60 });
    fx.try_update(&jira, edited).await.unwrap();
    let expected = json!({
        "url": "https://jira.example/mcp/v2",
        "headers": { "Authorization": format!("Bearer {JIRA_SECRET}"), "X-Team": "core" },
        "tool_timeout_sec": 60
    });
    assert_eq!(fx.doc().await["mcp_servers"]["jira"], expected);
    // `null` clears an advanced field; the one left out stays.
    for advanced in [json!({ "startup_timeout_sec": 30 }), json!({ "startup_timeout_sec": null })] {
        let mut edited = http("https://jira.example/mcp/v2");
        edited["mcp"]["advanced"] = advanced;
        fx.update("mcp:jira", edited).await;
    }
    assert_eq!(fx.doc().await["mcp_servers"]["jira"], json!({ "url": "https://jira.example/mcp/v2", "tool_timeout_sec": 60 }));
    refused(fx.try_update(&jira, http("https://x")).await, "PROFILE_CONFLICT");

    // Removing an env entry drops it; renaming moves the table and keeps it off.
    fx.turn("mcp:serena", false).await;
    let mut renamed = stdio("serena2", "serena");
    renamed["mcp"]["args"] = json!(["start-mcp-server"]);
    assert_eq!(fx.update("mcp:serena", renamed).await, ["mcp:serena2"]);
    let doc = fx.doc().await;
    assert_eq!(doc["mcp_servers"].get("serena"), None);
    assert_eq!(doc["mcp_servers"]["serena2"], json!({ "command": "serena", "args": ["start-mcp-server"], "enabled": false }));
    assert_eq!(doc["disabled_mcp_servers"], json!(["serena2"]));

    fx.remove("mcp:serena2").await;
    let doc = fx.doc().await;
    assert_eq!(doc["mcp_servers"].get("serena2"), None);
    assert_eq!(doc.get("disabled_mcp_servers"), None);
    let text = fx.config().await;
    assert!(text.contains(COMPAT_BLOCK));
    assert!(text.starts_with("# Grok config — hand-edited\n"), "{text:?}");
}

/// MCP on/off mirrors grok mcp disable/enable, for own and inherited servers alike
#[rt::test]
async fn mcp_on_off_mirrors_grok_mcp_disable_and_enable() {
    let fx = setup().await;
    let claude_before = read(&fx.homes.claude_json).await;
    fx.turn("mcp:serena", false).await;
    let doc = fx.doc().await;
    assert_eq!(doc["disabled_mcp_servers"], json!(["serena"]));
    assert_eq!(doc["mcp_servers"]["serena"]["enabled"], false);
    assert!(!fx.item("mcp:serena").await.enabled);

    fx.turn("mcp:claude-srv", false).await;
    assert_eq!(fx.doc().await["disabled_mcp_servers"], json!(["serena", "claude-srv"]));
    assert!(!fx.item("mcp:claude-srv").await.enabled);

    fx.turn("mcp:serena", true).await;
    fx.turn("mcp:claude-srv", true).await;
    let doc = fx.doc().await;
    assert_eq!(doc.get("disabled_mcp_servers"), None);
    assert_eq!(doc["mcp_servers"]["serena"]["enabled"], true);
    assert_eq!(read(&fx.homes.claude_json).await, claude_before);

    let plug = fx.item("mcp:plug-srv").await;
    let edit = json!({ "kind": "mcp", "mcp": { "name": "plug-srv", "transport": "stdio", "command": "y" } });
    refused(fx.try_update(&plug, edit).await, "NOT_EDITABLE");
    refused(fx.try_remove(&fx.item("mcp:claude-srv").await).await, "NOT_DELETABLE");
    let claude_detail = fx.adapter.read_item("mcp:claude-srv").await.unwrap();
    assert!(!json::stringify(&claude_detail).contains(CLAUDE_SECRET));

    let exported = fx.adapter.export_item("mcp:claude-srv").await.unwrap();
    let PortableItem::Mcp { server } = &exported else { panic!("not an mcp item") };
    assert_eq!(server.env.as_ref().unwrap()["TOKEN"], CLAUDE_SECRET);
    let imported = fx.adapter.import_item(exported, KeepBoth).await.unwrap();
    assert_eq!(imported.item_ids, ["mcp:claude-srv-2"]);
    let expected = json!({ "command": "node", "args": ["srv.js"], "env": { "TOKEN": CLAUDE_SECRET } });
    assert_eq!(fx.doc().await["mcp_servers"]["claude-srv-2"], expected);
}

/// deleting or renaming an off MCP server keeps an inherited server of its name off
#[rt::test]
async fn deleting_or_renaming_an_off_mcp_server_keeps_an_inherited_one_off() {
    let fx = setup().await;
    let cursor = json!({ "mcpServers": { "cursor-srv": { "command": "c" } } });
    write(&join(&[&fx.homes.home, ".cursor/mcp.json"]), &json::stringify(&cursor));
    let mut text = fx.config().await;
    for name in ["claude-srv", "cursor-srv", "plug-srv"] {
        text.push_str(&format!("\n[mcp_servers.{name}]\ncommand = \"own\"\nenabled = false\n"));
    }
    write(&fx.grok("config.toml"), &text);
    fx.remove("mcp:claude-srv").await;
    fx.remove("mcp:cursor-srv").await;
    fx.update("mcp:plug-srv", json!({ "kind": "mcp", "mcp": { "name": "mine", "transport": "stdio", "command": "own" } })).await;
    assert_eq!(fx.doc().await["disabled_mcp_servers"], json!(["claude-srv", "cursor-srv", "plug-srv", "mine"]));
    assert_eq!(fx.item("mcp:claude-srv").await.source.r#type, ProfileItemSourceType::Inherited);
}

/// an MCP server that gets the name of a gone one from the off list is on
#[rt::test]
async fn an_mcp_server_that_gets_the_name_of_a_gone_one_is_on() {
    let fx = setup().await;
    let text = format!("disabled_mcp_servers = [\"gone\", \"gone-2\"]\n{}", fx.config().await);
    write(&fx.grok("config.toml"), &text);
    let named = |name: &str| json!({ "kind": "mcp", "mcp": { "name": name, "transport": "stdio", "command": "own" } });
    fx.create(named("gone"), Fail).await;
    fx.update("mcp:serena", named("gone-2")).await;
    assert_eq!([fx.item("mcp:gone").await.enabled, fx.item("mcp:gone-2").await.enabled], [true, true]);
}

/// skills and commands: create, edit, toggle via [skills] disabled (inherited too), delete
#[rt::test]
async fn skills_and_commands_create_edit_toggle_delete() {
    let fx = setup().await;
    let document = |kind: &str, name: &str, frontmatter: Value, body: &str| {
        json!({ "kind": kind, "document": { "name": name, "frontmatter": frontmatter, "body": body } })
    };
    fx.create(document("skill", "new-skill", json!({ "description": "New" }), "Body\n"), Fail).await;
    assert_eq!(read(&fx.grok("skills/new-skill/SKILL.md")).await, "---\nname: new-skill\ndescription: New\n---\nBody\n");
    refused(fx.try_create(document("skill", "new-skill", json!({}), ""), Fail).await, "ITEM_EXISTS");
    assert_eq!(fx.create(document("skill", "new-skill", json!({}), "x"), KeepBoth).await, ["skill:new-skill-2"]);

    fx.update("skill:own-skill", document("skill", "own-skill", json!({ "description": "Changed" }), "New body\n")).await;
    let expected = "---\nname: own-skill\ndescription: Changed\nextra-key: kept\n---\nNew body\n";
    assert_eq!(read(&fx.grok("skills/own-skill/SKILL.md")).await, expected);
    let detail = fx.adapter.read_item("skill:own-skill").await.unwrap();
    let ProfileItemDetail::Skill { files, .. } = detail else { panic!("not a skill detail") };
    assert_eq!(files.unwrap(), ["notes.txt"]);
    let rename = document("skill", "renamed", json!({}), "");
    refused(fx.try_update(&fx.item("skill:own-skill").await, rename).await, "INVALID_REQUEST");

    // Own, Claude's, the shared one and a bundled one all turn off by name in [skills] disabled.
    for id in ["skill:own-skill", "skill:claude/claude-skill", "skill:agents/shared-skill", "skill:bundled/imagine", "command:my-cmd"] {
        fx.turn(id, false).await;
        assert!(!fx.item(id).await.enabled);
    }
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["own-skill", "claude-skill", "shared-skill", "imagine", "my-cmd"]));
    assert!(fx.config().await.contains(COMPAT_BLOCK));
    fx.turn("skill:claude/claude-skill", true).await;
    let claude_skill = fx.item("skill:claude/claude-skill").await;
    refused(fx.try_remove(&claude_skill).await, "NOT_DELETABLE");
    refused(fx.try_update(&claude_skill, document("skill", "claude-skill", json!({}), "")).await, "NOT_EDITABLE");

    // Delete an off skill: its directory goes and so does its [skills] disabled entry.
    fx.remove("skill:own-skill").await;
    assert!(is_gone(&fx.grok("skills/own-skill")).await);
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["shared-skill", "imagine", "my-cmd"]));

    // Commands: flat only; rename carries the off state.
    refused(fx.try_create(document("command", "git/pr", json!({}), ""), Fail).await, "INVALID_NAME");
    fx.create(document("command", "review", json!({ "description": "Review" }), "Go\n"), Fail).await;
    assert_eq!(read(&fx.grok("commands/review.md")).await, "---\ndescription: Review\n---\nGo\n");
    let renamed = fx.update("command:my-cmd", document("command", "my-command", json!({}), "Do it\n")).await;
    assert_eq!(renamed, ["command:my-command"]);
    assert_eq!(read(&fx.grok("commands/my-command.md")).await, "---\ndescription: My command\n---\nDo it\n");
    assert!(!fx.item("command:my-command").await.enabled);
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["shared-skill", "imagine", "my-command"]));
    fx.remove("command:review").await;
    assert_eq!(fs::readdir(&fx.grok("commands")).await.unwrap(), ["my-command.md"]);

    // A plugin skill turns off by its bare name too.
    fx.turn("skill:plugin/demo-plug/plug-skill", false).await;
    assert!(fx.doc().await["skills"]["disabled"].as_array().unwrap().contains(&json!("plug-skill")));

    // Copy a skill out and back in under another name.
    let exported = fx.adapter.export_item("skill:new-skill").await.unwrap();
    let PortableItem::Skill { dir, .. } = &exported else { panic!("not a skill item") };
    let dir = dir.clone();
    let imported = fx.adapter.import_item(exported, KeepBoth).await.unwrap();
    fs::rm(&dir, RmOptions::RECURSIVE_FORCE).await.unwrap();
    assert_eq!(imported.item_ids, ["skill:new-skill-3"]);
    assert!(read(&fx.grok("skills/new-skill-3/SKILL.md")).await.starts_with("---\nname: new-skill-3\n"));
}

/// deleting or renaming an off skill or command keeps what was turned off while grok inspect ran
#[rt::test]
async fn deleting_or_renaming_an_off_item_keeps_what_was_turned_off_during_inspect() {
    let fx = setup().await;
    fx.turn("skill:own-skill", false).await;
    fx.turn("command:my-cmd", false).await;
    let skill = fx.item("skill:own-skill").await;
    let command = fx.item("command:my-cmd").await;
    let document = |name: &str| json!({ "kind": "command", "document": { "name": name, "frontmatter": {}, "body": "Do it\n" } });
    fx.create(document("on-cmd"), Fail).await;
    let on_command = fx.item("command:on-cmd").await;
    // A write drops the cached inspect, so the delete runs one.
    fx.turn("skill:agents/shared-skill", false).await;

    fx.off_during_inspect.set(Some("by-hand"));
    fx.try_remove(&skill).await.unwrap();
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["my-cmd", "shared-skill", "by-hand"]));

    fx.off_during_inspect.set(Some("by-hand-2"));
    fx.try_update(&command, document("my-command")).await.unwrap();
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["shared-skill", "by-hand-2", "by-hand", "my-command"]));

    // The renamed command itself is turned off meanwhile: it stays off under its new name.
    fx.off_during_inspect.set(Some("on-cmd"));
    fx.try_update(&on_command, document("off-cmd")).await.unwrap();
    assert_eq!(fx.doc().await["skills"]["disabled"], json!(["shared-skill", "by-hand-2", "by-hand", "my-command", "off-cmd"]));
}

/// renaming an off command whose config write fails leaves the old one off under its own name
#[rt::test]
async fn renaming_an_off_command_whose_config_write_fails_leaves_the_old_one_off() {
    let fx = setup().await;
    fx.turn("command:my-cmd", false).await;
    // No room for a temp file's name beside it: every write of the config is refused.
    let real = join(&[&fx.homes.home, &format!("{}.toml", "c".repeat(240))]);
    let text = fx.config().await;
    write(&real, &text);
    fs::rm(&fx.grok("config.toml"), RmOptions::default()).await.unwrap();
    fs::symlink(&real, &fx.grok("config.toml")).await.unwrap();
    let renamed = json!({ "kind": "command", "document": { "name": "my-command", "frontmatter": {}, "body": "Do it\n" } });
    let refused = fx.try_update(&fx.item("command:my-cmd").await, renamed).await.unwrap_err();
    assert_eq!(refused.code(), Some("ENAMETOOLONG"));
    assert!(!fx.item("command:my-cmd").await.enabled);
    assert_eq!(fs::readdir(&fx.grok("commands")).await.unwrap(), ["my-cmd.md"]);
    assert_eq!(fx.config().await, text);
}

/// deleting or renaming an off skill or command keeps the others of its name off
#[rt::test]
async fn deleting_or_renaming_an_off_item_keeps_the_others_of_its_name_off() {
    let fx = setup().await;
    write(&join(&[&fx.homes.agents_skills_dir, "own-skill/SKILL.md"]), "---\nname: own-skill\ndescription: Shared\n---\ns\n");
    write(&join(&[&fx.homes.claude_dir, "commands/my-cmd.md"]), "---\ndescription: Claude's\n---\nc\n");
    fx.turn("skill:own-skill", false).await;
    fx.turn("command:my-cmd", false).await;
    fx.remove("skill:own-skill").await;
    fx.update("command:my-cmd", json!({ "kind": "command", "document": { "name": "my-command", "frontmatter": {}, "body": "Do it\n" } })).await;
    for id in ["skill:agents/own-skill", "command:claude/my-cmd", "command:my-command"] {
        assert!(!fx.item(id).await.enabled, "{id}");
    }
}

/// hooks: create into profile.json, off by stash and back, edit, delete; Orquester's and config.toml's are refused
#[rt::test]
async fn hooks_create_stash_edit_delete_and_refuse_foreign_ones() {
    let fx = setup().await;
    let guard = |command: &str, timeout: Value| {
        json!({ "kind": "hook", "hook": { "event": "PreToolUse", "matcher": "Bash", "command": command, "timeoutSec": timeout } })
    };
    let id = &fx.create(guard("echo guard", json!(7)), Fail).await[0];
    let profile = fx.profile_hooks();
    let expected = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo guard", "timeout": 7 }] });
    assert_eq!(read_json(&profile), json!({ "hooks": { "PreToolUse": [expected] } }));
    assert_eq!(fx.create(guard("echo guard", json!(7)), Replace).await, [id.as_str()]);
    refused(fx.try_create(json!({ "kind": "hook", "hook": { "event": "Nope", "command": "x" } }), Fail).await, "INVALID_ITEM");

    // Off: the handler moves to the stash; the file keeps an empty hooks object.
    fx.turn(id, false).await;
    assert_eq!(read_json(&profile), json!({ "hooks": {} }));
    let off = fx.item(id).await;
    assert_eq!((off.enabled, off.stashed), (false, Some(true)));
    // Edit while off stays in the stash under its new identity.
    let id2 = &fx.update(id, guard("echo guard2", Value::Null)).await[0];
    assert_ne!(id2, id);
    fx.turn(id2, true).await;
    let expected = json!({ "matcher": "Bash", "hooks": [{ "type": "command", "command": "echo guard2" }] });
    assert_eq!(read_json(&profile), json!({ "hooks": { "PreToolUse": [expected] } }));
    assert_eq!(fx.stash.list("grok").await.unwrap(), []);

    // Edit in place; a matcher change moves it to a new group; then delete.
    let moved = json!({ "kind": "hook", "hook": { "event": "Stop", "command": "echo done", "matcher": "ignored" } });
    let id3 = &fx.update(id2, moved).await[0];
    let expected = json!({ "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "echo done" }] }] } });
    assert_eq!(read_json(&profile), expected);
    fx.remove(id3).await;
    assert_eq!(read_json(&profile), json!({ "hooks": {} }));

    let snap = fx.snapshot().await;
    let locked = snap.items.iter().find(|item| item.kind == ProfileItemKind::Hook && item.locked).unwrap();
    refused(fx.try_set(locked, false).await, "ITEM_LOCKED");
    refused(fx.try_remove(locked).await, "ITEM_LOCKED");
    let edit = json!({ "kind": "hook", "hook": { "event": "Stop", "command": "x" } });
    refused(fx.try_update(locked, edit).await, "ITEM_LOCKED");
    refused(fx.try_set(toml_hook(&snap), false).await, "NOT_TOGGLEABLE");
    assert_eq!(fx.config().await, CONFIG);
}

fn session_hook() -> Value {
    json!({ "kind": "hook", "hook": { "event": "SessionStart", "command": "echo hi" } })
}
/// What [`session_hook`] is on disk.
fn session_hook_file() -> Value {
    json!({ "hooks": { "SessionStart": [{ "hooks": [{ "type": "command", "command": "echo hi" }] }] } })
}

/// a hook turned back on whose file is gone recreates it
#[rt::test]
async fn a_hook_turned_back_on_whose_file_is_gone_recreates_it() {
    let fx = setup().await;
    let id = &fx.create(session_hook(), Fail).await[0];
    fx.turn(id, false).await;
    fs::rm(&fx.profile_hooks(), RmOptions::default()).await.unwrap();
    fx.turn(id, true).await;
    assert_eq!(read_json(&fx.profile_hooks()), session_hook_file());
}

/// plugins: toggle through [plugins] lists, install and uninstall through grok, remove a linked plugin
#[rt::test]
async fn plugins_toggle_install_uninstall_and_remove_a_linked_one() {
    let fx = setup().await;
    fx.turn("plugin:demo-plug", false).await;
    assert_eq!(fx.doc().await["plugins"], json!({ "enabled": ["feature-dev"], "disabled": ["demo-plug"] }));
    fx.turn("plugin:demo-plug", true).await;
    fx.turn("plugin:linked-plug", true).await;
    assert_eq!(fx.doc().await["plugins"], json!({ "enabled": ["feature-dev", "demo-plug", "linked-plug"], "disabled": [] }));
    assert!(fx.config().await.contains(COMPAT_BLOCK));

    let from_mkt = |name: &str| json!({ "kind": "plugin", "plugin": { "plugin": name, "marketplace": "mkt" } });
    let from_spec = |spec: &str| json!({ "kind": "plugin", "plugin": { "spec": spec } });
    assert_eq!(fx.create(from_mkt("gdrive"), Fail).await, ["plugin:gdrive"]);
    refused(fx.try_create(from_spec("--evil"), Fail).await, "INVALID_ITEM");
    refused(fx.try_create(from_mkt("demo-plug"), Fail).await, "ITEM_EXISTS");
    fx.create(from_spec("ssh://git@github.com/acme/tools.git"), Fail).await;

    fx.remove("plugin:demo-plug").await;
    fx.remove("plugin:linked-plug").await;
    assert!(is_gone(&fx.grok("plugins/linked-plug")).await);
    assert!(fs::lstat(&join(&[&fx.linked_plugin_target, "plugin.json"])).await.is_ok());
    let claude_plug = fx.item("plugin:claude-plug").await;
    refused(fx.try_remove(&claude_plug).await, "NOT_DELETABLE");
    refused(fx.try_update(&claude_plug, from_spec("x")).await, "NOT_EDITABLE");

    let expected = [
        json!(["plugin", "install", "gdrive@mkt", "--trust"]),
        json!(["plugin", "install", "ssh://git@github.com/acme/tools.git", "--trust"]),
        json!(["plugin", "uninstall", "demo-plug"]),
    ];
    assert_eq!(fx.plugin_calls().await, expected);
}

/// marketplaces: add through grok with a branch, list its plugins, remove
#[rt::test]
async fn marketplaces_add_with_a_branch_list_plugins_remove() {
    let available = json!([
        { "status": "installed", "name": "demo-plug", "version": "1.2.3", "marketplace": "team-plugins" },
        { "status": "available", "name": "gdrive", "description": "Drive", "version": "0.1.0", "marketplace": "team-plugins" },
        { "status": "available", "name": "other", "marketplace": "elsewhere" }
    ]);
    let fx = setup_with(json!({ "available": available }), false).await;
    let from = |source: Value| json!({ "kind": "marketplace", "marketplace": { "source": source } });
    let added = fx.create(from(json!({ "type": "github", "repo": "acme/team-plugins", "ref": "stable" })), Fail).await;
    assert_eq!(added, ["marketplace:team-plugins"]);
    let expected = json!({ "name": "team-plugins", "git": "https://github.com/acme/team-plugins.git", "branch": "stable" });
    assert_eq!(fx.doc().await["marketplace"]["sources"][1], expected);
    let market = fx.item("marketplace:team-plugins").await;
    assert_eq!(json::to_value(&market.meta), json!({ "source": "acme/team-plugins", "branch": "stable" }));
    let with_credentials = from(json!({ "type": "git", "url": "https://user:tok@git.example/x.git" }));
    refused(fx.try_create(with_credentials, Fail).await, "INVALID_ITEM");
    for url in ["ssh://git:tok@git.example/x.git", "ssh://git@git:tok@git.example/x.git"] {
        refused(fx.try_create(from(json!({ "type": "git", "url": url })), Fail).await, "INVALID_ITEM");
    }

    let entry = |name: &str, description: Option<&str>, version: &str, installed: bool| MarketplacePluginEntry {
        name: name.to_owned(),
        description: description.map(str::to_owned),
        version: Some(version.to_owned()),
        installed,
    };
    let listed = fx.adapter.list_marketplace_plugins("team-plugins").unwrap().await.unwrap();
    assert_eq!(listed, [entry("demo-plug", None, "1.2.3", true), entry("gdrive", Some("Drive"), "0.1.0", false)]);

    fx.remove("marketplace:xAI Official").await;
    let expected = [
        json!(["plugin", "marketplace", "add", "acme/team-plugins"]),
        json!(["plugin", "list", "--json", "--available"]),
        json!(["plugin", "marketplace", "remove", "xAI Official"]),
    ];
    assert_eq!(fx.plugin_calls().await, expected);
}

/// instructions: write with a revision, and GROK.md folded into AGENTS.md
#[rt::test]
async fn instructions_write_with_a_revision_and_fold_grok_md() {
    let fx = setup().await;
    let first = fx.adapter.read_instructions().await.unwrap();
    assert_eq!(first.text, "# Grok rules\n");
    refused(fx.adapter.write_instructions("x", "stale").await, "PROFILE_CONFLICT");
    fx.adapter.write_instructions("# Grok rules\nMore\n", &first.info.revision).await.unwrap();
    let current = fx.adapter.read_instructions().await.unwrap();
    assert_eq!(current.info.lines, 2);
    refused(fx.migrate(&first.info.revision).await, "PROFILE_CONFLICT");
    fx.migrate(&current.info.revision).await.unwrap();
    let expected = "# Grok rules\nMore\n\n<!-- moved from GROK.md -->\n# Old notes\nkeep me\n";
    assert_eq!(read(&fx.grok("AGENTS.md")).await, expected);
    assert!(is_gone(&fx.grok("GROK.md")).await);
    let after = fx.adapter.read_instructions().await.unwrap();
    assert_eq!(after.info.legacy_path, None);
    assert_eq!(after.info.warnings, []);
    refused(fx.migrate(&after.info.revision).await, "INVALID_REQUEST");
}

/// with no AGENTS.md the migration makes GROK.md's text the file
#[rt::test]
async fn with_no_agents_md_the_migration_makes_grok_md_the_file() {
    let fx = setup().await;
    fs::rm(&fx.grok("AGENTS.md"), RmOptions::default()).await.unwrap();
    let info = fx.adapter.read_instructions().await.unwrap().info;
    assert_eq!((info.exists, info.revision.as_str()), (false, ""));
    fx.migrate("").await.unwrap();
    assert_eq!(read(&fx.grok("AGENTS.md")).await, "# Old notes\nkeep me\n");
}

/// an unreadable config.toml is a file error without its secrets, and refuses every write to it
#[rt::test]
async fn an_unreadable_config_toml_is_a_file_error_and_refuses_writes() {
    let fx = setup().await;
    write(&fx.grok("config.toml"), &format!("[mcp_servers.x]\nenv = {{ T = \"{NEW_SECRET}\n"));
    let snap = fx.snapshot().await;
    assert_eq!(snap.file_errors.len(), 1);
    assert_eq!(snap.file_errors[0].path, fx.grok("config.toml"));
    assert!(!snapshot_text(&snap).contains(NEW_SECRET));
    let mcp = json!({ "kind": "mcp", "mcp": { "name": "y", "transport": "stdio", "command": "y" } });
    refused(fx.try_create(mcp, Fail).await, "CONFIG_UNREADABLE");
    refused(fx.try_set(&fx.item("skill:own-skill").await, false).await, "CONFIG_UNREADABLE");
    refused(fx.try_create(json!({ "kind": "plugin", "plugin": { "spec": "a/b" } }), Fail).await, "CONFIG_UNREADABLE");
    // Files other than config.toml still take writes.
    let skill = json!({ "kind": "skill", "document": { "name": "still-works", "frontmatter": {}, "body": "" } });
    fx.create(skill, Fail).await;
    assert_eq!(fx.plugin_calls().await.len(), 0);
}

/// an unreadable hook file is a file error and refuses writes to it
#[rt::test]
async fn an_unreadable_hook_file_is_a_file_error_and_refuses_writes() {
    let fx = setup().await;
    write(&fx.profile_hooks(), &format!("{{\"hooks\": {{\"Stop\": [ \"{NEW_SECRET}\" x"));
    let snap = fx.snapshot().await;
    assert_eq!(snap.file_errors[0].path, fx.profile_hooks());
    assert!(!snapshot_text(&snap).contains(NEW_SECRET));
    let hook = json!({ "kind": "hook", "hook": { "event": "Stop", "command": "x" } });
    refused(fx.try_create(hook, Fail).await, "CONFIG_UNREADABLE");
}

/// a skills directory that cannot be listed is a file error, and the rest is still shown
#[rt::test]
async fn a_skills_directory_that_cannot_be_listed_is_a_file_error_and_the_rest_is_still_shown() {
    let fx = setup().await;
    let root = &fx.homes.agents_skills_dir;
    fs::rm(root, RmOptions { recursive: true, ..Default::default() }).await.unwrap();
    // A name no file system takes: the listing fails, for root too.
    fs::symlink(&"x".repeat(300), root).await.unwrap();
    let snap = fx.snapshot().await;
    assert_eq!(snap.file_errors.iter().map(|error| &error.path).collect::<Vec<_>>(), [root]);
    for id in ["skill:own-skill", "command:my-cmd", "skill:claude/claude-skill"] {
        find(&snap, id);
    }
}

/// when grok inspect fails, inherited servers come from ~/.claude.json with a warning
#[rt::test]
async fn when_grok_inspect_fails_inherited_servers_come_from_claude_json() {
    let fx = setup_with(json!({ "inspectFails": true }), true).await;
    let snap = fx.snapshot().await;
    let claude_srv = find(&snap, "mcp:claude-srv");
    assert_eq!(claude_srv.warnings[0].code, "inspect-failed");
    assert!(claude_srv.toggleable);
    assert!(snap.items.iter().all(|item| item.id != "mcp:plug-srv"));
    assert_eq!(snap.file_errors, []);
    let mut plugins: Vec<&str> =
        snap.items.iter().filter(|item| item.kind == ProfileItemKind::Plugin).map(|item| item.id.as_str()).collect();
    plugins.sort_unstable();
    assert_eq!(plugins, ["plugin:demo-plug", "plugin:linked-plug"]);
    fx.try_set(claude_srv, false).await.unwrap();
    assert_eq!(fx.doc().await["disabled_mcp_servers"], json!(["claude-srv"]));
}

/// a plugin installed together with others from one source is not deletable alone (grok would uninstall them all)
#[rt::test]
async fn a_plugin_installed_with_others_is_not_deletable_alone() {
    let fx = setup().await;
    // What `grok plugin install <repo>` of a repo holding two plugins records (observed with 1.0.34).
    let repo = fx.grok("installed-plugins/multi-ae6d97ee");
    let registry = json!({
        "version": 1,
        "repos": {
            "demo-plug-f13f37e3": { "path": fx.demo_plugin_path, "plugins": { "demo-plug": { "version": "1.2.3" } } },
            "multi-ae6d97ee": { "path": repo, "plugins": { "alpha": { "version": "1.0.0" }, "beta": { "version": "1.0.0" } } }
        }
    });
    write(&fx.grok("installed-plugins/registry.json"), &json::stringify(&registry));
    let mut state = read_json(&fx.state_path);
    for name in ["alpha", "beta"] {
        let plugin = json!({ "name": name, "scope": "user", "path": join(&[&repo, name]), "enabled": true });
        state["inspect"]["plugins"].as_array_mut().unwrap().push(plugin);
    }
    write(&fx.state_path, &json::stringify(&state));

    let alpha = fx.item("plugin:alpha").await;
    assert!(!alpha.deletable);
    assert!(alpha.warnings.iter().any(|warning| warning.code == "shared-install" && warning.message.contains("beta")));
    assert!(!fx.item("plugin:beta").await.deletable);
    assert!(fx.item("plugin:demo-plug").await.deletable, "a plugin alone in its install stays deletable");
    refused(fx.try_remove(&alpha).await, "NOT_DELETABLE");
    assert_eq!(fx.plugin_calls().await.len(), 0, "grok was never asked to uninstall");
    // Its switch still works, and affects it alone.
    fx.try_set(&alpha, true).await.unwrap();
    assert_eq!(fx.doc().await["plugins"]["enabled"], json!(["demo-plug", "feature-dev", "alpha"]));
}

/// an MCP server's revision moves when its secret changes
#[rt::test]
async fn an_mcp_servers_revision_moves_when_its_secret_changes() {
    let fx = setup().await;
    let serena = fx.item("mcp:serena").await;
    write(&fx.grok("config.toml"), &fx.config().await.replace(SERENA_SECRET, "rotated-secret-value"));
    assert_ne!(fx.item("mcp:serena").await.revision, serena.revision);
}

/// create with replace over a symlinked skill or command replaces the link, never the shared target
#[rt::test]
async fn replace_over_a_symlink_replaces_the_link_never_the_target() {
    let fx = setup().await;
    // The owner linked Claude's skill and command into Grok's own directories.
    let claude_skill = join(&[&fx.homes.claude_dir, "skills/claude-skill"]);
    let claude_skill_text = read(&join(&[&claude_skill, "SKILL.md"])).await;
    write(&join(&[&claude_skill, "reference.md"]), "ref\n");
    fs::symlink(&claude_skill, &fx.grok("skills/linked-skill")).await.unwrap();
    let claude_command = join(&[&fx.homes.claude_dir, "commands/shared.md"]);
    let claude_command_text = "---\ndescription: Claude's\n---\nClaude's text\n";
    write(&claude_command, claude_command_text);
    fs::symlink(&claude_command, &fx.grok("commands/shared.md")).await.unwrap();

    let skill = json!({ "name": "linked-skill", "frontmatter": { "description": "Grok's" }, "body": "Grok's\n" });
    fx.create(json!({ "kind": "skill", "document": skill }), Replace).await;
    let command = json!({ "name": "shared", "frontmatter": {}, "body": "Grok's command\n" });
    fx.create(json!({ "kind": "command", "document": command }), Replace).await;

    assert_eq!(read(&join(&[&claude_skill, "SKILL.md"])).await, claude_skill_text, "Claude's skill untouched");
    assert_eq!(read(&claude_command).await, claude_command_text, "Claude's command untouched");
    let skill_dir = fx.grok("skills/linked-skill");
    assert!(fs::lstat(&skill_dir).await.unwrap().is_directory(), "a real directory now");
    assert_eq!(fs::readdir(&skill_dir).await.unwrap(), ["SKILL.md"], "no file of the old skill lingers");
    let expected = "---\nname: linked-skill\ndescription: Grok's\n---\nGrok's\n";
    assert_eq!(read(&join(&[&skill_dir, "SKILL.md"])).await, expected);
    assert!(fs::lstat(&fx.grok("commands/shared.md")).await.unwrap().is_file());
    assert_eq!(read(&fx.grok("commands/shared.md")).await, "Grok's command\n");
}

/// turning off a hook whose identical copy is already stashed replaces that copy instead of refusing
#[rt::test]
async fn turning_off_a_hook_already_stashed_replaces_the_copy() {
    let fx = setup().await;
    let id = &fx.create(session_hook(), Fail).await[0];
    fx.turn(id, false).await;
    // Put back by hand: the live handler hides its stashed twin.
    write(&fx.profile_hooks(), &format!("{}\n", json::stringify_pretty(&session_hook_file(), 2)));
    assert!(fx.item(id).await.enabled);
    fx.turn(id, false).await;
    assert_eq!(read_json(&fx.profile_hooks()), json!({ "hooks": {} }));
    assert_eq!(fx.stash.list("grok").await.unwrap().len(), 1);
    fx.turn(id, true).await;
    assert_eq!(read_json(&fx.profile_hooks()), session_hook_file());
}

/// A `run_cli` whose answers the test releases one by one, until `auto` answers for it.
#[derive(Default)]
struct HeldCli {
    pending: RefCell<VecDeque<Deferred<rt::Result<AgentCliResult>>>>,
    arrived: RefCell<VecDeque<Deferred<()>>>,
    auto: RefCell<Option<String>>,
}
impl HeldCli {
    fn run_cli(self: &Rc<Self>) -> RunAgentCliFn {
        let this = self.clone();
        Rc::new(move |_run| {
            let answer = Deferred::new();
            if let Some(stdout) = &*this.auto.borrow() {
                answer.resolve(Ok(printed(stdout)));
            } else {
                this.pending.borrow_mut().push_back(answer.clone());
                let arrived = this.arrived.borrow_mut().pop_front();
                if let Some(arrived) = arrived {
                    arrived.resolve(());
                }
            }
            Box::pin(answer.promise())
        })
    }
    /// Waits for `count` runs to be pending.
    async fn until(&self, count: usize) {
        while self.pending.borrow().len() < count {
            let arrived = Deferred::new();
            self.arrived.borrow_mut().push_back(arrived.clone());
            arrived.promise().await;
        }
    }
    fn answer(&self, stdout: &str) {
        let next = self.pending.borrow_mut().pop_front().unwrap();
        next.resolve(Ok(printed(stdout)));
    }
}

/// an inspect still running when a write lands is not cached: the next snapshot sees the write
#[rt::test]
async fn an_inspect_still_running_when_a_write_lands_is_not_cached() {
    let fx = setup().await;
    let cli = Rc::new(HeldCli::default());
    let clock = Rc::new(Cell::new(start_of_the_clock()));
    let adapter = GrokProfileAdapter::new(
        context(&fx.homes, &fx.appdir, "grok", clock.clone()),
        GrokProfileAdapterDeps { run_cli: Some(cli.run_cli()), ..GrokProfileAdapterDeps::new(backups_of(&fx.appdir), fx.stash.clone()) },
    );
    let before = read_json(&fx.state_path)["inspect"].clone();
    let mut after = before.clone();
    let gdrive = json!({ "name": "gdrive", "scope": "user", "path": fx.grok("installed-plugins/gdrive-1"), "enabled": true });
    after["plugins"].as_array_mut().unwrap().push(gdrive);
    let (before, after) = (json::stringify(&before), json::stringify(&after));

    // An install loads (one inspect), then runs grok for a while…
    let installing = adapter.clone();
    let install = rt::spawn(async move {
        installing.create(draft(json!({ "kind": "plugin", "plugin": { "plugin": "gdrive", "marketplace": "mkt" } })), Fail).await
    });
    cli.until(1).await;
    cli.answer(&before);
    cli.until(1).await;
    // …while a snapshot (its cache expired) starts another inspect that answers from before the install.
    clock.set(clock.get() + 60_000);
    let reading = adapter.clone();
    let stale = rt::spawn(async move { reading.snapshot().await });
    cli.until(2).await;
    cli.answer("Installed 1 plugin(s) from mkt: gdrive\n");
    install.await.unwrap();
    cli.answer(&before);
    stale.await.unwrap();

    // The next snapshot must not reuse that pre-install answer.
    *cli.auto.borrow_mut() = Some(after);
    let fresh = adapter.snapshot().await.unwrap();
    assert!(fresh.items.iter().any(|item| item.id == "plugin:gdrive"));
}

/// a server name every JavaScript object has a member for is free until a server takes it
#[rt::test]
async fn a_server_name_every_js_object_has_a_member_for_is_free() {
    let fx = setup().await;
    let server = |env: Value| json!({ "kind": "mcp", "mcp": { "name": "constructor", "transport": "stdio", "command": "x", "env": env } });
    let asked = [KeepBothRequest { kind: ProfileCopyableKind::Mcp, name: "valueOf".to_owned() }];
    assert_eq!(fx.adapter.keep_both_names(&asked, None).unwrap().await.unwrap(), ["valueOf"]);
    refused(fx.try_create(server(json!([{ "key": "toString", "keep": true }])), Fail).await, "INVALID_ITEM");
    // Assigning text to `__proto__` writes no entry in TS.
    let env = json!([{ "key": "__proto__", "value": "x" }, { "key": "A", "value": "1" }]);
    assert_eq!(fx.create(server(env), Fail).await, ["mcp:constructor"]);
    assert_eq!(fx.doc().await["mcp_servers"]["constructor"], json!({ "command": "x", "env": { "A": "1" } }));
    refused(fx.try_create(server(json!([])), Fail).await, "ITEM_EXISTS");
}

/// an inherited server whose definition cannot be read keeps the transport grok reported
#[rt::test]
async fn an_inherited_server_without_a_definition_keeps_the_reported_transport() {
    let fx = setup().await;
    let mut state = read_json(&fx.state_path);
    let cursor = json!({ "name": "cursor-srv", "transport": "http", "source": { "type": "cursor", "path": "/x/.cursor/mcp.json" } });
    state["inspect"]["mcpServers"].as_array_mut().unwrap().push(cursor);
    write(&fx.state_path, &json::stringify(&state));
    let ProfileItemDetail::Mcp { mcp, .. } = fx.adapter.read_item("mcp:cursor-srv").await.unwrap() else { panic!("not an mcp detail") };
    assert_eq!(json::to_value(&mcp), json!({ "name": "cursor-srv", "transport": "http" }));
}

/// Not in the TS suite: a TOML date is no string, so an unquoted one is neither shown nor copied as text.
#[rt::test]
async fn a_date_in_a_server_is_not_copied_as_text() {
    let fx = setup().await;
    let server = "\n[mcp_servers.dated]\ncommand = \"x\"\nurl = 2024-01-02\nargs = [\"a\", 2024-01-02]\nenv = { DAY = 2024-01-02, K = \"v\" }\n";
    write(&fx.grok("config.toml"), &format!("{CONFIG}{server}"));
    let ProfileItemDetail::Mcp { mcp, .. } = fx.adapter.read_item("mcp:dated").await.unwrap() else { panic!("not an mcp detail") };
    assert_eq!((mcp.url, mcp.args), (None, Some(vec!["a".to_owned()])));
    assert_eq!(json::to_value(&mcp.env), json!([{ "key": "DAY", "set": true }, { "key": "K", "set": true }]));
    let PortableItem::Mcp { server } = fx.adapter.export_item("mcp:dated").await.unwrap() else { panic!("not an mcp item") };
    assert_eq!(json::to_value(&server.env), json!({ "K": "v" }));
}
