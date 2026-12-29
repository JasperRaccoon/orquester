//! `/api/secrets/*` over a test app and the plugin switch of the wiring: what callers see of `routes.ts` and `wiring.ts`, which have no tests in TS.
use super::super::service::SecretsServiceOptions;
use super::super::wiring::{DaemonSecretsDeps, create_daemon_secrets};
use super::*;
use async_trait::async_trait;
use fastify::{FastifyOptions, Inject, InjectResponse};
use orq_api_5::api_pkg::{PluginId, PluginInfo, PluginsResponse, SecretRunStatus};
use orq_api_agent_chat_13::api_pkg::agent_chat::principal::USER_PRINCIPAL;
use orq_contracts_1::mcp::daemon_api_contract::{SecretRunApproval, SecretRunStartInput};
use orq_html_preview_1::plugins::plugins_service::{PluginsService, PluginsServiceOptions};
use orq_root_3::broadcaster::Broadcaster;
use orq_root_3::git::GitOriginReader;
use rt::console::silent;
use rt::fs::{self, MkdirOptions};
use rt::testing::{TempDir, temp_dir};
use std::cell::Cell;

struct NoGit;
#[async_trait(?Send)]
impl GitOriginReader for NoGit {
    async fn remote_url(&self, _cwd: &str) -> Result<Option<String>> {
        Ok(None)
    }
    async fn top_level(&self, _cwd: &str) -> Result<Option<String>> {
        Ok(None)
    }
}

async fn scratch() -> (TempDir, Rc<dyn Fn() -> String>, String) {
    let dir = temp_dir("orquester-secret-routes-");
    let project = dir.join("workspaces/acme/app");
    fs::mkdir(&project, MkdirOptions::RECURSIVE).await.unwrap();
    let root = dir.join("workspaces");
    (dir, Rc::new(move || root.clone()), project)
}

async fn send(server: &Fastify, request: Inject, principal: Option<&Value>) -> InjectResponse {
    let request = match principal {
        Some(principal) => request.header("x-test-principal", &principal.to_string()),
        None => request,
    };
    server.inject(request).await.unwrap()
}

/// The owner changes secrets, an agent reads the names of its own project's only, and every refusal is `{ code, message }`.
#[rt::test]
async fn owner_changes_and_an_agent_lists_its_own_project() {
    let (dir, workspaces_dir, project) = scratch().await;
    let service = SecretsService::new(SecretsServiceOptions {
        file: dir.join("secrets.json"),
        workspaces_dir: workspaces_dir.clone(),
        fs_root: workspaces_dir.clone(),
        git: Some(Rc::new(NoGit)),
        enabled: Rc::new(|| true),
        machine_name: None,
        publish: None,
        logger: Some(silent()),
    });
    service.load().await;
    let server = Fastify::new(FastifyOptions::default());
    server.on_request(|request, _| async move {
        if let Some(header) = request.header("x-test-principal") {
            request.set("principal", rt::json::parse(&header).and_then(rt::json::from_value::<CallerPrincipal>)?);
        }
        Ok(Payload::Undefined)
    });
    register_secrets_routes(&server, SecretsRoutesDeps { service, workspaces_dir, logger: Some(silent()) });
    let agent = json!({ "kind": "agent", "threadId": "t-1", "projectPath": project });
    let list = secrets_routes::LIST;

    let created = send(&server, Inject::post(list).json(&json!({ "name": "KEY", "value": "hunter2-very-secret", "projectPath": project })), None).await;
    assert_eq!(created.status_code, 201);
    let secret = created.json().unwrap()["secret"].clone();
    let own = format!("{list}/{}", secret["id"].as_str().unwrap());
    assert!(!secret.to_string().contains("hunter2"));

    let refused = send(&server, Inject::put(own.as_str()).json(&json!({ "value": "changed!" })), Some(&agent)).await;
    assert_eq!(refused.status_code, 403);
    let owner_only = json!({ "code": "OWNER_ONLY", "message": "Only you can change secrets and their allowed commands, in the Secrets panel." });
    assert_eq!(refused.json().unwrap(), owner_only);
    let empty = send(&server, Inject::post(list), None).await;
    assert_eq!((empty.status_code, empty.json().unwrap()), (400, json!({ "code": "INVALID_REQUEST", "message": "The request body must be a JSON object." })));

    // Whatever project an agent asks for, it reads its own; the owner's list without one is the global secrets.
    let seen = send(&server, Inject::get(list).query("projectPath", "/elsewhere"), Some(&agent)).await;
    assert_eq!(seen.json().unwrap(), json!({ "secrets": [secret] }));
    assert_eq!(send(&server, Inject::get(list), None).await.json().unwrap(), json!({ "secrets": [] }));
    assert_eq!(send(&server, Inject::get(list).query("projectPath", "/elsewhere"), None).await.status_code, 400);

    let deleted = send(&server, Inject::delete(own.as_str()), None).await;
    assert_eq!((deleted.status_code, deleted.body()), (204, ""));
    assert_eq!(send(&server, Inject::delete(own.as_str()), None).await.status_code, 404);
}

