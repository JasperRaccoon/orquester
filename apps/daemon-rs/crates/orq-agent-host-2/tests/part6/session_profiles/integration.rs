//! Port of apps/daemon/src/session-profiles/integration.test.ts
//!
//! Agent Profiles end to end across the daemon / agent-host seam, with no real CLI: the real profile store and service, the real
//! preparation lifecycle with every real preparer (Codex seeds through the fake `codex app-server`), the real launch resolver and contributions, the
//! real `AgentChatService` talking over its unix socket to a real agent-host server on the real orchestrator, and the host's refresh before every
//! session start going through the daemon's real socket route. Only the provider adapters are scripted: each start's `StartSessionInput` plus the
//! thread's `launch.json` are then turned into what the provider would be started with by each adapter's own profile code
//! (`load_claude_profile_launch` + `build_claude_query_options`, `codex_profile_launch`, `prepare_grok_profile_spawn`, the OpenCode keyed server's
//! env), against a temp HOME whose Global setup has real and SYMLINKED skills, MCP servers, plugins and hooks for all four agents.
//!
//! What each test proves is in its name; per-agent output details are the per-agent unit tests'.
use crate::common::*;
use async_trait::async_trait;
use claude_sdk::{PermissionResult, SettingSource, Skills};
use fastify::Fastify;
use futures::future::join_all;
use futures::join;
use indexmap::IndexSet;
use orq_adapter_claude_2::agent_host::adapters::claude::launch::{BuildClaudeQueryOptionsInput, ClaudeQueryProfile, build_claude_query_options};
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{
    ClaudeProfileLaunchWhere, claude_profile_launch_files, load_claude_profile_launch,
};
use orq_adapter_codex_5::agent_host::adapters::codex::profile::{codex_profile_launch, codex_profile_skill_disables};
use orq_adapter_grok_3::agent_host::adapters::grok::profile_launch::{GrokProfileSpawnInput, prepare_grok_profile_spawn};
use orq_adapters_1::agent_host::adapters::profile_manifest::load_profile_manifest;
use orq_agent_chat_2::agent_chat::activity_ladder::ChatPushType;
use orq_agent_chat_2::agent_chat::profile_launch_route::{ThreadLaunchProfileRouteDeps, register_thread_launch_profile_route};
use orq_agent_chat_2::agent_chat::supervisor::{NewServiceSessionOptions, SupervisorTmux};
use orq_agent_chat_3::agent_chat::proxy_routes::SwitchProfileInput;
use orq_agent_chat_4::agent_chat::summary::{SummaryBroadcaster, SummaryPush};
use orq_agent_chat_5::agent_chat::service::{
    AgentChatService, AgentChatServiceOptions, ChatLaunchEnv, ChatSessionProfiles, CreateAgentChatRequest,
};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::ThreadLaunchConfig;
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_profile::{
    DaemonLaunchProfileClientOptions, create_daemon_launch_profile_client,
};
use orq_agent_host_server_1::agent_host::server::http_server::{AgentHostServer, AgentHostServerOptions, create_agent_host_server};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadProfile, agent_host_auth_value};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileLogger};
use orq_api_5::api_pkg::{CreateSessionProfileRequest, SESSION_PROFILE_AGENTS, SessionProfileAgentId, SessionSummary};
use orq_config_3::config_pkg::{agent_host_socket_path, agent_host_token_path, parse_sessions_config};
use orq_session_profiles_1::session_profiles::manifest::codex::CodexPreparedSection;
use orq_session_profiles_1::session_profiles::store::{SessionProfileStore, SessionProfileStoreOptions};
use orq_session_profiles_3::session_profiles::launch::{PreparedDirLeases, ProfileLaunchResolverOptions, create_profile_launch_resolver};
use orq_session_profiles_3::session_profiles::lifecycle::{SessionProfileLifecycle, SessionProfileLifecycleOptions};
use orq_session_profiles_3::session_profiles::service::{SessionProfileService, SessionProfileServiceOptions};
use rt::json::{from_value, stringify};
use rt::net::ListenOptions;
use rt::path::join as join_path;
use rt::testing::fixture_path;
use rt::{Env, fs};
use std::cell::OnceCell;

use orq_api_5::api_pkg::AgentProfileAgentId::{Claude, Codex, Grok, Opencode};

const HOST_TOKEN: &str = "integration-token";
/// A managed account per agent; OpenCode chats run on the System identity ("").
fn account(agent: SessionProfileAgentId) -> &'static str {
    match agent {
        Claude => "acc-claude",
        Codex => "acc-codex",
        Grok => "acc-grok",
        Opencode => "",
    }
}
/// The same, `None` for the System identity.
fn managed_account(agent: SessionProfileAgentId) -> Option<&'static str> {
    Some(account(agent)).filter(|id| !id.is_empty())
}
/// The agent's home variable, "" for OpenCode.
fn home_var(agent: SessionProfileAgentId) -> &'static str {
    match agent {
        Claude => "CLAUDE_CONFIG_DIR",
        Codex => "CODEX_HOME",
        Grok => "GROK_HOME",
        Opencode => "",
    }
}
/// Every name the fake Global setup defines; none may reach a profile chat.
const GLOBAL_NAMES: [&str; 13] = [
    "global-claude-skill",
    "global-linked-skill",
    "global-agents-skill",
    "global-codex-skill",
    "global-grok-skill",
    "global-oc-skill",
    "global-claude-mcp",
    "global-codex-mcp",
    "global-grok-mcp",
    "global-oc-mcp",
    "global-plugin",
    "GLOBAL-INSTRUCTIONS",
    "global-hook",
];

fn skill_md(name: &str) -> String {
    format!("---\nname: {name}\ndescription: {name} skill\n---\nUse {name}.\n")
}

// The fake machine: a HOME with every agent's Global setup, accounts, a project

struct World {
    root: TempDir,
    appdir: String,
    homes: AgentHomes,
    project: String,
    /// What the registry answers as Codex's binary; `None` = not installed (its preparation fails).
    codex_bin: RefCell<Option<String>>,
}

