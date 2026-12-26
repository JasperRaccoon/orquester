//! Port of apps/daemon/src/agent-host/adapters/claude/profile-isolation.live.test.ts
//!
//! Agent Profiles: Claude isolation against the REAL CLI, with no model call (spec 2026-10-18 §6.1, §8). OPT-IN: runs only with
//! `ORQUESTER_CLAUDE_LIVE=1` (it spawns the installed `claude`; `ORQUESTER_CLAUDE_BIN` overrides the binary, else `claude` on PATH). Nothing
//! else in the suite runs the real CLI.
//!
//! A fake account config dir under the OS temp dir (user CLAUDE.md and `rules/`, a skill, a SYMLINKED skill, a command, an agent, user hooks,
//! `enabledPlugins`, user and local MCP servers in `.claude.json`, two installed marketplace plugins, one enabled only by the PROJECT's
//! settings) and a project with its own CLAUDE.md, skill, command and `.mcp.json`. `HOME` is a temp dir too, so the host's real config is never
//! read.
//!
//! The SDK `query()` runs with an input stream that never sends a prompt; the assertions read `get_context_usage` (the skills the MODEL is
//! shown, memory files, agents), `mcp_server_status` and `reload_plugins(true)` (loaded plugins). A Global launch of the same fixture is
//! checked first, so every "absent" below is a real absence.
use claude_sdk::{CanUseTool, McpSdkServerConfigWithInstance, Options, PermissionResult, Prompt, Query, QueryParams, can_use_tool, query};
use mcp_sdk::types::{CallToolResult, Tool};
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{BuildClaudeQueryOptionsInput, ClaudeQueryProfile, build_claude_query_options};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{
    ClaudeProfileLaunchWhere, claude_profile_launch_files, load_claude_profile_launch, write_claude_profile_launch_files,
};
use orq_adapter_claude_2::agent_host::adapters::claude::session_tools::ClaudeSessionToolsLaunch;
use orq_agent_host_session_tools_1::agent_host::session_tools::mcp_server::{SessionToolsListSource, build_session_tools_mcp_server};
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadProfile;
use orq_api_5::api_pkg::McpTransport;
use orq_api_agent_chat_13::api_pkg::agent_chat::RuntimeMode;
use orq_mcp_7::session_profiles::preparers::claude_testing::{FIXTURE_SETTINGS, make_claude_profile_fixture};
use orq_root_3::session_profiles::resolve::{ResolvedAgentSettings, ResolvedHook};
use orq_session_profiles_3::session_profiles::manifest::{PreparedManifestFor, write_prepared_manifest};
use orq_session_profiles_3::session_profiles::preparer::SessionProfilePreparer;
use orq_session_profiles_3::session_profiles::preparers::claude::ClaudePreparer;
use rt::date::Date;
use rt::fs::{MkdirOptions, RmOptions, WatchOptions, sync as fs, watch};
use rt::path::join;
use rt::process::node_path;
use rt::{Deferred, Env, Promise, Result, json, sort};
use serde_json::{Map, Value, json};
use std::rc::Rc;

fn claude_bin() -> Option<String> {
    rt::env::truthy("ORQUESTER_CLAUDE_BIN").or_else(|| {
        let path = rt::env::get("PATH").unwrap_or_default();
        path.split(':').map(|dir| join(&[dir, "claude"])).find(|bin| fs::access(bin, rt::fs::constants::X_OK).is_ok())
    })
}
/// The CLI the live tests run, or `None` (said on stdout) when they are not asked for.
fn live_bin() -> Option<String> {
    if rt::env::get("ORQUESTER_CLAUDE_LIVE").as_deref() != Some("1") {
        println!("skipped: set ORQUESTER_CLAUDE_LIVE=1 to run against the real claude CLI");
        return None;
    }
    let bin = claude_bin();
    if bin.is_none() {
        println!("skipped: no claude binary");
    }
    bin
}

