//! Port of apps/daemon/src/agent-profile/adapters/codex/index.test.ts: its one case that drives the profile service, its routes and an MCP call.
//! Every other case is ported beside the adapter, in `orq-agent-profile-adapters-3/src/agent_profile/adapters/codex/mod_test.rs`.
use crate::profiles::*;
use crate::support::*;
use indexmap::IndexMap;
use orq_agent_profile_2::agent_profile::daemon_mcp::{
    DaemonMcpDetector, DaemonMcpRoutesMode, DaemonMcpServersRoutesDeps, DaemonMcpSources, register_daemon_mcp_servers_routes,
};
use orq_agent_profile_2::agent_profile::service::AgentProfileService;
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::codex_config_client::{CodexAppServerClient, CodexAppServerClientOptions};
use orq_agent_profile_adapters_3::agent_profile::adapters::codex::{CodexProfileAdapter, CodexProfileAdapterDeps};
use orq_agent_profile_infra_1::agent_profile::adapters::types::ProfileAdapter;
use orq_agent_profile_infra_1::agent_profile::homes::resolve_agent_homes;
use orq_api_5::api_pkg::{AgentProfileAgentId, ProfileConflictPolicy};
use orq_mcp_catalog_1::mcp::catalog::approval_double::FakeApprovalPort;
use orq_mcp_catalog_1::mcp::catalog::contract::ApprovalOutcome;
use rt::Env;
use rt::fs::{self, RmOptions};
use rt::testing::{fixture_path, temp_dir};

const CODEX: AgentProfileAgentId = AgentProfileAgentId::Codex;
/// The app-server client's deadlines never fire here (TS mocks `setTimeout` and never ticks it): its app-server is a Node script whose start on a
/// loaded host can outlast any of them.
const NEVER_MS: i64 = 24 * 3_600_000;

