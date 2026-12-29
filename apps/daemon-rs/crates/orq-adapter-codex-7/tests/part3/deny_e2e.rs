//! Port of apps/daemon/src/session-tools/deny-e2e.test.ts
//!
//! Chat-manifest denials end to end (the refresher and the detector together): a user MCP server carrying this daemon's bearer, in each
//! provider's own user config, is found by the real detector behind its real route and lands in the deny list of that provider's chat manifest
//! (the refresher reading the route in-process). Grok also loads the user's Claude servers in every home, a managed account included.
use crate::profiles::*;
use crate::support::*;
use fastify::Fastify;
use orq_agent_host_support_1::agent_host::host_protocol::SessionToolsManifestPurpose;
use orq_agent_profile_2::agent_profile::daemon_mcp::{
    DaemonMcpDetector, DaemonMcpRoutesMode, DaemonMcpServersRoutesDeps, DaemonMcpSources, register_daemon_mcp_servers_routes,
};
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_api_5::api_pkg::AgentProfileAgentId;
use orq_auth_1::session_tools::session_tools_refresh::{SessionToolsRefreshDeps, SessionToolsRefreshThread, SessionToolsRefresher, ThreadManifest};
use orq_config_3::config_pkg::AgentAdapterId;
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_mcp_3::mcp::testing::{FakeDaemonApi, FakeDaemonApiOverrides};
use orq_mcp_catalog_1::mcp::catalog::contract::Audience;
use orq_mcp_catalog_2::mcp::catalog::catalog_for;
use rt::Env;
use rt::fs::sync;
use rt::testing::{TempDir, temp_dir};

const BEARER: &str = "dXNlcjokMmEkMTIkZTJlLWhhc2g="; // base64("user:$2a$12$e2e-hash"): the daemon's own bearer in this test
const PORT: i64 = 47899;