impl World {
    fn make() -> Rc<Self> {
        let root = temp_dir("orq-ap-e2e-");
        let home = root.join("home");
        let at = |parts: &[&str]| join_path(&[&[home.as_str()], parts].concat());
        let homes = AgentHomes {
            claude_dir: at(&[".claude"]),
            claude_json: at(&[".claude.json"]),
            codex_home: at(&[".codex"]),
            grok_home: at(&[".grok"]),
            opencode_dir: at(&[".config", "opencode"]),
            agents_skills_dir: at(&[".agents", "skills"]),
            home: home.clone(),
        };
        let link = |target: &str, path: &str| fs::sync::symlink(target, path).unwrap();
        // Dotfile-managed skills, linked into the agents' skill dirs (real setups do this; Grok follows links).
        root.write("home/dotfiles/global-linked-skill/SKILL.md", skill_md("global-linked-skill"));
        root.write("home/dotfiles/global-agents-skill/SKILL.md", skill_md("global-agents-skill"));

        // Claude Global: a real and a symlinked skill, an MCP server, a hook, an installed plugin, CLAUDE.md.
        root.write("home/.claude/skills/global-claude-skill/SKILL.md", skill_md("global-claude-skill"));
        link(&at(&["dotfiles", "global-linked-skill"]), &at(&[".claude", "skills", "global-linked-skill"]));
        root.write("home/.claude/CLAUDE.md", "GLOBAL-INSTRUCTIONS\n");
        let settings = json!({
            "model": "opus",
            "permissions": { "allow": ["Bash(ls:*)"] },
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "global-hook" }] }] },
            "enabledPlugins": { "global-plugin@mkt": true },
        });
        root.write("home/.claude/settings.json", stringify(&settings));
        let installed = json!({ "version": 2, "plugins": { "global-plugin@mkt": [{ "scope": "user", "installPath": "/x", "version": "1" }] } });
        root.write("home/.claude/plugins/installed_plugins.json", stringify(&installed));
        root.write("home/.claude.json", stringify(&json!({ "mcpServers": { "global-claude-mcp": { "command": "global-claude-mcp" } } })));
        // `~/.agents/skills`: Codex reads it whatever CODEX_HOME is; Grok ignores it by path.
        std::fs::create_dir_all(&homes.agents_skills_dir).unwrap();
        link(&at(&["dotfiles", "global-agents-skill"]), &at(&[".agents", "skills", "global-agents-skill"]));

        // Codex Global.
        let codex_config = [
            "model = \"gpt-5.5\"",
            "approval_policy = \"on-request\"",
            "",
            "[mcp_servers.global-codex-mcp]",
            "command = \"global-codex-mcp\"",
            "",
            "[plugins.\"global-plugin@mkt\"]",
            "enabled = true",
            "",
        ];
        root.write("home/.codex/config.toml", codex_config.join("\n"));
        root.write("home/.codex/AGENTS.md", "GLOBAL-INSTRUCTIONS\n");
        root.write("home/.codex/skills/global-codex-skill/SKILL.md", skill_md("global-codex-skill"));
        root.write("home/.codex/sessions/rollout-old.jsonl", "{}\n");
        root.write("home/.codex/auth.json", "{\"system\":true}\n");

        // Grok Global.
        let grok_config = ["[ui]", "theme = \"dark\"", "", "[mcp_servers.global-grok-mcp]", "command = \"global-grok-mcp\"", ""];
        root.write("home/.grok/config.toml", grok_config.join("\n"));
        root.write("home/.grok/AGENTS.md", "GLOBAL-INSTRUCTIONS\n");
        root.write("home/.grok/skills/global-grok-skill/SKILL.md", skill_md("global-grok-skill"));
        std::fs::create_dir_all(at(&[".grok", "sessions"])).unwrap();

        // OpenCode Global, beside another tool's config the shadow must keep.
        let open_code = json!({ "model": "anthropic/claude", "mcp": { "global-oc-mcp": { "type": "local", "command": ["global-oc-mcp"] } } });
        root.write("home/.config/opencode/opencode.json", stringify(&open_code));
        root.write("home/.config/opencode/AGENTS.md", "GLOBAL-INSTRUCTIONS\n");
        root.write("home/.config/opencode/skills/global-oc-skill/SKILL.md", skill_md("global-oc-skill"));
        root.write("home/.config/gh/hosts.yml", "github.com: {}\n");

        // Managed accounts, linked to Global the way `sync_account_home` does.
        let claude_account = root.join("accounts/claude/acc-claude");
        std::fs::create_dir_all(&claude_account).unwrap();
        for entry in ["settings.json", "plugins", "skills", "CLAUDE.md"] {
            link(&at(&[".claude", entry]), &join_path(&[&claude_account, entry]));
        }
        root.write("accounts/codex/acc-codex/auth.json", "{\"account\":\"acc-codex\"}\n");
        link(&at(&[".codex", "sessions"]), &root.join("accounts/codex/acc-codex/sessions"));
        root.write("accounts/grok/acc-grok/auth.json", "{\"account\":\"acc-grok\"}\n");

        // The project (under HOME, so Claude's walk for project `.claude/` dirs stops there): its own skill and MCP server stay, as in a Global chat.
        root.write("home/work/project/.claude/skills/repo-skill/SKILL.md", skill_md("repo-skill"));
        root.write("home/work/project/.mcp.json", stringify(&json!({ "mcpServers": { "repo-mcp": { "command": "repo-mcp" } } })));

        let (node, fake) = (rt::process::node_path(), fixture_path("agent-isolation/testing/fake-codex-seed.mjs"));
        let codex_bin = root.write("bin/codex", format!("#!/bin/sh\nexec '{node}' '{fake}' \"$@\"\n"));
        fs::sync::chmod(&codex_bin, 0o755).unwrap();

        Rc::new(Self { appdir: root.join("appdir"), project: at(&["work", "project"]), homes, codex_bin: RefCell::new(Some(codex_bin)), root })
    }

    /// The managed account's home; `None` for OpenCode, which has none.
    fn account_home(&self, agent: SessionProfileAgentId) -> Option<String> {
        managed_account(agent).map(|id| self.root.join(&format!("accounts/{}/{id}", agent.as_str())))
    }
    fn system_home(&self, agent: SessionProfileAgentId) -> String {
        match agent {
            Claude => &self.homes.claude_dir,
            Codex => &self.homes.codex_home,
            Grok => &self.homes.grok_home,
            Opencode => &self.homes.opencode_dir,
        }
        .clone()
    }
    fn route_socket(&self) -> String {
        self.root.join("daemon-route.sock")
    }
}

// The daemon (profiles + AgentChatService + its socket route) and the agent host

fn entry_for(agent: &str) -> Value {
    json!({
        "id": agent, "name": agent, "kind": "agent", "bin": [agent], "resolvedBin": format!("/usr/bin/{agent}"), "enabled": true,
        "installState": "idle", "version": "1.0.0", "chat": { "adapter": agent },
    })
}

struct AdoptOnlyTmux;
#[async_trait(?Send)]
impl SupervisorTmux for AdoptOnlyTmux {
    async fn has_service_session(&self, _: &str) -> Result<bool> {
        Ok(false)
    }
    async fn list_service_sessions(&self, _: &str) -> Result<Vec<String>> {
        Ok(Vec::new())
    }
    async fn kill_service_session(&self, _: &str) -> Result<()> {
        Err(Error::new("the test never kills its host"))
    }
    async fn new_service_session(&self, _: NewServiceSessionOptions) -> Result<()> {
        Err(Error::new("the test adopts its in-process host"))
    }
}
struct Silent;
impl SummaryBroadcaster for Silent {
    fn publish(&self, _: &str, _: &str, _: Value) {}
}
#[async_trait(?Send)]
impl SummaryPush for Silent {
    async fn notify_structural(&self, _: &SessionSummary, _: ChatPushType) {}
}