/// "enabling an installed plugin reads its VERSION directory: provides, the pointing check, and a missing cache still cards"
#[rt::test]
async fn enabling_an_installed_plugin_reads_its_version_directory() {
    let root = temp_dir("codex-profile-");
    let (home, appdir, mkt, log) = (root.join("home"), root.join("appdir"), root.join("mkt"), root.join("requests.ndjson"));
    let homes = resolve_agent_homes(&Env::new(), Some(&home));
    // Marketplace with plugins that ship a skill.
    let source = |name: &str| json!({ "name": name, "source": { "source": "local", "path": format!("./plugins/{name}") } });
    let manifest = json!({ "name": "test-mkt", "interface": { "displayName": "Test marketplace" }, "plugins": [source("hello"), source("other")] });
    root.write("mkt/.agents/plugins/marketplace.json", rt::json::stringify(&manifest));
    for plugin in ["hello", "other"] {
        let manifest = json!({
            "name": plugin, "version": "1.2.3", "description": format!("The {plugin} plugin."),
            "interface": { "shortDescription": format!("Says {plugin}") },
        });
        root.write(&format!("mkt/plugins/{plugin}/.codex-plugin/plugin.json"), rt::json::stringify(&manifest));
        let skill = format!("---\nname: {plugin}-skill\ndescription: From {plugin}.\n---\nBody.\n");
        root.write(&format!("mkt/plugins/{plugin}/skills/{plugin}-skill/SKILL.md"), skill);
    }
    root.write("home/.codex/config.toml", format!("model = \"gpt-5.5\"\n\n[marketplaces.test-mkt]\nsource_type = \"local\"\nsource = \"{mkt}\"\n"));
    let adapter = CodexProfileAdapter::new(
        context(&homes, &appdir, "/usr/local/bin/codex"),
        CodexProfileAdapterDeps {
            config_client: Some(Rc::new(move |options| {
                CodexAppServerClient::new(CodexAppServerClientOptions {
                    bin: rt::process::node_path(),
                    codex_home: options.codex_home,
                    home: options.home,
                    args: Some(vec![fixture_path("agent-profile/adapters/codex/testing/fake-app-server.mjs"), "app-server".to_owned()]),
                    idle_ms: Some(NEVER_MS),
                    call_timeout_ms: Some(NEVER_MS),
                    kill_grace_ms: Some(NEVER_MS),
                    extra_env: Some(IndexMap::from([("FAKE_CODEX_LOG".to_owned(), log.clone())])),
                })
            })),
            ..CodexProfileAdapterDeps::new(backups(&appdir))
        },
    );

    // The plugin ships an MCP server that points at this daemon's /mcp.
    let servers = json!({ "mcpServers": { "orq": { "type": "http", "url": "http://127.0.0.1:47831/mcp" } } });
    root.write("mkt/plugins/other/.mcp.json", rt::json::stringify(&servers));
    let install = rt::json::from_value(json!({ "kind": "plugin", "plugin": { "plugin": "other", "marketplace": "test-mkt" } })).unwrap();
    adapter.create(install, ProfileConflictPolicy::Fail).await.unwrap();
    let id = "plugin:other@test-mkt";
    let other = adapter.snapshot().await.unwrap().items.into_iter().find(|item| item.id == id).expect("the plugin is listed");
    let cache = join(&[&homes.codex_home, "plugins", "cache", "test-mkt", "other"]);
    assert_eq!(rt::json::to_value(&other)["path"], json!(cache), "Codex reports the unversioned cache dir");
    let service = AgentProfileService::new(service_options(CODEX, adapter.clone(), &appdir));
    let files = rt::json::to_value(&service.item_files(CODEX, id).await.unwrap());
    assert_eq!(files.get("unreadable"), None);
    let listed = files["files"].as_array().unwrap();
    assert!(listed.iter().any(|file| file["path"] == ".codex-plugin/plugin.json"), "the files of cache/<mkt>/<name>/<version>");
    assert_eq!(files["provides"]["skills"], json!(["other-skill"]));
    let provided: Vec<_> = files["provides"]["mcpServers"].as_array().unwrap().iter().map(|server| &server["name"]).collect();
    assert_eq!(provided, ["orq"]);

    let sources = DaemonMcpSources { projects: Rc::new(|| Box::pin(async { Ok(Vec::new()) })), ..sources(&homes, None, &root) };
    let detector = Rc::new(DaemonMcpDetector::new(Rc::new(Identity { bearer: None, port: 47831 }), sources));
    let (app, api) = serve(&service, &appdir, &root, |app| {
        register_daemon_mcp_servers_routes(app, DaemonMcpServersRoutesDeps { detector, mode: DaemonMcpRoutesMode::Local, current: None });
    })
    .await;
    let caller = chat_at(&root, "Chat", "codex");
    let enable = async || {
        let port = FakeApprovalPort::answering(ApprovalOutcome::Denied { approval_id: String::new(), reason: None });
        edit_profile(&port, &caller, &api, json!({ "agent": "codex", "changes": [{ "action": "enable", "id": id }] })).await;
        assert_eq!(port.cards.borrow().len(), 1, "a card opened");
        sections(&port, 0)
    };
    let red = |sections: &[Value], pattern: &rt::regex::Regex| {
        sections.iter().any(|section| section["kind"] == "warning" && section["level"] == "danger" && pattern.test(section["text"].as_str().unwrap()))
    };
    let card = enable().await;
    let provided = card.iter().find(|section| section["kind"] == "changes").expect("a changes section");
    assert!(provided["items"].as_array().unwrap().iter().any(|entry| entry["label"] == "MCP server orq"), "{provided}");
    assert!(red(&card, rt::re!(r#""orq" points at this Orquester"#)), "the pointing check ran: {card:?}");

    // The cache is gone: enabling still cards, with the contents named unreadable in red.
    fs::rm(&cache, RmOptions::RECURSIVE_FORCE).await.unwrap();
    assert_eq!(service.item_files(CODEX, id).await.unwrap().unreadable.as_deref(), Some("contents not readable (cache missing)"));
    let missing = enable().await;
    assert!(red(&missing, rt::re!(r"contents not readable \(cache missing\)")), "{missing:?}");
    app.close().await.unwrap();
    adapter.close().await.unwrap();
}
