//! Port of apps/daemon/src/boxes/service/blacksmith-route.test.ts
//!
//! macOS (Blacksmith) boxes are GitHub Actions runners outside the tailnet: they dial the public URL whenever one is known, the tailnet URL only with a
//! federated identity; the control repo step re-runs when the connection changes.
use super::testing::{TestService, TestServiceOptions, test_box_service};
use super::{BlacksmithCheck, BlacksmithSetupDriver, BoxError, DeviceCacheWarmRequest, DeviceCacheWarmRun, DeviceCacheWarmStatus};
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BlacksmithSetupStep, BlacksmithSetupStepId, BlacksmithSetupStepState, BoxConnectionMode, BoxErrorCode, BoxProviderId};
use orq_boxes_1::boxes::contracts::ProviderCredentials;
use orq_boxes_github_1::boxes::github::device_cache::BlacksmithOs;
use orq_boxes_providers_2::boxes::providers::blacksmith::DeviceCacheWarmState;
use orq_boxes_service_1::boxes::service::settings::{
    BlacksmithAdapterSetup, BlacksmithControlRepo, BlacksmithTailnetJoin, BoxSettings, EnsureControlRepoOptions, MACOS_ROUTE_MESSAGE,
};
use orq_root_4::boxes::service::errors::BoxServiceErrorCode;
use rt::Result;
use rt::abort::AbortSignal;
use rt::fetch::{FetchFn, FetchOverrideGuard, Response, ResponseInit, fetch_fn, override_fetch};
use rt::testing::{TempDir, temp_dir};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The daemon URL and the join each control repo run got.
type DriverCall = (String, Option<BlacksmithTailnetJoin>);

#[derive(Default)]
struct FakeDriver {
    calls: RefCell<Vec<DriverCall>>,
    warms: RefCell<Vec<(ProviderCredentials, BlacksmithOs)>>,
}
#[async_trait(?Send)]
impl BlacksmithSetupDriver for FakeDriver {
    async fn check_account(&self, _token: &str, _signal: AbortSignal) -> Result<BlacksmithCheck> {
        Ok(Ok(None))
    }
    async fn check_org(&self, _token: &str, _org: &str, _signal: AbortSignal) -> Result<BlacksmithCheck> {
        Ok(Ok(None))
    }
    async fn check_app(&self, _token: &str, _org: &str, _signal: AbortSignal) -> Result<BlacksmithCheck> {
        Ok(Ok(None))
    }
    async fn ensure_control_repo(&self, _token: &str, org: &str, options: EnsureControlRepoOptions) -> Result<BlacksmithControlRepo> {
        self.calls.borrow_mut().push((options.daemon_url, options.tailscale));
        Ok(BlacksmithControlRepo { repo: format!("{org}/orquester-macos-boxes"), workflow_file: "orquester-box.yml".into() })
    }
    fn adapter_credentials(&self, setup: &BlacksmithAdapterSetup) -> ProviderCredentials {
        let mut credentials = IndexMap::from([("githubToken".to_owned(), setup.token.clone())]);
        if let Some(join) = &setup.tailscale {
            credentials.insert("tailscaleClientId".into(), join.oauth_client_id.clone());
        }
        credentials
    }
    async fn dispatch_device_cache_warm(&self, credentials: &ProviderCredentials, request: &DeviceCacheWarmRequest, _signal: AbortSignal) -> Result<DeviceCacheWarmRun> {
        self.warms.borrow_mut().push((credentials.clone(), request.os));
        Ok(DeviceCacheWarmRun { run_id: "9000000001".into(), html_url: None, runner: "blacksmith-8vcpu-ubuntu-2404".into() })
    }
    async fn device_cache_warm_status(&self, _credentials: &ProviderCredentials, run_id: &str, _signal: AbortSignal) -> Result<DeviceCacheWarmStatus> {
        Ok(DeviceCacheWarmStatus { run_id: run_id.into(), state: DeviceCacheWarmState::Queued, conclusion: None, html_url: None })
    }
}