impl ProfileLogger for Silent {
    fn info(&self, _: &str) {}
    fn warn(&self, _: &str) {}
}

/// The leases of the chat service, which is made after the lifecycle that asks for them.
#[derive(Default)]
struct ChatLeases(OnceCell<Rc<AgentChatService>>);
#[async_trait(?Send)]
impl PreparedDirLeases for ChatLeases {
    async fn in_use(&self) -> Result<IndexSet<String>> {
        self.0.get().ok_or_else(|| Error::new("no chat service yet"))?.profile_leases().await
    }
}

struct Daemon {
    profiles: Rc<SessionProfileService>,
    lifecycle: Rc<SessionProfileLifecycle>,
    chat: Rc<AgentChatService>,
    route: Fastify,
}

impl Daemon {
    /// `records`: the chat tabs `sessions.json` held (a restart adopts them before `init`, as `index.ts`).
    async fn start(world: &Rc<World>, records: Value) -> Self {
        let store = SessionProfileStore::new(SessionProfileStoreOptions { appdir: world.appdir.clone(), now: None, new_id: None });
        store.init().await.unwrap();
        let leases = Rc::new(ChatLeases::default());
        let (homes, bins) = (world.clone(), world.clone());
        let lifecycle = SessionProfileLifecycle::new(SessionProfileLifecycleOptions {
            default_account_id: Some(Rc::new(|agent| managed_account(agent).map(str::to_owned))),
            cli_version: Some(Rc::new(|_| Some("1.0.0".into()))),
            cli_bin: Some(Rc::new(move |agent| match agent {
                Codex => bins.codex_bin.borrow().clone(),
                agent => Some(format!("/usr/bin/{}", agent.as_str())),
            })),
            leases: Some(leases.clone()),
            logger: Some(Rc::new(Silent)),
            ..SessionProfileLifecycleOptions::new(
                world.appdir.clone(),
                store.clone(),
                world.homes.clone(),
                Rc::new(move |agent, account_id| if account_id == account(agent) { homes.account_home(agent) } else { None }),
            )
        });
        let profiles = SessionProfileService::new(SessionProfileServiceOptions {
            prepare_status: Some(lifecycle.prepare_status_source()),
            ..SessionProfileServiceOptions::new(store)
        });
        profiles.init().await.unwrap();
        lifecycle.attach(&profiles.events);
        lifecycle.start().await.unwrap();

        let (launching, resolving, names, claude_json) = (world.clone(), world.clone(), profiles.clone(), world.homes.claude_json.clone());
        let account_of = |agent: &str| json!({ "id": format!("acc-{agent}"), "agent": agent, "label": agent, "createdAt": "2026-10-18T00:00:00.000Z" });
        let listed = ["claude", "codex", "grok"].map(account_of);
        let accounts = json!({ "accounts": listed, "defaults": {} });
        let chat = AgentChatService::new(AgentChatServiceOptions {
            base_dir: world.appdir.clone(),
            now: None,
            daemon_socket_path: None,
            daemon_dir: join_path(&[&world.appdir, "daemon"]),
            platform: "linux".into(),
            cwd: world.appdir.clone(),
            session_path: "/usr/bin".into(),
            env: Env::default(),
            tmux: Some(Rc::new(AdoptOnlyTmux)),
            broadcaster: Rc::new(Silent),
            push: Rc::new(Silent),
            registry_entry: Rc::new(|ref_id| SessionProfileAgentId::from_name(ref_id).map(|_| from_value(entry_for(ref_id)).unwrap())),
            resolve_launch_env: Rc::new(move |entry, ctx| {
                let agent = SessionProfileAgentId::from_name(&entry.id).unwrap();
                let requested = ctx.account_id.unwrap_or_else(|| account(agent).into());
                let launch = if requested.is_empty() || requested != account(agent) {
                    ChatLaunchEnv::default()
                } else {
                    let env = Env::from([(home_var(agent).to_owned(), launching.account_home(agent).unwrap())]);
                    ChatLaunchEnv { env, account_id: Some(requested), ..Default::default() }
                };
                Box::pin(async move { Ok(Some(launch)) })
            }),
            system_claude_config_file: Rc::new(move || claude_json.clone()),
            resolve_trusted_project_dir: Rc::new(|_| Box::pin(async { Ok(None) })),
            local_images: None,
            send_attachment: Rc::new(|_, _| Box::pin(async { Err(Error::new("no attachment is sent here")) })),
            html_preview: None,
            list_managed_accounts: Some(Rc::new(move || from_value(accounts.clone()).unwrap())),
            session_profiles: Some(ChatSessionProfiles {
                resolve: create_profile_launch_resolver(ProfileLaunchResolverOptions {
                    lifecycle: lifecycle.clone(),
                    account_home: Some(Rc::new(move |agent, account_id| match account_id {
                        None => Some(resolving.system_home(agent)),
                        Some(_) => resolving.account_home(agent),
                    })),
                }),
                profile_name: Some(Rc::new(move |profile_id| {
                    let profiles = names.clone();
                    Box::pin(async move { Ok(profiles.deleted_name(&profile_id).await) })
                })),
                catalog: None,
            }),
            boxes: None,
            git_status_short: None,
            logger: None,
        });
        assert!(leases.0.set(chat.clone()).is_ok());
        chat.chat.adopt(&parse_sessions_config(&records).unwrap().sessions);

        // The daemon's socket-only route the host asks before every profile session start.
        let route_socket = world.route_socket();
        let _ = std::fs::remove_file(&route_socket);
        let route = Fastify::default();
        let resolving = chat.clone();
        let deps = ThreadLaunchProfileRouteDeps {
            authorize_host: Rc::new(|authorization| authorization == Some(agent_host_auth_value(HOST_TOKEN).as_str())),
            resolve: Rc::new(move |thread_id, profile_id, _| {
                let chat = resolving.clone();
                Box::pin(async move { chat.thread_launch_profile(&thread_id, &profile_id, None).await })
            }),
            logger: None,
        };
        register_thread_launch_profile_route(&route, deps);
        route.listen(ListenOptions { path: Some(route_socket), ..Default::default() }).await.unwrap();
        Self { profiles, lifecycle, chat, route }
    }
    async fn stop(&self) {
        self.lifecycle.gc().await;
        self.chat.stop().await;
        self.route.close().await.unwrap();
        self.lifecycle.stop();
    }
    /// The profile prepared for every agent, on its account.
    async fn all_ready(&self, profile_id: &str) {
        let readied = join_all(SESSION_PROFILE_AGENTS.iter().map(|agent| self.lifecycle.ensure_ready(profile_id, *agent, managed_account(*agent)))).await;
        for ready in readied {
            ready.unwrap();
        }
        self.lifecycle.gc().await;
    }
}