fn write(path: &str, value: Value) {
    fs::mkdir(&join(&[path, ".."]), MkdirOptions::RECURSIVE).unwrap();
    let text = value.as_str().map_or_else(|| format!("{}\n", json::stringify_pretty(&value, 2)), str::to_owned);
    fs::write_file(path, text).unwrap();
}
fn md(name: &str) -> Value {
    format!("---\nname: {name}\ndescription: {name} description\n---\nbody\n").into()
}
/// An MCP server's command that exits at once.
fn idle_args() -> [&'static str; 2] {
    ["-e", "process.exit(1)"]
}
/// `{ [key]: value }`.
fn keyed(key: &str, value: Value) -> Value {
    Value::Object(Map::from_iter([(key.to_owned(), value)]))
}

/// The fake account, home and project (see the module header).
struct World {
    bin: String,
    root: String,
    home: String,
    config_dir: String,
    project: String,
    env: Env,
    markers: String,
}
impl Drop for World {
    fn drop(&mut self) {
        // `close()` does not wait for the CLI to exit, and it may still be writing its state files.
        let _ = fs::rm(&self.root, RmOptions::RECURSIVE_FORCE.max_retries(10));
    }
}

impl World {
    /// Under `/tmp`, outside the daemon user's home on purpose: Claude reads `.claude/skills` of every ancestor of the cwd below `$HOME`, and
    /// this fixture's `HOME` is fake; under the real home, the real `~/.claude/skills` would read as project skills.
    /// `ORQUESTER_CLAUDE_LIVE_TMP` overrides.
    fn new(bin: String) -> Self {
        let tmp = rt::env::get("ORQUESTER_CLAUDE_LIVE_TMP").unwrap_or_else(|| "/tmp".to_owned());
        let root = fs::mkdtemp(&join(&[&tmp, "orq-claude-live-"])).unwrap();
        let (home, config_dir, project) = (join(&[&root, "home"]), join(&[&root, "account", "home"]), join(&[&root, "work", "proj"]));
        let markers = join(&[&root, "markers"]);
        let config = |file: &str| join(&[&config_dir, file]);
        write(&config("CLAUDE.md"), json!("USER MEMORY\n"));
        write(&config("rules/user-rule.md"), json!("USER RULE\n"));
        write(&config("skills/user-skill/SKILL.md"), md("user-skill"));
        let linked = join(&[&root, "shared-skills", "linked-skill"]);
        write(&join(&[&linked, "SKILL.md"]), md("linked-skill"));
        fs::symlink(&linked, &config("skills/linked-skill")).unwrap();
        write(&config("commands/user-cmd.md"), json!("---\ndescription: user cmd\n---\nx\n"));
        write(&config("agents/user-agent.md"), json!("---\nname: user-agent\ndescription: a user agent\n---\nYou are.\n"));
        let user_hook = format!("touch '{}'", join(&[&markers, "user-hook"]));
        write(
            &config("settings.json"),
            json!({
                "enabledPlugins": {"gplug@fakemkt": true},
                "hooks": {"SessionStart": [{"hooks": [{"type": "command", "command": user_hook}]}]},
                "permissions": {"allow": ["Bash(ls:*)"]},
            }),
        );
        let marketplace = config("plugins/marketplaces/fakemkt");
        write(
            &join(&[&marketplace, ".claude-plugin", "marketplace.json"]),
            json!({
                "name": "fakemkt",
                "owner": {"name": "test"},
                "plugins": [{"name": "gplug", "source": "./gplug"}, {"name": "gplug2", "source": "./gplug2"}],
            }),
        );
        let mut installed = Map::new();
        for name in ["gplug", "gplug2"] {
            let cached = join(&[&config_dir, "plugins", "cache", "fakemkt", name, "1.0.0"]);
            for dir in [&join(&[&marketplace, name]), &cached] {
                write(&join(&[dir, ".claude-plugin", "plugin.json"]), json!({"name": name, "version": "1.0.0"}));
                let skill = format!("{name}-skill");
                write(&join(&[dir, "skills", &skill, "SKILL.md"]), md(&skill));
                write(&join(&[dir, "commands", &format!("{name}-cmd.md")]), json!("x"));
            }
            let entry = json!([{
                "scope": "user",
                "installPath": cached,
                "version": "1.0.0",
                "installedAt": "2026-10-01T00:00:00.000Z",
                "lastUpdated": "2026-10-01T00:00:00.000Z",
            }]);
            installed.insert(format!("{name}@fakemkt"), entry);
        }
        write(&config("plugins/installed_plugins.json"), json!({"version": 2, "plugins": installed}));
        write(
            &config("plugins/known_marketplaces.json"),
            json!({"fakemkt": {
                "source": {"source": "directory", "path": marketplace},
                "installLocation": marketplace,
                "lastUpdated": "2026-10-01T00:00:00.000Z",
            }}),
        );
        let idle = json!({"command": node_path(), "args": idle_args()});
        write(
            &config(".claude.json"),
            json!({
                "hasCompletedOnboarding": true,
                "mcpServers": {"usermcp": idle},
                "projects": keyed(&project, json!({"mcpServers": {"localmcp": idle}, "hasTrustDialogAccepted": true})),
            }),
        );

        let in_project = |file: &str| join(&[&project, file]);
        write(&in_project("CLAUDE.md"), json!("PROJECT MEMORY\n"));
        write(&in_project(".claude/settings.json"), json!({"enabledPlugins": {"gplug2@fakemkt": true}}));
        write(&in_project(".claude/skills/proj-skill/SKILL.md"), md("proj-skill"));
        write(&in_project(".claude/commands/proj-cmd.md"), json!("x"));
        write(&in_project(".mcp.json"), json!({"mcpServers": {"projmcp": idle}}));
        fs::mkdir(&home, MkdirOptions::RECURSIVE).unwrap();
        fs::mkdir(&markers, MkdirOptions::RECURSIVE).unwrap();

        let env = Env::from([
            ("PATH".into(), rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())),
            ("HOME".into(), home.clone()),
            ("CLAUDE_CONFIG_DIR".into(), config_dir.clone()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(), "1".into()),
        ]);
        Self { bin, root, home, config_dir, project, env, markers }
    }

    fn query_input(&self, tools: &SessionTools, profile: Option<ClaudeQueryProfile>) -> BuildClaudeQueryOptionsInput {
        BuildClaudeQueryOptionsInput {
            session_tools: Some(tools.launch.clone()),
            profile,
            ..BuildClaudeQueryOptionsInput::new(
                &self.project,
                &self.bin,
                self.env.clone(),
                RuntimeMode::ApprovalRequired,
                Vec::new(),
                join(&[&self.root, "attachments"]),
                noop(),
            )
        }
    }

    /// The options of a profile launch with `settings`; `tag` names its directories.
    async fn profile_options(&self, tag: &str, settings: ResolvedAgentSettings) -> (Options, SessionTools) {
        let mut fixture = make_claude_profile_fixture(&join(&[&self.root, "profile-src"]), settings).await.unwrap();
        fixture.resolved.hooks.push(ResolvedHook {
            id: "h9".into(),
            name: "start".into(),
            event: "SessionStart".into(),
            command: format!("touch '{}'", join(&[&self.markers, "profile-hook"])),
            ..ResolvedHook::default()
        });
        // No network from the fixture's servers: a refused local port and a command that exits.
        for server in &mut fixture.resolved.mcp_servers {
            if server.transport == McpTransport::Http {
                server.url = Some("http://127.0.0.1:9/mcp".into());
            } else {
                server.command = Some(node_path());
                server.args = Some(idle_args().map(str::to_owned).into());
            }
        }
        let prepared_dir = join(&[&self.root, "prepared", &format!("v{tag}")]);
        fs::mkdir(&prepared_dir, MkdirOptions::RECURSIVE.mode(0o700)).unwrap();
        let section = ClaudePreparer.prepare(&fixture.context(&prepared_dir, &prepared_dir)).await.unwrap();
        let manifest = PreparedManifestFor {
            profile_id: "p1".into(),
            revision: "3".into(),
            account_key: "shared".into(),
            prepared_at: Date::now().to_iso_string().unwrap(),
            fingerprint: None,
            agent_section: section,
            extra: Map::new(),
        };
        write_prepared_manifest(&prepared_dir, &manifest).await.unwrap();
        let profile = HostThreadProfile { profile_id: "p1".into(), revision: "3".into(), prepared_dir };
        let where_ = ClaudeProfileLaunchWhere {
            config_dir: self.config_dir.clone(),
            claude_json: join(&[&self.config_dir, ".claude.json"]),
            home: self.home.clone(),
            project_fs: None,
        };
        let launch = load_claude_profile_launch(Some(&profile), &self.project, &where_).await.unwrap().expect("a profile launch");
        let files = claude_profile_launch_files(&join(&[&self.root, "appdir-tmp"]), &format!("thread{tag}"));
        let tools = session_tools();
        let built = build_claude_query_options(self.query_input(&tools, Some(ClaudeQueryProfile { launch, files: files.clone() })));
        write_claude_profile_launch_files(&files, &built.profile_files.expect("the launch files")).await.unwrap();
        (built.options, tools)
    }

    fn marker_appears(&self, name: &str) -> Promise<()> {
        file_appears(&self.markers, name)
    }
}