/// The run port exists only while the plugin is on, and turning it off stops the running runs.
#[rt::test]
async fn turning_the_plugin_off_stops_runs_and_removes_the_port() {
    let (dir, workspaces_dir, project) = scratch().await;
    let options = PluginsServiceOptions {
        set_session_preload: Some(Rc::new(|_| {})),
        logger: Some(silent()),
        ..PluginsServiceOptions::new(dir.path(), workspaces_dir.clone(), Rc::new(|_, _| Box::pin(async { Ok(()) })))
    };
    let plugins = PluginsService::new(options).unwrap();
    let advertised = Rc::new(Cell::new(0));
    let changes = advertised.clone();
    let secrets = create_daemon_secrets(DaemonSecretsDeps {
        file: dir.join("secrets.json"),
        workspaces_dir: workspaces_dir.clone(),
        fs_root: workspaces_dir,
        git: Rc::new(NoGit),
        plugins: plugins.clone(),
        broadcaster: Rc::new(Broadcaster::default()),
        machines: Rc::new(|| None),
        tools_changed: Some(Rc::new(move || changes.set(changes.get() + 1))),
        logger: Some(silent()),
    });
    secrets.start().await;
    // Its first read of plugins.json may tell its own state once more.
    plugins.settled().await;
    let known = plugins.get(PluginId::SecretFiles).await.unwrap();
    let switched = |enabled: bool| {
        plugins.events.emit(&PluginsResponse { plugins: vec![PluginInfo { enabled, ..known.clone() }] });
    };
    switched(false);
    assert!(secrets.tool_port().is_none());
    advertised.set(0);
    switched(true);
    switched(true);
    assert_eq!(advertised.get(), 1);
    secrets.service.create(&json!({ "name": "KEY", "value": "hunter2-very-secret" }), &USER_PRINCIPAL).await.unwrap();
    let port = secrets.tool_port().unwrap();
    let input = |body: Value| SecretRunStartInput {
        thread_id: "t-1".into(),
        project_path: project.clone(),
        body,
        approved: Some(SecretRunApproval { remember: false }),
    };
    let on_machine = port.start(input(json!({ "secrets": ["KEY"], "command": "true", "machineId": "ts:pc" }))).await.unwrap().unwrap_err();
    assert_eq!((on_machine.code.as_str(), on_machine.message.as_str()), ("MACHINE_UNAVAILABLE", "Machines are not available right now."));
    let started = port.start(input(json!({ "secrets": ["KEY"], "command": "sleep 30" }))).await.unwrap().unwrap();
    switched(false);
    assert_eq!(advertised.get(), 2);
    assert!(secrets.tool_port().is_none());
    let ended = port.read(&started.run_id, "t-1", 0, None).await.unwrap().unwrap();
    assert_eq!((ended.status, ended.problem.as_deref()), (SecretRunStatus::Cancelled, Some("Secrets management was turned off.")));
    secrets.stop().await;
}