struct Host {
    test: TestHost,
    server: Rc<AgentHostServer>,
}

impl Host {
    /// The agent host: the real orchestrator and socket server, scripted provider adapters.
    async fn start(world: &World, previous: Option<&Host>) -> Self {
        let daemon_dir = join_path(&[&world.appdir, "daemon"]);
        std::fs::create_dir_all(&daemon_dir).unwrap();
        let token_path = agent_host_token_path(&world.appdir, 0);
        fs::sync::write_file(&token_path, format!("{HOST_TOKEN}\n")).unwrap();
        fs::sync::chmod(&token_path, 0o600).unwrap();
        let route_socket = world.route_socket();
        let scripted = SESSION_PROFILE_AGENTS.iter().map(|agent| scripted(AgentAdapterId::from_name(agent.as_str()).unwrap())).collect::<Vec<_>>();
        let test = create_test_host(TestHostOptions {
            adapters: adapters(&scripted.iter().collect::<Vec<_>>()),
            store: previous.map(|host| host.test.store.clone()),
            launch_configs: previous.map(|host| host.test.launch_configs.clone()),
            launch_profile: Some(create_daemon_launch_profile_client(DaemonLaunchProfileClientOptions {
                socket_path: Rc::new(move || route_socket.clone()),
                token: HOST_TOKEN.into(),
                timeout_ms: None,
            })),
            ..Default::default()
        });
        for adapter in test.adapters.values() {
            test.orchestrator.consume(adapter.clone()).detach();
        }
        let socket_path = agent_host_socket_path(&world.appdir, "linux", 0);
        let _ = std::fs::remove_file(&socket_path);
        let server = create_agent_host_server(AgentHostServerOptions {
            host_instance_id: "host-e2e".into(),
            token: HOST_TOKEN.into(),
            socket_path,
            tmp_dir: join_path(&[&world.appdir, "tmp"]),
            started_at: "2026-10-18T00:00:00.000Z".into(),
            ..server_options(&test, &world.root)
        });
        server.listen().await.unwrap();
        Self { test, server }
    }
    async fn stop(&self) {
        self.server.close().await;
        self.test.stop().await.unwrap();
    }
}

struct Machine {
    world: Rc<World>,
    daemon: Daemon,
    host: Host,
}

impl Machine {
    async fn boot() -> Self {
        let world = World::make();
        let host = Host::start(&world, None).await;
        let daemon = Daemon::start(&world, json!({})).await;
        daemon.chat.init().await.unwrap();
        Self { world, daemon, host }
    }
    /// Both processes stop and start again on the same appdir, store and launch configs.
    async fn restart(&mut self) {
        let records = json!({ "version": 1, "sessions": self.daemon.chat.chat.records() });
        self.daemon.stop().await;
        self.restart_host().await;
        self.daemon = Daemon::start(&self.world, records).await;
        self.daemon.chat.init().await.unwrap();
    }
    /// Only the agent host restarts (an upgrade, a crash): every thread's next turn starts anew.
    async fn restart_host(&mut self) {
        self.host.stop().await;
        self.host = Host::start(&self.world, Some(&self.host)).await;
    }
    async fn stop(self) {
        self.daemon.stop().await;
        self.host.stop().await;
    }

    fn head(&self, thread_id: &str) -> ThreadHead {
        self.host.test.store.heads.borrow()[thread_id].clone()
    }
    fn tab(&self, thread_id: &str) -> SessionSummary {
        self.daemon.chat.chat.get(thread_id).unwrap()
    }
    fn resume_cursor(&self, thread_id: &str) -> Value {
        let bindings = self.host.test.store.bindings.borrow();
        bindings.get(thread_id).map(|binding| binding.resume_cursor.clone()).filter(rt::json::truthy).expect("the first turn learned a resume cursor")
    }
    /// Its `StartSessionInput`s, as JSON.
    fn starts(&self, thread_id: &str) -> Vec<Value> {
        let mut starts = vec![];
        for adapter in self.host.test.adapters.values() {
            let calls = adapter.calls.borrow();
            let started = calls.iter().filter(|call| call.kind == ScriptedCallKind::StartSession && call.thread_id.as_deref() == Some(thread_id));
            starts.extend(started.map(|call| call.detail.clone().unwrap()));
        }
        starts
    }
    fn last_start(&self, thread_id: &str) -> Value {
        self.starts(thread_id).pop().unwrap_or_else(|| panic!("thread {thread_id} never started"))
    }
    fn launch_config(&self, thread_id: &str) -> ThreadLaunchConfig {
        let entries = self.host.test.launch_configs.entries.borrow();
        entries.get(thread_id).cloned().unwrap_or_else(|| panic!("thread {thread_id} has no launch.json"))
    }
}

// Profiles, chats, turns

fn skill_draft(skill: &str) -> Value {
    let frontmatter = json!({ "name": skill, "description": format!("{skill} skill") });
    json!({ "kind": "skill", "document": { "name": skill, "frontmatter": frontmatter, "body": format!("Use {skill}.\n") } })
}

/// A profile with one skill, one MCP server (a secret env value) and instructions, all agents.
async fn make_profile(daemon: &Daemon, name: &str, skill: &str, mcp: &str) -> String {
    let profiles = &daemon.profiles;
    let created = profiles.create(CreateSessionProfileRequest { name: name.into(), ..Default::default() }).await.unwrap();
    let mut revision = created.revision.clone();
    let server = json!({ "name": mcp, "transport": "stdio", "command": mcp, "env": [{ "key": "TOKEN", "value": format!("secret-{mcp}") }] });
    for draft in [skill_draft(skill), json!({ "kind": "mcp", "mcp": server })] {
        revision = profiles.create_item(&created.id, &revision, from_value(draft).unwrap()).await.unwrap().profile.revision.clone();
    }
    profiles.write_instructions(&created.id, &revision, &format!("{}-INSTRUCTIONS\n", name.to_uppercase())).await.unwrap();
    daemon.all_ready(&created.id).await;
    created.id.clone()
}

async fn add_skill(daemon: &Daemon, profile_id: &str, skill: &str) {
    let revision = daemon.profiles.get(profile_id).await.unwrap().revision.clone();
    daemon.profiles.create_item(profile_id, &revision, from_value(skill_draft(skill)).unwrap()).await.unwrap();
}