/// Resolves once `dir/name` exists (an `fs.watch` event, no polling).
fn file_appears(dir: &str, name: &str) -> Promise<()> {
    let appeared = Deferred::new();
    let path = join(&[dir, name]);
    let (seen, watched) = (appeared.clone(), path.clone());
    let watcher = watch(dir, WatchOptions::default(), move |_| {
        if fs::exists(&watched) {
            seen.resolve(());
        }
    })
    .unwrap();
    if fs::exists(&path) {
        appeared.resolve(());
    }
    rt::spawn(async move {
        appeared.promise().await;
        watcher.close();
    })
}

#[derive(Debug)]
struct Observed {
    skills: Vec<String>,
    memory: Vec<String>,
    agents: Vec<String>,
    mcp: Vec<String>,
    plugins: Vec<String>,
}

/// `list.map(name).sort()`.
fn names(list: &Value, name: impl Fn(&Value) -> &Value) -> Vec<String> {
    let mut out: Vec<String> =
        list.as_array().into_iter().flatten().map(|entry| name(entry).as_str().unwrap_or_default().to_owned()).collect();
    sort::sort(&mut out);
    out
}

/// Starts the CLI with `options`, never sends a prompt, and reads what it loaded once Orquester's in-process server has been listed (it
/// connects after the handshake).
async fn observe(options: Options, tools: &SessionTools) -> Observed {
    let run = query(QueryParams { prompt: Prompt::never(), options: Options { persist_session: Some(false), ..options } }).unwrap();
    let seen = read_loaded(&*run, tools).await;
    run.close();
    seen.unwrap()
}
async fn read_loaded(run: &dyn Query, tools: &SessionTools) -> Result<Observed> {
    run.initialization_result().await?;
    tools.listed.clone().await;
    let usage = run.get_context_usage(None).await?;
    let mcp = run.mcp_server_status().await?;
    let plugins = run.reload_plugins(true).await?;
    assert!(usage["memoryFiles"].is_array() && usage["agents"].is_array() && mcp.is_array() && plugins["plugins"].is_array());
    let mut plugins = names(&plugins["plugins"], |plugin| if plugin["source"].is_null() { &plugin["name"] } else { &plugin["source"] });
    plugins.retain(|id| !id.ends_with("@builtin"));
    Ok(Observed {
        skills: names(&usage["skills"]["skillFrontmatter"], |skill| &skill["name"]),
        memory: names(&usage["memoryFiles"], |file| &file["path"]),
        agents: names(&usage["agents"], |agent| &agent["agentType"]),
        mcp: names(&mcp, |server| &server["name"]),
        plugins,
    })
}