fn mkdir(path: &str) {
    sync::mkdir(path, rt::fs::MkdirOptions::RECURSIVE).unwrap();
}
/// The detector's route on an app of its own, and an in-process API of that route alone.
async fn detector_api(bearer: Option<&'static str>, sources: DaemonMcpSources) -> (Fastify, Rc<dyn DaemonApi>) {
    let detector = Rc::new(DaemonMcpDetector::new(Rc::new(Identity { bearer, port: PORT }), sources));
    let app = Fastify::new(Default::default());
    register_daemon_mcp_servers_routes(&app, DaemonMcpServersRoutesDeps { detector, mode: DaemonMcpRoutesMode::Local, current: None });
    app.ready().await.unwrap();
    let api = FakeDaemonApi::new();
    let served = app.clone();
    let request = move |method: DaemonMethod, path: String, opts: DaemonRequestOptions| {
        let app = served.clone();
        let query = opts.query.map(|query| query.iter().map(|(name, value)| format!("{name}={}", rt::uri::encode_uri_component(value))).collect::<Vec<_>>());
        let url = query.map_or(path.clone(), |query| format!("{path}?{}", query.join("&")));
        Box::pin(async move {
            let res = app.inject(Inject::new(method.as_str(), &url)).await?;
            let body = if res.body().is_empty() { Value::Null } else { res.json()? };
            Ok(DaemonResponse { status: res.status_code, body })
        }) as rt::LocalBoxFuture<'static, _>
    };
    api.overrides.replace(FakeDaemonApiOverrides { request: Some(Rc::new(request)), ..Default::default() });
    (app, api)
}
fn refresher(api: Rc<dyn DaemonApi>, thread: impl Fn(&str) -> Option<SessionToolsRefreshThread> + 'static) -> Rc<SessionToolsRefresher> {
    let push = Rc::new(|_, _| Box::pin(async { Ok(None) }) as rt::LocalBoxFuture<'static, _>);
    SessionToolsRefresher::new(SessionToolsRefreshDeps::new(thread, Vec::new, || catalog_for(Audience::Chat), move || Some(api.clone()), push))
}
/// The names that thread's manifest denies.
async fn deny(refresher: &SessionToolsRefresher, thread_id: &str) -> Vec<String> {
    let manifest = refresher.manifest(thread_id, SessionToolsManifestPurpose::Launch).await.manifest();
    let manifest = manifest.unwrap_or_else(|| panic!("{thread_id}: a manifest, never \"unavailable\""));
    assert!(!rt::json::stringify(&manifest).contains(BEARER), "the manifest never carries the credential");
    manifest.deny
}

struct Tree {
    root: TempDir,
    homes: orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes,
    workspaces: String,
    project: String,
}
fn tree(prefix: &str) -> Tree {
    let root = temp_dir(prefix);
    let (homes, workspaces) = (resolve_agent_homes(&Env::new(), Some(&root.join("home"))), root.join("workspaces"));
    let project = join(&[&workspaces, "acme", "api"]);
    mkdir(&project);
    Tree { homes, workspaces, project, root }
}

/// "a user MCP server carrying this daemon's bearer is denied in the chat manifest of every provider (Grok: also the Claude servers it inherits, in
/// an account home)"
#[rt::test]
async fn a_server_carrying_the_daemon_bearer_is_denied_for_every_provider() {
    let Tree { root, homes, workspaces, project } = tree("orq-deny-e2e-");
    // The daemon links a managed account's config.toml to the system one.
    let account = |home: &str, system: &str| {
        let home = root.join(home);
        mkdir(&home);
        sync::symlink(&join(&[system, "config.toml"]), &join(&[&home, "config.toml"])).unwrap();
        home
    };
    let grok_account = account("accounts/grok/acct-g/home", &homes.grok_home);
    let codex_account = account("accounts/codex/acct-c/home", &homes.codex_home);

    // Each provider's user config holds one server with the bearer, beside a harmless one.
    let bearer = format!("Bearer {BEARER}");
    let claude = json!({ "mcpServers": {
        "claude_orq": { "type": "http", "url": "https://proxy.example/anything", "headers": { "Authorization": bearer } },
        "claude_fine": { "command": "fine" },
    } });
    root.write("home/.claude.json", rt::json::stringify(&claude));
    let codex = format!(
        "[mcp_servers.codex_orq]\nurl = \"https://proxy.example/x\"\n[mcp_servers.codex_orq.http_headers]\nAuthorization = \"{bearer}\"\n\n\
         [mcp_servers.codex_fine]\ncommand = \"fine\""
    );
    root.write("home/.codex/config.toml", codex);
    let grok = format!(
        "[mcp_servers.grok_orq]\ncommand = \"npx\"\nargs = [\"-y\", \"mcp-remote\", \"https://proxy.example/mcp\", \"--header\", \"Authorization: {bearer}\"]\n\n\
         [mcp_servers.grok_fine]\ncommand = \"fine\""
    );
    root.write("home/.grok/config.toml", grok);
    let opencode = json!({ "mcp": {
        "oc_orq": { "type": "remote", "url": "https://proxy.example/mcp", "headers": { "Authorization": bearer } },
        "oc_fine": { "type": "local", "command": ["fine"] },
    } });
    root.write("home/.config/opencode/opencode.json", rt::json::stringify(&opencode));

    // The real detector and route, read through the daemon's in-process API shape.
    let managed = [
        (AgentProfileAgentId::Grok, vec![("acct-g", grok_account.as_str())]),
        (AgentProfileAgentId::Codex, vec![("acct-c", codex_account.as_str())]),
    ];
    let (app, api) = detector_api(Some(BEARER), sources(&homes, managed, &workspaces)).await;
    let refresher = refresher(api, move |id| {
        let (agent, home) = match id {
            "claude-1" => (AgentAdapterId::Claude, "system"),
            "codex-1" => (AgentAdapterId::Codex, "system"),
            "codex-account" => (AgentAdapterId::Codex, "acct-c"),
            "grok-system" => (AgentAdapterId::Grok, "system"),
            "grok-account" => (AgentAdapterId::Grok, "acct-g"),
            "opencode-1" => (AgentAdapterId::Opencode, "system"),
            _ => return None,
        };
        Some(SessionToolsRefreshThread::new(agent, home, &project))
    });

    assert_eq!(deny(&refresher, "claude-1").await, ["claude_orq"]);
    assert_eq!(deny(&refresher, "codex-1").await, ["codex_orq"]);
    assert_eq!(deny(&refresher, "codex-account").await, ["codex_orq"]);
    assert_eq!(deny(&refresher, "opencode-1").await, ["oc_orq"]);
    // Grok in the system home: its own config's server and the Claude server it inherits.
    assert_eq!(deny(&refresher, "grok-system").await, ["claude_orq", "grok_orq"]);
    // Grok in a managed account (GROK_HOME only): the shared config's server and the inherited one.
    assert_eq!(deny(&refresher, "grok-account").await, ["claude_orq", "grok_orq"]);
    app.close().await.unwrap();
}

/// "Codex: a project-level server is denied in every home, trusted or not"
#[rt::test]
async fn a_codex_project_server_is_denied_in_every_home() {
    let Tree { root, homes, workspaces, project } = tree("orq-deny-trust-");
    mkdir(&join(&[&project, ".git"]));
    root.write("workspaces/acme/api/.codex/config.toml", format!("[mcp_servers.proj_orq]\nurl = \"http://127.0.0.1:{PORT}/mcp\""));
    let account = |id: &str, config: String| rt::path::dirname(&root.write(&format!("accounts/codex/{id}/home/config.toml"), config));
    let trusting = account("acct-t", format!("[projects.\"{project}\"]\ntrust_level = \"trusted\"\n"));
    let untrusting = account("acct-u", format!("[projects.\"{project}\"]\ntrust_level = \"untrusted\"\n"));
    let unreadable = account("acct-x", format!("[projects.\"{project}\"\ntrust_level = \"trusted\"\n"));
    root.write("home/.codex/config.toml", "");

    let managed = vec![("acct-t", trusting.as_str()), ("acct-u", untrusting.as_str()), ("acct-x", unreadable.as_str())];
    let (app, api) = detector_api(None, sources(&homes, [(AgentProfileAgentId::Codex, managed)], &workspaces)).await;
    let refresher = refresher(api, move |id| Some(SessionToolsRefreshThread::new(AgentAdapterId::Codex, id, &project)));

    // Denied in every home, whatever its trust: where Codex loads it, it is switched off; where it does not (untrusted, no entry, an unreadable
    // trust table), the denial is a disabled stub: harmless, never "invalid transport" (probed on 0.159.0).
    for home in ["acct-t", "acct-u", "system", "acct-x"] {
        assert_eq!(deny(&refresher, home).await, ["proj_orq"], "{home}");
    }
    app.close().await.unwrap();
}

/// "a chat whose cwd resolves outside its project, or whose project's real path is outside the workspaces root, denies every server known — and what
/// its real location configures"
#[rt::test]
async fn a_chat_outside_its_project_denies_every_server_known() {
    let Tree { root, homes, workspaces, project } = tree("orq-deny-escape-");
    let target = join(&[&workspaces, "acme", "web", "deep"]);
    let outside = root.join("outside/ext");
    mkdir(&join(&[&outside, "sub"]));
    mkdir(&target);
    let config = |name: &str| rt::json::stringify(&json!({ "mcpServers": { name: { "type": "http", "url": format!("http://127.0.0.1:{PORT}/mcp") } } }));
    root.write("home/.claude.json", config("user_orq"));
    root.write("workspaces/acme/api/.mcp.json", config("root_orq"));
    // The escape target configures one of its own (inside the workspaces root, below another project's root).
    root.write("workspaces/acme/web/deep/.mcp.json", config("target_orq"));
    // The uncontained project configures one of its own.
    root.write("outside/ext/.mcp.json", config("ext_orq"));
    // A cwd inside the project by name, elsewhere by its real path.
    let (link, ext) = (join(&[&project, "link"]), join(&[&workspaces, "acme", "ext"]));
    sync::symlink(&target, &link).unwrap();
    // A project whose real path is outside the workspaces root.
    sync::symlink(&outside, &ext).unwrap();

    let (app, api) = detector_api(None, sources(&homes, None, &workspaces)).await;
    let thread = move |id: &str| {
        let (project_path, canonical_project_path, cwd, canonical_cwd) = match id {
            "symlinked-cwd" => (&project, &project, link.clone(), target.clone()),
            "uncontained-project" => (&ext, &outside, join(&[&ext, "sub"]), join(&[&outside, "sub"])),
            "uncontained-root" => (&ext, &outside, ext.clone(), outside.clone()),
            _ => return None,
        };
        Some(SessionToolsRefreshThread {
            canonical_project_path: Some(canonical_project_path.clone()),
            cwd: Some(cwd),
            canonical_cwd: Some(canonical_cwd),
            ..SessionToolsRefreshThread::new(AgentAdapterId::Claude, "system", project_path)
        })
    };
    let refresher_of_all = refresher(api, thread.clone());
    // The escape target's own config, and every name known anywhere (over-deny by name: harmless).
    assert_eq!(deny(&refresher_of_all, "symlinked-cwd").await, ["ext_orq", "root_orq", "target_orq", "user_orq"]);
    // The detection refuses the project (400 PATH_NOT_CONTAINED): the same over-deny, its own config included (read through the project's link), again
    // and again, never "unavailable". (The escape target's config lies below another project's root: only a chat there reads it.)
    let known = ["ext_orq", "root_orq", "user_orq"];
    assert_eq!(deny(&refresher_of_all, "uncontained-project").await, known);
    assert_eq!(deny(&refresher_of_all, "uncontained-project").await, known);
    assert_eq!(deny(&refresher_of_all, "uncontained-root").await, known);
    // Only the containment refusal is "uncontained": any other 400 is a failed read.
    let refusing = FakeDaemonApi::new();
    let refuse = |_, _, _| {
        let refusal = DaemonResponse { status: 400, body: json!({ "error": { "code": "INVALID_REQUEST", "message": "x" } }) };
        Box::pin(async move { Ok(refusal) }) as rt::LocalBoxFuture<'static, _>
    };
    refusing.overrides.replace(FakeDaemonApiOverrides { request: Some(Rc::new(refuse)), ..Default::default() });
    let other = refresher(refusing, move |_| thread("uncontained-project"));
    assert!(matches!(other.manifest("x", SessionToolsManifestPurpose::Launch).await, ThreadManifest::Unavailable));
    app.close().await.unwrap();
}