async fn try_create_chat(m: &Machine, agent: SessionProfileAgentId, profile_id: Option<&str>, unattended: bool) -> Result<SessionSummary> {
    let mut body = json!({
        "kind": "agent-chat", "refId": agent, "projectPath": m.world.project, "cwd": m.world.project,
        "accountId": managed_account(agent).unwrap_or("system"),
        "chat": { "modelSelection": { "model": "test-model" } },
    });
    if let Some(profile_id) = profile_id {
        body["profileId"] = json!(profile_id);
    }
    if unattended {
        body["chat"]["unattended"] = json!(true);
    }
    m.daemon.chat.create_session(CreateAgentChatRequest::from_body(&body), 0).await
}
async fn create_chat(m: &Machine, agent: SessionProfileAgentId, profile_id: Option<&str>) -> SessionSummary {
    try_create_chat(m, agent, profile_id, false).await.unwrap()
}

fn next_command() -> u32 {
    thread_local! {
        static SEQ: Cell<u32> = const { Cell::new(0) };
    }
    SEQ.set(SEQ.get() + 1);
    SEQ.get()
}

async fn turn(m: &Machine, thread_id: &str) {
    let host = &m.host.test;
    command(host, thread_id, "turn", json!({ "commandId": format!("e2e-{}", next_command()), "input": "go" })).await.unwrap();
    host.settle().await.unwrap();
}

async fn complete_turn(m: &Machine, thread_id: &str) {
    let host = &m.host.test;
    let ready = json!({ "session": { "status": "ready", "activeTurnId": null } });
    let event = domain_event(&format!("turn-end-{}", next_command()), thread_id, &host.clock.now_iso(), "thread.session-set", ready);
    host.orchestrator.ingestion_sink(thread_id, vec![event]).await.unwrap();
    host.settle().await.unwrap();
}

async fn switch_profile(m: &Machine, thread_id: &str, command_id: &str, profile_id: Value) {
    let input = SwitchProfileInput { command_id: command_id.into(), profile_id: Some(profile_id) };
    m.daemon.chat.switch_profile(thread_id, input).await.unwrap();
}

// What the provider would be started with, per agent (each adapter's own code)

struct Effective {
    /// The skills the model would list (names), project ones included.
    skills: Vec<String>,
    /// The MCP servers the CLI would connect.
    mcp: Vec<String>,
    /// Everything else the launch carries, serialized: no Global name may appear in it.
    text: String,
}

/// The names in a directory, sorted; none when it does not read.
fn dir_names(dir: &str) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten();
    sorted(entries.map(|entry| entry.unwrap().file_name().into_string().unwrap()))
}
fn sorted(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort();
    names
}
fn keys_of(value: &Value) -> Vec<String> {
    sorted(value.as_object().into_iter().flatten().map(|(key, _)| key.clone()))
}
fn read(parts: &[&str]) -> String {
    let path = join_path(parts);
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"))
}
fn toml_of(text: &str) -> Value {
    Value::Object(toml_patch::parse(text).unwrap().to_json().unwrap())
}
fn strings(value: &Value) -> Vec<&str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

fn claude_input(m: &Machine, start: &Value, env: Env) -> BuildClaudeQueryOptionsInput {
    BuildClaudeQueryOptionsInput::new(
        start["cwd"].as_str().unwrap(),
        "/usr/bin/claude",
        env,
        from_value(start["runtimeMode"].clone()).unwrap(),
        vec![],
        m.world.root.join("attachments"),
        claude_sdk::can_use_tool(|_, _, _| async { Ok(Some(PermissionResult::allow(json!({})))) }),
    )
}

async fn effective(m: &Machine, agent: SessionProfileAgentId, thread_id: &str) -> Effective {
    let start = m.last_start(thread_id);
    let config = m.launch_config(thread_id);
    let env = config.launch_env.clone().unwrap_or_default();
    assert!(start["profile"].is_object(), "a profile chat starts with its profile");
    let profile: HostThreadProfile = from_value(start["profile"].clone()).unwrap();
    assert_eq!(config.profile.as_ref(), Some(&profile), "launch.json holds the profile the start got");
    let dir = profile.prepared_dir.as_str();
    assert!(dir.starts_with(&join_path(&[&m.world.appdir, "daemon", "session-profiles", "prepared", &profile.profile_id])));
    // MCP secret values live in the prepared 0600 files only: never in launch.json or the start input.
    assert!(!stringify(&config).contains("secret-") && !stringify(&start).contains("secret-"), "no secret on the wire");
    match agent {
        Claude => effective_claude(m, thread_id, &start, env, &profile).await,
        Codex => effective_codex(m, &start, &env, &profile).await,
        Grok => effective_grok(m, env, &profile).await,
        Opencode => effective_open_code(&start, &profile),
    }
}

async fn effective_claude(m: &Machine, thread_id: &str, start: &Value, env: Env, profile: &HostThreadProfile) -> Effective {
    let config_dir = env.get("CLAUDE_CONFIG_DIR").cloned();
    assert_eq!(config_dir, m.world.account_home(Claude), "Claude keeps the account's config dir");
    let config_dir = config_dir.unwrap();
    let places = ClaudeProfileLaunchWhere {
        claude_json: join_path(&[&config_dir, ".claude.json"]),
        config_dir,
        home: m.world.homes.home.clone(),
        project_fs: None,
    };
    let launch = load_claude_profile_launch(Some(profile), start["cwd"].as_str().unwrap(), &places).await.unwrap().expect("a profile launch");
    let files = claude_profile_launch_files(&join_path(&[&m.world.appdir, "tmp"]), thread_id);
    let mut input = claude_input(m, start, env);
    input.profile = Some(ClaudeQueryProfile { launch, files });
    let built = build_claude_query_options(input);
    let options = &built.options;
    assert_eq!(options.setting_sources, Some(vec![SettingSource::Project, SettingSource::Local]), "no user setting source");
    assert_eq!(options.strict_mcp_config, Some(true));
    assert!(options.settings.as_ref().is_some_and(Value::is_string), "settings ride a 0600 file, not argv");
    assert!(!stringify(options).contains("secret-"), "MCP secrets ride the --mcp-config file, not the options");
    let (mut settings, mcp_config) = built.profile_files.clone().map(|files| (files.settings, files.mcp_config)).unwrap_or_default();
    assert_eq!(settings["model"], "opus", "runtime settings carry over");
    // `enabledPlugins` names the Global plugin only to switch it off.
    let enabled = settings.shift_remove("enabledPlugins");
    assert_eq!(enabled, Some(json!({ "global-plugin@mkt": false })), "the installed Global plugin is switched off");
    let mut skills = vec![];
    for plugin in options.plugins.iter().flatten() {
        assert!(plugin.path.starts_with(&profile.prepared_dir));
        skills.extend(dir_names(&join_path(&[&plugin.path, "skills"])));
    }
    if let Some(Skills::List(listed)) = &options.skills {
        skills.extend(listed.iter().filter(|name| !name.contains(':') && *name != "workflow-authoring").cloned());
    }
    Effective {
        skills: sorted(skills),
        mcp: mcp_config.and_then(|config| config.get("mcpServers").map(keys_of)).unwrap_or_default(),
        text: stringify(&json!({ "settings": settings, "append": options.system_prompt, "skills": options.skills })),
    }
}

