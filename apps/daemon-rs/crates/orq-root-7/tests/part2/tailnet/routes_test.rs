//! Port of apps/daemon/src/tailnet/routes.test.ts
use async_trait::async_trait;
use fastify::{Fastify, FastifyOptions};
use orq_api_5::api_pkg::{MachineProblem, MachineProblemCode, TailnetErrorCode, TailnetHttpsStatus, TailnetPreviewShare, tailnet_routes};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentPrincipal, CallerPrincipal};
use orq_contracts_1::mcp::daemon_api_contract::{DaemonApi, DaemonMethod, DaemonRequestOptions, DaemonResponse};
use orq_devices_hosts_2::tailnet::routes::{TailnetRoutesDeps, register_tailnet_routes};
use orq_devices_hosts_2::tailnet::service::{DisableHttpsOptions, SharePreviewInput, StopPreviewOptions, TailnetError, TailnetService};
use orq_mcp_6::mcp::daemon_api::{InjectDaemonApi, InjectDaemonApiOptions, with_principal};
use orq_mcp_6::mcp::principal::register_principal_hook;
use orq_root_3::broadcaster::Broadcaster;
use rt::Result;
use rt::events::Subscription;
use rt::json::Value;
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

fn share(port: i64, thread_id: Option<&str>) -> TailnetPreviewShare {
    TailnetPreviewShare {
        port,
        url: format!("https://pc.tail1.ts.net:{port}"),
        thread_id: thread_id.map(str::to_owned),
        created_at: "2026-11-22T10:00:00.000Z".into(),
    }
}

/// Two shares, one of chat `c1`; what it was asked.
#[derive(Default)]
struct Service {
    shared: RefCell<Vec<SharePreviewInput>>,
    stopped: RefCell<Vec<(i64, Option<String>)>>,
    disabled: RefCell<Vec<bool>>,
}
#[async_trait(?Send)]
impl TailnetService for Service {
    async fn start(&self) {}
    async fn stop(&self) {}
    async fn https_status(&self) -> Result<TailnetHttpsStatus> {
        unreachable!("nobody asks here")
    }
    async fn enable_https(&self) -> Result<TailnetHttpsStatus> {
        unreachable!("an agent must not change the tailnet address")
    }
    async fn disable_https(&self, options: DisableHttpsOptions) -> Result<TailnetHttpsStatus> {
        self.disabled.borrow_mut().push(options.confirm);
        Ok(TailnetHttpsStatus::default())
    }
    async fn set_operator(&self) -> Result<TailnetHttpsStatus> {
        unreachable!("an agent must not become the operator")
    }
    fn previews(&self, thread_id: Option<&str>) -> Vec<TailnetPreviewShare> {
        let mut previews = vec![share(5173, Some("c1")), share(6000, None)];
        previews.retain(|entry| thread_id.is_none() || entry.thread_id.as_deref() == thread_id);
        previews
    }
    async fn share_preview(&self, input: SharePreviewInput) -> Result<TailnetPreviewShare> {
        self.shared.borrow_mut().push(input.clone());
        if input.port == 3000 {
            let problem = MachineProblem {
                code: MachineProblemCode::ServePortTaken,
                machine_id: None,
                message: "taken".into(),
                fix: Some("use another port".into()),
            };
            let message = "pc.tail1.ts.net:3000 already serves http://127.0.0.1:3000.";
            return Err(TailnetError::new(409, TailnetErrorCode::TailnetProblem, message).with_problem(problem).into());
        }
        Ok(share(input.port, input.thread_id.as_deref()))
    }
    async fn stop_preview(&self, port: i64, options: StopPreviewOptions) -> Result<Vec<TailnetPreviewShare>> {
        self.stopped.borrow_mut().push((port, options.thread_id));
        Ok(Vec::new())
    }
    fn chat_closed(&self, _thread_id: &str) {}
    async fn check(&self) -> Result<()> {
        Ok(())
    }
    fn tools_available(&self) -> bool {
        true
    }
    fn on_tools_change(&self, _listener: Rc<dyn Fn()>) -> Subscription {
        Subscription::new(|| ())
    }
}

async fn request(api: &Rc<dyn DaemonApi>, method: DaemonMethod, path: &str, options: DaemonRequestOptions) -> DaemonResponse {
    api.request(method, path, options).await.unwrap()
}
fn with_body(body: Value) -> DaemonRequestOptions {
    DaemonRequestOptions { body: Some(body), ..Default::default() }
}
fn none() -> DaemonRequestOptions {
    DaemonRequestOptions::default()
}

/// an agent shares and lists only its own chat's previews, from its principal; the owner settings refuse it
#[rt::test]
async fn an_agent_shares_and_lists_only_its_own_chats_previews_and_the_owner_settings_refuse_it() {
    use DaemonMethod::{Delete, Get, Post};
    use tailnet_routes::{HTTPS, OPERATOR, PREVIEWS, preview};
    let service = Rc::new(Service::default());
    let app = Fastify::new(FastifyOptions::default());
    register_principal_hook(&app);
    register_tailnet_routes(&app, TailnetRoutesDeps { service: service.clone() });
    let api: Rc<dyn DaemonApi> =
        InjectDaemonApi::new(InjectDaemonApiOptions::new(&app, Rc::new(Broadcaster::new()), "/w", "/w"));
    let agent = AgentPrincipal { thread_id: "c1".into(), project_path: "/w/acme/api".into(), ..Default::default() };
    let as_agent = with_principal(api.clone(), CallerPrincipal::Agent(agent));

    let created = request(&as_agent, Post, PREVIEWS, with_body(json!({ "port": 5173, "threadId": "someone-else" }))).await;
    assert_eq!(created.status, 200);
    let own = SharePreviewInput { port: 5173, thread_id: Some("c1".into()), project_path: Some("/w/acme/api".into()) };
    assert_eq!(service.shared.borrow()[0], own);
    let listed = request(&as_agent, Get, PREVIEWS, none()).await.body;
    assert_eq!(listed["previews"].as_array().unwrap().iter().map(|entry| entry["port"].clone()).collect::<Vec<_>>(), [5173]);
    request(&as_agent, Delete, &preview(6000), none()).await;
    assert_eq!(service.stopped.borrow()[0], (6000, Some("c1".to_owned())));

    let taken = request(&as_agent, Post, PREVIEWS, with_body(json!({ "port": 3000 }))).await;
    assert_eq!(taken.status, 409);
    assert_eq!(taken.body["problem"]["code"], "serve-port-taken");

    assert_eq!(request(&as_agent, Post, HTTPS, none()).await.status, 403);
    assert_eq!(request(&as_agent, Post, OPERATOR, none()).await.status, 403);

    // The owner confirms turning the address off with the query flag only.
    request(&api, Delete, HTTPS, none()).await;
    let query = [("confirm".to_owned(), "true".to_owned())].into_iter().collect();
    request(&api, Delete, HTTPS, DaemonRequestOptions { query: Some(query), ..none() }).await;
    assert_eq!(*service.disabled.borrow(), [false, true]);

    // The owner names a chat or none, and lists every share.
    request(&api, Post, PREVIEWS, with_body(json!({ "port": 8080 }))).await;
    assert_eq!(service.shared.borrow()[2], SharePreviewInput { port: 8080, thread_id: None, project_path: None });
    let every = request(&api, Get, PREVIEWS, none()).await.body;
    assert_eq!(every["previews"].as_array().unwrap().len(), 2);
    app.close().await.unwrap();
}