fn noop() -> CanUseTool {
    can_use_tool(|_, _, _| async { Ok(Some(PermissionResult::allow(json!({})))) })
}

/// Orquester's in-process server as the adapter builds it, with one tool; `listed`: the CLI listed it.
struct SessionTools {
    launch: ClaudeSessionToolsLaunch,
    listed: Promise<()>,
}
struct OnePing(Deferred<()>);
impl SessionToolsListSource for OnePing {
    fn list(&self) -> Rc<[Tool]> {
        self.0.resolve(());
        let ping = Tool { name: "ping".into(), description: Some("ping".into()), input_schema: json!({"type": "object"}), ..Tool::default() };
        Rc::new([ping])
    }
    fn accepts(&self, _: &str) -> bool {
        false
    }
}
fn session_tools() -> SessionTools {
    let listed = Deferred::new();
    let invoke = Rc::new(|_| Box::pin(async { Ok(CallToolResult::default()) }) as rt::LocalBoxFuture<'static, Result<CallToolResult>>);
    let server = build_session_tools_mcp_server(Rc::new(OnePing(listed.clone())), invoke);
    let launch = ClaudeSessionToolsLaunch {
        server: McpSdkServerConfigWithInstance::new("orquester", server.instance()),
        instructions: "ORQUESTER".into(),
        allowed_tools: vec!["mcp__orquester__ping".into()],
        deny: Vec::new(),
        names: Rc::new(|| Rc::new(["ping".to_owned()].into())),
        release: Rc::new(|| {}),
    };
    SessionTools { launch, listed: listed.promise() }
}

fn has(list: &[String], name: &str) -> bool {
    list.iter().any(|entry| entry == name)
}

/// a Global launch of the fixture sees the user's items (baseline)
#[rt::test]
async fn a_global_launch_sees_the_users_items() {
    let Some(bin) = live_bin() else { return };
    let world = World::new(bin);
    let tools = session_tools();
    let options = build_claude_query_options(world.query_input(&tools, None)).options;
    let user_hook = world.marker_appears("user-hook");
    let seen = observe(options, &tools).await;
    user_hook.await;
    for name in ["user-skill", "linked-skill", "user-cmd", "gplug:gplug-skill", "gplug2:gplug2-skill", "proj-skill", "proj-cmd"] {
        assert!(has(&seen.skills, name), "Global lists {name}: {:?}", seen.skills);
    }
    assert!(seen.memory.iter().any(|path| path.ends_with("account/home/CLAUDE.md")), "{:?}", seen.memory);
    assert!(has(&seen.agents, "user-agent"), "{:?}", seen.agents);
    for name in ["usermcp", "localmcp", "projmcp", "orquester"] {
        assert!(has(&seen.mcp, name), "Global has {name}: {:?}", seen.mcp);
    }
    assert_eq!(seen.plugins, ["gplug2@fakemkt", "gplug@fakemkt"]);
}

/// a profile launch sees only the profile's items, the project's own and Orquester's
#[rt::test]
async fn a_profile_launch_sees_only_the_profiles_items() {
    let Some(bin) = live_bin() else { return };
    let world = World::new(bin);
    let (options, tools) = world.profile_options("-", FIXTURE_SETTINGS).await;
    let profile_hook = world.marker_appears("profile-hook");
    let seen = observe(options, &tools).await;
    // SessionStart hooks run at startup, side by side: the profile's ran, the user's did not.
    profile_hook.await;
    assert!(!fs::exists(&join(&[&world.markers, "user-hook"])), "the user's SessionStart hook stays out");
    assert_eq!(
        seen.skills,
        ["dev-kit:git:pr", "dev-kit:review", "proj-cmd", "proj-skill", "toolbox:fmt", "toolbox:lint", "workflow-authoring"]
    );
    assert_eq!(seen.memory, [join(&[&world.project, "CLAUDE.md"])], "no user CLAUDE.md or rules");
    assert!(!has(&seen.agents, "user-agent"), "{:?}", seen.agents);
    assert_eq!(seen.mcp, ["docs", "orquester", "plugin:toolbox:db", "projmcp", "search"]);
    assert_eq!(seen.plugins, ["dev-kit@inline", "toolbox@inline"], "no installed plugin, not even the project-enabled one");
}

/// the Workflow tool off drops workflow-authoring; built-ins shown lifts the allow-list
#[rt::test]
async fn the_workflow_tool_off_and_builtins_shown() {
    let Some(bin) = live_bin() else { return };
    let world = World::new(bin);
    let (options, tools) =
        world.profile_options("-off-", ResolvedAgentSettings { claude_workflow_tool: false, ..FIXTURE_SETTINGS }).await;
    let off = observe(options, &tools).await;
    assert!(!has(&off.skills, "workflow-authoring"), "{:?}", off.skills);
    let (options, tools) =
        world.profile_options("-shown-", ResolvedAgentSettings { hide_builtin_skills: false, ..FIXTURE_SETTINGS }).await;
    let shown = observe(options, &tools).await;
    assert!(has(&shown.skills, "workflow-authoring"));
    assert!(shown.skills.len() > off.skills.len(), "built-in skills listed");
    for name in ["user-skill", "linked-skill", "user-cmd", "gplug:gplug-skill", "gplug2:gplug2-skill"] {
        assert!(!has(&shown.skills, name), "{name} stays out with built-ins shown");
    }
}