struct Harness {
    test: TestService,
    driver: Rc<FakeDriver>,
    _fetch: Option<FetchOverrideGuard>,
    _root: TempDir,
}
impl Harness {
    async fn new(public_origin: Option<&'static str>, fetch: Option<FetchFn>) -> Self {
        let root = temp_dir("orq-box-blacksmith-route-");
        let driver = Rc::new(FakeDriver::default());
        let blacksmith = driver.clone();
        let test = test_box_service(TestServiceOptions {
            overrides: Some(Box::new(move |deps| {
                deps.public_origin = Rc::new(move || public_origin.map(str::to_owned));
                deps.blacksmith = Some(blacksmith);
            })),
            ..TestServiceOptions::new(root.path())
        });
        test.service.start().await;
        Self { test, driver, _fetch: fetch.map(override_fetch), _root: root }
    }
    fn settings(&self) -> &Rc<BoxSettings> {
        &self.test.service.settings
    }
    async fn connection(&self, body: serde_json::Value) -> orq_api_5::api_pkg::BoxConnectionSettings {
        self.settings().set_connection(&body).await.unwrap()
    }
    async fn pick_account(&self) {
        self.settings().set_blacksmith(&json!({ "gitAccountId": "acct", "org": "Org" })).await.unwrap();
    }
    fn repo_step(&self) -> BlacksmithSetupStep {
        self.settings().blacksmith_steps().into_iter().find(|step| step.id == BlacksmithSetupStepId::Repo).unwrap()
    }
    fn calls(&self) -> Vec<DriverCall> {
        self.driver.calls.borrow().clone()
    }
    async fn stop(&self) {
        self.test.service.stop().await;
    }
}

fn join() -> BlacksmithTailnetJoin {
    BlacksmithTailnetJoin { oauth_client_id: "kJ2x7CNTRL".into(), audience: "api.tailscale.com/kJ2x7CNTRL".into() }
}

fn tailnet() -> serde_json::Value {
    json!({ "mode": "tailscale", "tailscaleDaemonUrl": "https://pc.tail1234.ts.net:10000", "tailscaleApiToken": "tskey-api-secretvalue" })
}

#[track_caller]
fn code_of<T>(result: Result<T>) -> BoxServiceErrorCode {
    let error = result.err().expect("a refusal");
    error.downcast_ref::<BoxError>().expect("a BoxError").code
}

/// macOS boxes dial the public URL even in Tailscale mode
#[rt::test]
async fn macos_boxes_dial_the_public_url_in_tailscale_mode() {
    let h = Harness::new(Some("https://orq.example.test"), None).await;
    h.connection(tailnet()).await;
    assert_eq!(h.settings().route(None).unwrap().daemon_url, "https://pc.tail1234.ts.net:10000");
    let route = h.settings().route(Some(BoxProviderId::Blacksmith)).unwrap();
    assert_eq!((route.mode, route.daemon_url.as_str(), route.tailscale.is_none()), (BoxConnectionMode::PublicUrl, "https://orq.example.test", true));

    h.pick_account().await;
    assert_eq!(h.repo_step().state, BlacksmithSetupStepState::Ok);
    assert_eq!(h.calls(), [("https://orq.example.test".to_owned(), None)]);
    h.stop().await;
}

/// without a public URL or a federated identity, the control repo step says how to fix it
#[rt::test]
async fn without_a_route_the_repo_step_says_how_to_fix_it() {
    let h = Harness::new(None, None).await;
    h.connection(tailnet()).await;
    let error = h.settings().route(Some(BoxProviderId::Blacksmith)).err().expect("no route");
    let refusal = error.downcast_ref::<BoxError>().expect("a BoxError");
    assert_eq!((refusal.code, error.message().to_owned()), (BoxErrorCode::BoxConnectionNotConfigured.into(), MACOS_ROUTE_MESSAGE.to_owned()));
    // Linux boxes still go over the tailnet.
    assert_eq!(h.settings().route(None).unwrap().mode, BoxConnectionMode::Tailscale);

    h.pick_account().await;
    assert_eq!(
        rt::json::to_value(&h.repo_step()),
        json!({ "id": "repo", "label": "Control repository", "state": "action-needed", "message": MACOS_ROUTE_MESSAGE, "actionUrl": null })
    );
    assert!(h.calls().is_empty());

    // Adding the federated identity re-runs the steps by itself: the runner joins the tailnet.
    let answer = h.connection(json!({ "tailscaleWorkloadClientId": "kJ2x7CNTRL", "tailscaleWorkloadAudience": "api.tailscale.com/kJ2x7CNTRL" })).await;
    assert_eq!(rt::json::to_value(&answer)["tailscale"]["workloadIdentity"], json!({ "clientId": "kJ2x7CNTRL", "audience": "api.tailscale.com/kJ2x7CNTRL" }));
    h.settings().blacksmith_checks_settled().await;
    assert_eq!(h.repo_step().state, BlacksmithSetupStepState::Ok);
    assert_eq!(h.calls(), [("https://pc.tail1234.ts.net:10000".to_owned(), Some(join()))]);
    let route = h.settings().route(Some(BoxProviderId::Blacksmith)).unwrap();
    assert_eq!((route.mode, route.daemon_url.as_str(), route.tailscale.is_none()), (BoxConnectionMode::Tailscale, "https://pc.tail1234.ts.net:10000", true));

    // Setting a public URL re-runs them again; the public URL wins and the workflow has no Tailscale step.
    h.connection(json!({ "publicUrl": "https://orq.example.org" })).await;
    h.settings().blacksmith_checks_settled().await;
    assert_eq!(h.calls().last(), Some(&("https://orq.example.org".to_owned(), None)));
    h.stop().await;
}