async fn effective_codex(m: &Machine, start: &Value, env: &Env, profile: &HostThreadProfile) -> Effective {
    let (dir, homes) = (profile.prepared_dir.as_str(), &m.world.homes);
    assert_eq!(env["CODEX_HOME"], dir, "CODEX_HOME is the prepared home");
    assert_eq!(start["home"]["path"], dir, "and so is the resume identity's home");
    let section = load_profile_manifest::<CodexPreparedSection>(Some(profile)).await.unwrap().expect("a section");
    let launch = codex_profile_launch(dir, &section, Some(&homes.home)).await.unwrap();
    // What `skills/list` reports in that home and cwd (Codex canonicalizes skill paths): the profile's, the project's, and the
    // `$HOME/.agents/skills` one Codex reads regardless.
    let linked = fs::realpath(&join_path(&[&homes.agents_skills_dir, "global-agents-skill"])).await.unwrap();
    let mut listed: Vec<(String, String, &str)> = dir_names(&join_path(&[dir, "skills"]))
        .into_iter()
        .map(|name| (name.clone(), join_path(&[dir, "skills", &name, "SKILL.md"]), "user"))
        .collect();
    listed.push(("global-agents-skill".into(), join_path(&[&linked, "SKILL.md"]), "user"));
    listed.push(("repo-skill".into(), join_path(&[&m.world.project, ".agents", "skills", "repo-skill", "SKILL.md"]), "repo"));
    let reported: Vec<Value> = listed.iter().map(|(name, path, scope)| json!({ "name": name, "path": path, "scope": scope })).collect();
    let entry = from_value(json!({ "cwd": start["cwd"], "skills": reported, "errors": [] })).unwrap();
    let disabled = codex_profile_skill_disables(&[entry], &launch);
    let toml = read(&[dir, "config.toml"]);
    let parsed = toml_of(&toml);
    assert_eq!(parsed["model"], "gpt-5.5", "runtime settings carry over");
    Effective {
        skills: sorted(listed.into_iter().filter(|(_, path, _)| !disabled.contains(path)).map(|(name, _, _)| name)),
        mcp: keys_of(&parsed["mcp_servers"]),
        text: [toml, read(&[dir, "AGENTS.md"])].join("\n"),
    }
}

async fn effective_grok(m: &Machine, mut env: Env, profile: &HostThreadProfile) -> Effective {
    let (dir, homes) = (profile.prepared_dir.as_str(), &m.world.homes);
    assert_eq!(env["GROK_HOME"], dir, "GROK_HOME is the prepared home");
    assert_eq!(env["GROK_AUTH_PATH"], join_path(&[&m.world.account_home(Grok).unwrap(), "auth.json"]), "the account's own login");
    env.insert("HOME".into(), homes.home.clone());
    let spawn = prepare_grok_profile_spawn(GrokProfileSpawnInput {
        profile: Some(profile.clone()),
        env,
        command: "/usr/bin/grok".into(),
        // `grok inspect --json` under the profile home: Grok discovers the Claude-installed plugin.
        inspect: Some(Rc::new(|_| Box::pin(async { Ok(vec!["global-plugin".into()]) }))),
    });
    let spawn = spawn.await.unwrap().expect("a profile spawn");
    assert!(spawn.agent_args.iter().any(|arg| arg == "--no-leader"));
    let mut parsed = toml_of(&read(&[dir, "config.toml"]));
    let ignore = strings(&parsed["skills"]["ignore"]);
    let linked_entry = join_path(&[&homes.claude_dir, "skills", "global-linked-skill"]);
    let target = fs::realpath(&linked_entry).await.unwrap();
    let both = ignore.contains(&linked_entry.as_str()) && ignore.contains(&target.as_str());
    assert!(both, "a symlinked Global skill is ignored by path AND target");
    assert_eq!(parsed["plugins"]["disabled"], json!(["global-plugin"]));
    assert_eq!(parsed["ui"]["theme"], "dark", "runtime settings carry over");
    let mcp = keys_of(&parsed["mcp_servers"]);
    let rest = parsed.as_object_mut().unwrap();
    rest.shift_remove("skills");
    rest.shift_remove("plugins");
    let spawned = json!({ "env": spawn.env, "agentArgs": spawn.agent_args });
    Effective {
        skills: dir_names(&join_path(&[dir, "skills"])),
        mcp,
        text: [stringify(rest), read(&[dir, "AGENTS.md"]), stringify(&spawned)].join("\n"),
    }
}

/// The keyed server for (project, profile version), with its own config dirs.
fn effective_open_code(start: &Value, profile: &HostThreadProfile) -> Effective {
    let pool = &start["serverPool"];
    assert!(pool.is_object(), "an OpenCode profile chat runs on a keyed server");
    assert!(pool["key"].as_str().unwrap().starts_with(&format!("profile:{}:", profile.profile_id)));
    let [config_dir, shadow] = ["OPENCODE_CONFIG_DIR", "XDG_CONFIG_HOME"].map(|name| pool["env"][name].as_str().unwrap());
    assert!(config_dir.starts_with(&profile.prepared_dir) && shadow.starts_with(&profile.prepared_dir));
    let entries = dir_names(shadow);
    let has = |name: &str| entries.iter().any(|entry| entry == name);
    assert!(has("gh") && !has("opencode"), "other tools keep ~/.config; OpenCode's own is hidden");
    let json = read(&[config_dir, "opencode.json"]);
    let parsed = rt::json::parse(&json).unwrap();
    assert_eq!(parsed["model"], "anthropic/claude", "runtime settings carry over");
    Effective {
        skills: dir_names(&join_path(&[config_dir, "skills"])),
        mcp: keys_of(&parsed["mcp"]),
        text: [json, read(&[config_dir, "AGENTS.md"]), stringify(pool)].join("\n"),
    }
}

/// What a profile of [`make_profile`] should give its chats.
struct Kit {
    skills: Vec<String>,
    mcp: &'static str,
    instructions: String,
}
fn editor_kit() -> Kit {
    Kit { skills: vec!["video-cut".into()], mcp: "ffmpeg", instructions: "EDITOR-INSTRUCTIONS".into() }
}
fn developer_kit() -> Kit {
    Kit { skills: vec!["code-review".into()], mcp: "github", instructions: "DEVELOPER-INSTRUCTIONS".into() }
}

