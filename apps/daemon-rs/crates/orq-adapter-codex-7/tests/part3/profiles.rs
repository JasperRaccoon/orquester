//! What the files over the agent profiles share: a home, an adapter's context, and the service behind its routes and the in-process API.
use crate::support::*;
use fastify::Fastify;
use indexmap::IndexMap;
use mcp_sdk::types::CallToolResult;
use orq_agent_profile_1::agent_profile::convert::{ProfileConverterOptions, create_profile_converter};
use orq_agent_profile_2::agent_profile::daemon_mcp::{DaemonMcpAccountHome, DaemonMcpIdentity, DaemonMcpSources, list_project_dirs};
use orq_agent_profile_2::agent_profile::routes::{AgentProfileRouteDeps, register_agent_profile_routes};
use orq_agent_profile_2::agent_profile::service::{AgentInstallInfo, AgentProfileService, AgentProfileServiceOptions};
use orq_agent_profile_infra_1::agent_profile::adapters::types::{AgentHomes, ProfileAdapter, ProfileAdapterContext, ProfileLogger};
use orq_agent_profile_infra_2::agent_profile::infra::{ProfileBackups, ProfileBackupsOptions, ProfileStash, ProfileStashOptions};
use orq_api_5::api_pkg::AgentProfileAgentId;
use orq_config_3::config_pkg::{agent_profile_backups_dir, agent_profile_imports_dir, agent_profile_stash_dir};
use orq_mcp_6::mcp::daemon_api::{DaemonApi, InjectDaemonApi, InjectDaemonApiOptions, LivePath};
use orq_mcp_7::mcp::executor::{CallEnv, ExecutorDeps, ToolCall, execute_tool_call};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::{ApprovalPort, ThreadCaller, ToolCaller};
use orq_root_3::broadcaster::Broadcaster;
use rt::abort::AbortSignal;
use rt::console::silent;
use rt::date::Date;

pub struct Quiet;
impl ProfileLogger for Quiet {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// The agents' homes under that home directory.
pub fn homes(home: &str) -> AgentHomes {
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
/// An adapter's context with no account homes.
pub fn context(homes: &AgentHomes, appdir: &str, bin: &str) -> ProfileAdapterContext {
    ProfileAdapterContext {
        homes: homes.clone(),
        appdir: appdir.to_owned(),
        bin: Some(bin.to_owned()),
        account_homes: Rc::new(|| Box::pin(async { Ok(Vec::new()) })),
        logger: Rc::new(Quiet),
        now: Rc::new(Date::now),
    }
}
pub fn backups(appdir: &str) -> Rc<ProfileBackups> {
    Rc::new(ProfileBackups::new(ProfileBackupsOptions { dir: agent_profile_backups_dir(appdir), now: None }))
}
pub fn stash(appdir: &str) -> Rc<ProfileStash> {
    Rc::new(ProfileStash::new(ProfileStashOptions { dir: agent_profile_stash_dir(appdir), now: None, logger: None }))
}

/// The options of a service with that one adapter.
pub fn service_options(agent: AgentProfileAgentId, adapter: Rc<dyn ProfileAdapter>, appdir: &str) -> AgentProfileServiceOptions {
    AgentProfileServiceOptions {
        logger: Some(silent()),
        ..AgentProfileServiceOptions::new(
            IndexMap::from([(agent, adapter)]),
            Rc::new(move |asked| AgentInstallInfo { installed: asked == agent, version: None }),
            create_profile_converter(ProfileConverterOptions { temp_root: agent_profile_imports_dir(appdir) }),
        )
    }
}

/// The service behind its routes, and the API a chat's tools reach it through. `also` registers more routes.
pub async fn serve(service: &Rc<AgentProfileService>, appdir: &str, root: &str, also: impl FnOnce(&Fastify)) -> (Fastify, Rc<InjectDaemonApi>) {
    let app = Fastify::new(Default::default());
    register_agent_profile_routes(&app, AgentProfileRouteDeps::new(service.clone(), agent_profile_imports_dir(appdir)));
    also(&app);
    app.ready().await.unwrap();
    let path = || LivePath::Fixed(root.to_owned());
    let api = InjectDaemonApi::new(InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), path(), path()));
    (app, api)
}

/// A full-access chat of that agent at `root`, with no project of its own.
pub fn chat_at(root: &str, title: &str, agent: &str) -> ThreadCaller {
    ThreadCaller { cwd: root.to_owned(), agent_id: rt::json::from_value(json!(agent)).unwrap(), call_id: "c1".into(), ..thread_caller("t1", title, "full-access") }
}

/// `edit_agent_profile` called by that chat, its cards on `port`.
pub async fn edit_profile(port: &Rc<FakeApprovalPort>, caller: &ThreadCaller, api: &Rc<InjectDaemonApi>, args: Value) -> CallToolResult {
    let approvals: Rc<dyn ApprovalPort> = port.clone();
    let api: Rc<dyn DaemonApi> = api.clone();
    let env = CallEnv { caller: ToolCaller::Thread(caller.clone()), api, signal: AbortSignal::never(), principal: None };
    execute_tool_call(&ExecutorDeps { approvals: Some(Some(approvals)), ..Default::default() }, ToolCall::new("edit_agent_profile", args), env).await
}
/// The sections of that port's card, as JSON.
pub fn sections(port: &FakeApprovalPort, card: usize) -> Vec<Value> {
    port.cards.borrow()[card].sections.iter().map(|section| rt::json::to_value(section)).collect()
}

/// The daemon as the daemon-pointing detector asks about it: a bearer, when it has one, and a port.
pub struct Identity {
    pub bearer: Option<&'static str>,
    pub port: i64,
}
impl DaemonMcpIdentity for Identity {
    fn verify_bearer(&self, token: &str) -> bool {
        self.bearer == Some(token)
    }
    fn http_port(&self) -> Option<i64> {
        Some(self.port)
    }
    fn public_origins(&self) -> Vec<String> {
        Vec::new()
    }
    fn env(&self, _name: &str) -> Option<String> {
        None
    }
}
/// What the detector reads: those homes, the managed homes of each agent, and the projects under `workspaces`.
pub fn sources<'a>(
    homes: &AgentHomes,
    managed: impl IntoIterator<Item = (AgentProfileAgentId, Vec<(&'a str, &'a str)>)>,
    workspaces: &str,
) -> DaemonMcpSources {
    let managed = managed.into_iter().map(|(agent, homes)| {
        let homes = homes.into_iter().map(|(id, home)| DaemonMcpAccountHome { id: id.to_owned(), home: home.to_owned() });
        (agent, homes.collect())
    });
    let managed: Vec<(AgentProfileAgentId, Vec<DaemonMcpAccountHome>)> = managed.collect();
    let (dir, root) = (workspaces.to_owned(), workspaces.to_owned());
    DaemonMcpSources {
        homes: homes.clone(),
        account_homes: Rc::new(move |agent| {
            let homes = managed.iter().filter(|(of, _)| *of == agent).flat_map(|(_, homes)| homes.clone()).collect();
            Box::pin(async move { Ok(homes) })
        }),
        projects: Rc::new(move || {
            let dir = dir.clone();
            Box::pin(async move { Ok(list_project_dirs(&dir).await) })
        }),
        workspaces_root: Rc::new(move || root.clone()),
        logger: Some(silent()),
    }
}