/// a stored route error is re-checked after a passing Check, not a failing one
#[rt::test]
async fn a_route_error_is_re_checked_after_a_passing_check() {
    let status = Rc::new(Cell::new(502));
    let fetch_calls: Rc<RefCell<Vec<String>>> = Rc::default();
    let (answered, seen) = (status.clone(), fetch_calls.clone());
    let fetch = fetch_fn(move |url, _| {
        seen.borrow_mut().push(url);
        let status = answered.get();
        async move { Response::new("", ResponseInit { status, ..Default::default() }) }
    });
    let h = Harness::new(None, Some(fetch)).await;
    h.pick_account().await;
    assert_eq!(h.repo_step().state, BlacksmithSetupStepState::ActionNeeded);

    h.connection(json!({ "publicUrl": "https://orq.example.org" })).await;
    h.settings().blacksmith_checks_settled().await;
    let runs = h.calls().len();
    assert_eq!(runs, 1, "saving the URL re-ran the steps");

    h.settings().test_connection().await.unwrap();
    h.settings().blacksmith_checks_settled().await;
    assert_eq!(h.calls().len(), runs, "a failed Check re-runs nothing");
    status.set(401);
    h.settings().test_connection().await.unwrap();
    h.settings().blacksmith_checks_settled().await;
    assert_eq!(h.calls().len(), runs + 1, "a passing Check re-runs the steps");
    assert_eq!(fetch_calls.borrow().len(), 2);
    h.stop().await;
}

/// nothing is re-run before an account is picked; the identity is validated
#[rt::test]
async fn nothing_is_re_run_before_an_account_is_picked() {
    let h = Harness::new(None, None).await;
    h.connection(json!({ "publicUrl": "https://orq.example.org" })).await;
    h.settings().blacksmith_checks_settled().await;
    assert!(h.calls().is_empty());
    assert_eq!(h.repo_step().state, BlacksmithSetupStepState::Todo);
    let refused = |body: serde_json::Value| {
        let settings = h.settings().clone();
        async move { settings.set_connection(&body).await.err().expect("a refusal").message().to_owned() }
    };
    let message = refused(json!({ "tailscaleWorkloadClientId": "only-id" })).await;
    assert!(message.contains("together"), "{message}");
    let message = refused(json!({ "tailscaleWorkloadClientId": "bad id", "tailscaleWorkloadAudience": "x" })).await;
    assert!(message.contains("letters, digits"), "{message}");
    h.connection(json!({ "tailscaleWorkloadClientId": "id", "tailscaleWorkloadAudience": "aud" })).await;
    let identity = || rt::json::to_value(&h.settings().connection_settings())["tailscale"]["workloadIdentity"].clone();
    assert_eq!(identity(), json!({ "clientId": "id", "audience": "aud" }));
    h.connection(json!({ "tailscaleWorkloadClientId": null, "tailscaleWorkloadAudience": "" })).await;
    assert_eq!(identity(), json!(null));
    h.stop().await;
}

/// device-cache runs go through the Blacksmith setup's credentials, with the current tailnet join
#[rt::test]
async fn device_cache_runs_use_the_setups_credentials() {
    let h = Harness::new(None, None).await;
    let service = &h.test.service;
    let linux = DeviceCacheWarmRequest { os: BlacksmithOs::Linux, size: None, image: None };
    assert_eq!(code_of(service.dispatch_device_cache_warm(&linux).await), BoxErrorCode::BoxProviderNotConfigured);
    h.connection(tailnet()).await;
    h.connection(json!({ "tailscaleWorkloadClientId": "kJ2x7CNTRL", "tailscaleWorkloadAudience": "api.tailscale.com/kJ2x7CNTRL" })).await;
    h.pick_account().await;
    assert_eq!(h.repo_step().state, BlacksmithSetupStepState::Ok);

    // TS also refuses `os: "windows"` (BOX_INVALID_REQUEST): `BlacksmithOs` cannot hold it.
    let run = service.dispatch_device_cache_warm(&linux).await.unwrap();
    assert_eq!((run.run_id.as_str(), run.html_url, run.runner.as_str()), ("9000000001", None, "blacksmith-8vcpu-ubuntu-2404"));
    let warms = h.driver.warms.borrow().clone();
    assert_eq!(warms.len(), 1);
    assert_eq!(warms[0].0.get("tailscaleClientId").map(String::as_str), Some("kJ2x7CNTRL"), "the adapter re-commits the workflow with the join");
    assert_eq!(service.device_cache_warm_status("9000000001").await.unwrap().state, DeviceCacheWarmState::Queued);
    assert_eq!(code_of(service.device_cache_warm_status("../x").await), BoxErrorCode::BoxInvalidRequest);
    h.stop().await;
}