fn assert_kit(found: &Effective, agent: SessionProfileAgentId, kit: &Kit, label: &str) {
    // The project's own skill and server stay where the agent loads them in Global too.
    let (extra_skill, extra_mcp) = match agent {
        Claude => (Some("repo-skill"), Some("repo-mcp")),
        Codex => (Some("repo-skill"), None),
        Grok | Opencode => (None, None),
    };
    let skills = kit.skills.iter().cloned().chain(extra_skill.map(str::to_owned));
    assert_eq!(found.skills, sorted(skills), "{label}: skills");
    assert_eq!(found.mcp, sorted([Some(kit.mcp), extra_mcp].into_iter().flatten().map(str::to_owned)), "{label}: MCP servers");
    assert!(found.text.contains(&kit.instructions), "{label}: instructions");
    let all = [found.skills.join("\n"), found.mcp.join("\n"), found.text.clone()].join("\n");
    for name in GLOBAL_NAMES {
        assert!(!all.contains(name), "{label}: the Global \"{name}\" leaked");
    }
}

/// `summary.profileId ?? null`.
fn profile_of(summary: &SessionSummary) -> Option<&str> {
    summary.profile_id.as_ref()?.as_deref()
}

async fn two_concurrent_chats_get_distinct_kits_beside_an_unchanged_global_one(agent: SessionProfileAgentId) {
    let m = Machine::boot().await;
    let editor = make_profile(&m.daemon, "Editor", "video-cut", "ffmpeg").await;
    let developer = make_profile(&m.daemon, "Developer", "code-review", "github").await;
    let (a, b, global) =
        join!(create_chat(&m, agent, Some(&editor)), create_chat(&m, agent, Some(&developer)), create_chat(&m, agent, None));
    assert_eq!(profile_of(&a), Some(editor.as_str()));
    assert_eq!(profile_of(&b), Some(developer.as_str()));
    assert_eq!(profile_of(&global), None);
    join!(turn(&m, &a.id), turn(&m, &b.id), turn(&m, &global.id));

    let (ea, eb) = join!(effective(&m, agent, &a.id), effective(&m, agent, &b.id));
    assert_kit(&ea, agent, &editor_kit(), &format!("{} Editor", agent.as_str()));
    assert_kit(&eb, agent, &developer_kit(), &format!("{} Developer", agent.as_str()));
    let (of_a, of_b) = (m.last_start(&a.id), m.last_start(&b.id));
    assert_ne!(of_a["profile"]["preparedDir"], of_b["profile"]["preparedDir"]);
    if agent == Opencode {
        assert_ne!(of_a["serverPool"]["key"], of_b["serverPool"]["key"]);
    }

    // Global: no profile anywhere, the account's own launch, as before profiles existed.
    let g = m.last_start(&global.id);
    assert_eq!(g.get("profile"), None);
    let config = m.launch_config(&global.id);
    assert_eq!(config.profile, None);
    if agent == Opencode {
        assert_eq!(g.get("serverPool"), None, "the project's global server");
    } else {
        let home = m.world.account_home(agent).unwrap();
        assert_eq!(g["home"]["path"], home);
        assert_eq!(config.launch_env, Some(Env::from([(home_var(agent).to_owned(), home)])));
    }
    let env = config.launch_env.unwrap_or_default();
    if agent == Claude {
        let options = build_claude_query_options(claude_input(&m, &g, env)).options;
        assert_eq!(options.setting_sources, Some(vec![SettingSource::User, SettingSource::Project, SettingSource::Local]));
        assert_eq!(options.strict_mcp_config, None);
        assert_eq!(options.skills, None);
    } else if agent == Grok {
        let spawn = prepare_grok_profile_spawn(GrokProfileSpawnInput { profile: None, env, command: "/usr/bin/grok".into(), inspect: None });
        assert!(spawn.await.unwrap().is_none());
    }
    m.stop().await;
}

/// Agent Profiles end to end (daemon → host → adapter launch inputs) > claude: two concurrent chats on one account with different profiles get
/// distinct kits and no Global item; a Global chat beside them is unchanged
#[rt::test]
async fn claude_two_concurrent_chats_on_one_account_with_different_profiles_get_distinct_kits_and_no_global_item() {
    two_concurrent_chats_get_distinct_kits_beside_an_unchanged_global_one(Claude).await;
}
/// Agent Profiles end to end (daemon → host → adapter launch inputs) > codex: two concurrent chats on one account with different profiles get
/// distinct kits and no Global item; a Global chat beside them is unchanged
#[rt::test]
async fn codex_two_concurrent_chats_on_one_account_with_different_profiles_get_distinct_kits_and_no_global_item() {
    two_concurrent_chats_get_distinct_kits_beside_an_unchanged_global_one(Codex).await;
}
/// Agent Profiles end to end (daemon → host → adapter launch inputs) > grok: two concurrent chats on one account with different profiles get
/// distinct kits and no Global item; a Global chat beside them is unchanged
#[rt::test]
async fn grok_two_concurrent_chats_on_one_account_with_different_profiles_get_distinct_kits_and_no_global_item() {
    two_concurrent_chats_get_distinct_kits_beside_an_unchanged_global_one(Grok).await;
}
/// Agent Profiles end to end (daemon → host → adapter launch inputs) > opencode: two concurrent chats on one account with different profiles get
/// distinct kits and no Global item; a Global chat beside them is unchanged
#[rt::test]
async fn opencode_two_concurrent_chats_on_one_account_with_different_profiles_get_distinct_kits_and_no_global_item() {
    two_concurrent_chats_get_distinct_kits_beside_an_unchanged_global_one(Opencode).await;
}

/// Agent Profiles end to end (daemon → host → adapter launch inputs) > a daemon and host restart keeps the chat's profile, and its next start picks
/// up the edited profile's new version
#[rt::test]
async fn a_daemon_and_host_restart_keeps_the_chats_profile_and_its_next_start_picks_up_the_edited_profiles_new_version() {
    let mut m = Machine::boot().await;
    for agent in [Codex, Grok] {
        let name = agent.as_str();
        let editor = make_profile(&m.daemon, &format!("Editor {name}"), "video-cut", "ffmpeg").await;
        let chat = create_chat(&m, agent, Some(&editor)).await;
        turn(&m, &chat.id).await;
        complete_turn(&m, &chat.id).await;
        let before = m.last_start(&chat.id);
        let cursor = m.resume_cursor(&chat.id);

        // Edited while the chat runs: the running session keeps its version until its next start.
        add_skill(&m.daemon, &editor, &format!("subtitles-{name}")).await;
        m.daemon.all_ready(&editor).await;
        m.restart().await;
        assert_eq!(profile_of(&m.tab(&chat.id)), Some(editor.as_str()), "the tab record survived the daemon restart");

        turn(&m, &chat.id).await;
        let after = m.last_start(&chat.id);
        assert_eq!(after["profile"]["profileId"], editor, "same profile after the restart");
        assert_ne!(after["profile"]["revision"], before["profile"]["revision"]);
        assert_ne!(after["profile"]["preparedDir"], before["profile"]["preparedDir"], "a new immutable version");
        assert_eq!(after["resumeCursor"], cursor, "the conversation resumes");
        let kit = Kit {
            skills: vec!["video-cut".into(), format!("subtitles-{name}")],
            instructions: format!("EDITOR {}-INSTRUCTIONS", name.to_uppercase()),
            ..editor_kit()
        };
        assert_kit(&effective(&m, agent, &chat.id).await, agent, &kit, &format!("{name} after restart"));
        assert_eq!(m.head(&chat.id).profile_id, Some(editor));
        complete_turn(&m, &chat.id).await;
    }
    m.stop().await;
}

/// Agent Profiles end to end (daemon → host → adapter launch inputs) > a profile switch mid-chat relaunches with the new kit on the same
/// conversation; a switch to Global drops it
#[rt::test]
async fn a_profile_switch_mid_chat_relaunches_with_the_new_kit_on_the_same_conversation_a_switch_to_global_drops_it() {
    let m = Machine::boot().await;
    let editor = make_profile(&m.daemon, "Editor", "video-cut", "ffmpeg").await;
    let developer = make_profile(&m.daemon, "Developer", "code-review", "github").await;
    for agent in [Claude, Opencode] {
        let name = agent.as_str();
        let chat = create_chat(&m, agent, Some(&editor)).await;
        turn(&m, &chat.id).await;
        complete_turn(&m, &chat.id).await;
        assert_kit(&effective(&m, agent, &chat.id).await, agent, &editor_kit(), &format!("{name} before the switch"));
        let cursor = m.resume_cursor(&chat.id);

        switch_profile(&m, &chat.id, &format!("switch-{name}"), json!(developer)).await;
        assert_eq!(profile_of(&m.tab(&chat.id)), Some(developer.as_str()));
        turn(&m, &chat.id).await;
        assert_kit(&effective(&m, agent, &chat.id).await, agent, &developer_kit(), &format!("{name} after the switch"));
        assert_eq!(m.last_start(&chat.id)["resumeCursor"], cursor, "the same conversation, resumed");
        complete_turn(&m, &chat.id).await;

        switch_profile(&m, &chat.id, &format!("global-{name}"), Value::Null).await;
        turn(&m, &chat.id).await;
        assert_eq!(m.last_start(&chat.id).get("profile"), None, "Global again");
        assert_eq!(m.launch_config(&chat.id).profile, None);
        complete_turn(&m, &chat.id).await;
    }
    m.stop().await;
}

/// Agent Profiles end to end (daemon → host → adapter launch inputs) > a deleted profile: an interactive chat falls back to Global with a notice
/// naming it; an unattended one fails to start
#[rt::test]
async fn a_deleted_profile_an_interactive_chat_falls_back_to_global_with_a_notice_naming_it_an_unattended_one_fails_to_start() {
    let mut m = Machine::boot().await;
    let editor = make_profile(&m.daemon, "Editor", "video-cut", "ffmpeg").await;
    let interactive = create_chat(&m, Grok, Some(&editor)).await;
    let unattended = try_create_chat(&m, Grok, Some(&editor), true).await.unwrap();
    join!(turn(&m, &interactive.id), turn(&m, &unattended.id));
    join!(complete_turn(&m, &interactive.id), complete_turn(&m, &unattended.id));

    let revision = m.daemon.profiles.get(&editor).await.unwrap().revision.clone();
    m.daemon.profiles.remove(&editor, &revision, Default::default()).await.unwrap();
    m.daemon.lifecycle.gc().await;
    // Their next agent start (here: the host restarting, as after a crash or an upgrade).
    m.restart_host().await;
    join!(turn(&m, &interactive.id), turn(&m, &unattended.id));

    assert_eq!(m.last_start(&interactive.id).get("profile"), None, "the interactive chat runs Global");
    let env = Env::from([("GROK_HOME".to_owned(), m.world.account_home(Grok).unwrap())]);
    assert_eq!(m.launch_config(&interactive.id).launch_env, Some(env));
    assert_eq!(m.tab(&interactive.id).profile_id, Some(None), "the tab mirrors Global");
    let rows = activities(&log(&m.host.test, &interactive.id));
    let announced = |row: &&Rc<ThreadActivityItem>| row.activity_kind == "runtime.warning" && to_value(&row.payload)["reason"] == "profile-deleted";
    let notice = rows.iter().find(announced).expect("a deleted-profile fallback is announced");
    assert_eq!(to_value(&notice.payload), json!({ "profileId": null, "previousProfileId": editor, "reason": "profile-deleted" }));
    assert!(notice.summary.contains("Editor"));
    assert!(notice.summary.contains("Global"));

    assert_eq!(m.starts(&unattended.id), Vec::<Value>::new(), "the unattended chat never starts Global");
    let refusal = m.head(&unattended.id).session.last_error.unwrap_or_default();
    assert!(refusal.contains("unattended chat never falls back to Global"), "{refusal}");
    assert_eq!(profile_of(&m.tab(&unattended.id)), Some(editor.as_str()));
    m.stop().await;
}

/// Agent Profiles end to end (daemon → host → adapter launch inputs) > a failed preparation fails the launch with its reason, never Global: at
/// create, and at a later start
#[rt::test]
async fn a_failed_preparation_fails_the_launch_with_its_reason_never_global_at_create_and_at_a_later_start() {
    let mut m = Machine::boot().await;
    let editor = make_profile(&m.daemon, "Editor", "video-cut", "ffmpeg").await;
    let chat = create_chat(&m, Codex, Some(&editor)).await;
    turn(&m, &chat.id).await;
    complete_turn(&m, &chat.id).await;
    // Codex disappears; the profile is edited, so its Codex home must be prepared again.
    m.world.codex_bin.take();
    add_skill(&m.daemon, &editor, "subtitles").await;
    m.daemon.lifecycle.gc().await;

    let refused = try_create_chat(&m, Codex, Some(&editor), false).await.unwrap_err();
    assert_eq!(refused.code(), Some("PROFILE_NOT_READY"), "{refused:?}");
    assert!(refused.message().contains("Codex is not installed"), "{refused:?}");
    let records = m.daemon.chat.chat.records();
    assert_eq!(records.iter().filter(|record| record.ref_id == "codex").count(), 1, "no tab for the refused create");

    m.restart().await;
    turn(&m, &chat.id).await;
    assert_eq!(m.starts(&chat.id), Vec::<Value>::new(), "the running chat's next start is refused, not run Global");
    let refusal = m.head(&chat.id).session.last_error.unwrap_or_default();
    assert!(refusal.contains("Codex is not installed"), "{refusal}");
    assert_eq!(m.launch_config(&chat.id).profile.map(|profile| profile.profile_id), Some(editor), "launch.json keeps the profile");
    m.stop().await;
}
