//! Port of apps/daemon/src/device-link.test.ts
use crate::agent_account_identity::agent_account_identity_test::jwt;
use crate::agent_accounts::{AgentAccountsOptions, AgentAccountsService, ImportAccountIdentity, ImportAccountInput, ManagedAgent};
use crate::codex_device_auth::{CodexDeviceHandle, CodexDeviceTokens, HttpCodexDeviceAuth, codex_auth_json_from_device_tokens};
use crate::device_link::{DeviceAuth, DeviceLinkErrorCode, DeviceLinkOptions, DeviceLinkService};
use crate::grok_device_auth::{GrokDeviceTokens, HttpGrokDeviceAuth, grok_auth_json_from_device_tokens};
use orq_api_5::api_pkg::{AccountLinkState, AgentAccount, DeviceLink, DeviceLinkStatus};
use rt::fetch::{FetchOverrideGuard, Headers, Response, ResponseInit, fetch_fn, override_fetch};
use rt::fs::{RmOptions, sync};
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::url::UrlSearchParams;
use rt::{Deferred, Result, date, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

/// An account service in a directory of its own, and a clock started at `now`.
struct Accounts {
    dir: TempDir,
    service: Rc<AgentAccountsService>,
}
async fn accounts_fixture(prefix: &str, now: &str) -> Accounts {
    let dir = temp_dir(prefix);
    let service = AgentAccountsService::new(AgentAccountsOptions {
        index_file: dir.join("accounts.json"),
        accounts_dir: dir.join("accounts"),
        userhome: dir.path().into(),
        now: Rc::new(date::now),
        logger: None,
    });
    service.init().await.unwrap();
    time::mock_now(date::parse_ms(now).unwrap());
    Accounts { dir, service }
}
impl Accounts {
    fn list(&self) -> Vec<AgentAccount> {
        self.service.list().accounts
    }
    fn auth_json(&self, agent: ManagedAgent, id: &str) -> Value {
        json::parse(&sync::read_file_to_string(&format!("{}/auth.json", self.service.home_path(agent.as_str(), id))).unwrap()).unwrap()
    }
    fn link<H: 'static, T: 'static>(&self, name: &str, auth: Rc<dyn DeviceAuth<H, T>>, credential: impl Fn(&T) -> Result<Value> + 'static) -> Rc<DeviceLinkService<H, T>> {
        let accounts = self.service.clone();
        DeviceLinkService::new(DeviceLinkOptions {
            name: name.into(),
            auth,
            credential: Rc::new(credential),
            import_account: Rc::new(move |content| {
                let accounts = accounts.clone();
                Box::pin(async move {
                    let input = ImportAccountInput { content: Some(content), ..Default::default() };
                    accounts.import_account(input, ImportAccountIdentity::default()).await.map(drop)
                })
            }),
        })
    }
}

/// `Response`s of an authorization server that is down, then overloaded.
fn outage() -> VecDeque<Result<Response>> {
    let answer = |body: &str, status| Response::new(body.to_owned(), ResponseInit { status, ..Default::default() });
    [answer("<html>unavailable</html>", 503), answer("", 429)].into()
}

/// What the fake Grok endpoints answer.
struct Grok {
    /// The first polls' answers.
    outage: VecDeque<Result<Response>>,
    start_status: u16,
    poll_status: u16,
    poll_body: Value,
}
impl Default for Grok {
    fn default() -> Self {
        Self { outage: VecDeque::new(), start_status: 200, poll_status: 200, poll_body: json!({ "access_token": "at-dev", "refresh_token": "rt-dev", "expires_in": 21600 }) }
    }
}
struct GrokFixture {
    accounts: Accounts,
    service: Rc<DeviceLinkService<String, GrokDeviceTokens>>,
    token_requests: Rc<Cell<usize>>,
    _fetch: FetchOverrideGuard,
}
async fn setup(mut answers: Grok) -> GrokFixture {
    let accounts = accounts_fixture("orq-grok-link-", "2026-09-28T12:00:00Z").await;
    let token_requests = Rc::new(Cell::new(0));
    let (polled, starts) = (token_requests.clone(), Cell::new(0));
    let outage = RefCell::new(std::mem::take(&mut answers.outage));
    let fetch = override_fetch(fetch_fn(move |url, _| {
        let response = if url == "https://auth.x.ai/oauth2/device/code" {
            starts.set(starts.get() + 1);
            let body = json!({
                "verification_uri_complete": "https://accounts.x.ai/oauth2/device?user_code=ABCD-EFGH",
                "user_code": if starts.get() == 1 { "ABCD-EFGH" } else { "SECOND-CODE" },
                "device_code": format!("device-{}", starts.get()), "interval": 5, "expires_in": 1800
            });
            Response::from_json(&body, answers.start_status)
        } else {
            assert_eq!(url, "https://auth.x.ai/oauth2/token");
            polled.set(polled.get() + 1);
            let down = outage.borrow_mut().pop_front();
            down.unwrap_or_else(|| Response::from_json(&answers.poll_body, answers.poll_status))
        };
        async move { response }
    }));
    let service = accounts.link("Grok", Rc::new(HttpGrokDeviceAuth), |tokens| grok_auth_json_from_device_tokens(tokens, date::now()));
    GrokFixture { accounts, service, token_requests, _fetch: fetch }
}

async fn poll_to_completion<H: 'static, T: 'static>(service: &Rc<DeviceLinkService<H, T>>) {
    let completed = Deferred::new();
    let done = completed.clone();
    let changed = service.events.on(move |status: &DeviceLinkStatus| {
        if status.state == AccountLinkState::Idle {
            done.resolve(());
        }
    });
    time::advance(5_000).await;
    completed.promise().await;
    changed.off();
}
/// The first polls answer an HTML 503, then a 429; the link is still waiting after both.
async fn poll_past_outage<H: 'static, T: 'static>(service: &Rc<DeviceLinkService<H, T>>, polls: &Cell<usize>) {
    for poll in [1, 2] {
        time::advance(5_000).await;
        assert_eq!(polls.get(), poll);
        assert_eq!((service.status().state, service.status().last_error), (AccountLinkState::Linking, None));
    }
    time::advance(5_000).await;
    assert_eq!(polls.get(), 2, "a 429 widens the interval");
}
fn idle() -> DeviceLinkStatus {
    DeviceLinkStatus { state: AccountLinkState::Idle, link: None, last_error: None }
}

/// a granted link imports the tokens as a managed grok account
#[rt::test(paused)]
async fn a_granted_link_becomes_a_grok_account() {
    let h = setup(Grok::default()).await;
    let started = h.service.start().await.unwrap().unwrap();
    let link = DeviceLink {
        url: "https://accounts.x.ai/oauth2/device?user_code=ABCD-EFGH".into(),
        user_code: "ABCD-EFGH".into(),
        expires_at: "2026-09-28T12:30:00.000Z".into(),
    };
    assert_eq!(started, link);
    assert_eq!(h.service.status().state, AccountLinkState::Linking);
    poll_to_completion(&h.service).await;
    let account = &h.accounts.list()[0];
    assert_eq!(account.agent.as_str(), "grok");
    let native = h.accounts.auth_json(ManagedAgent::Grok, &account.id);
    let entry = &native["https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828"];
    assert_eq!(entry["key"], "at-dev");
    assert_eq!(entry["refresh_token"], "rt-dev");
    assert_eq!(h.service.status(), idle());
}

/// a start failure is an upstream result carrying the status, and leaves nothing pending
#[rt::test(paused)]
async fn a_start_failure_is_an_upstream_result() {
    let h = setup(Grok { start_status: 500, ..Default::default() }).await;
    let refusal = h.service.start().await.unwrap().unwrap_err();
    assert_eq!((refusal.code, refusal.status), (DeviceLinkErrorCode::Upstream, Some(500)));
    assert_eq!(h.service.status().state, AccountLinkState::Idle);
}

/// a second start while one is pending is a conflict; cancel drops it locally
#[rt::test(paused)]
async fn a_second_start_conflicts_and_cancel_is_local() {
    let h = setup(Grok::default()).await;
    assert!(h.service.start().await.unwrap().is_ok());
    assert_eq!(h.service.start().await.unwrap().unwrap_err().code, DeviceLinkErrorCode::Conflict);
    assert_eq!(h.service.status().link.unwrap().user_code, "ABCD-EFGH");
    assert_eq!(h.service.cancel().state, AccountLinkState::Idle);
    assert_eq!(h.service.cancel().state, AccountLinkState::Idle);
    time::advance(5_000).await;
    assert_eq!(h.token_requests.get(), 0, "cancelled authorization never reaches the token endpoint");
    assert_eq!(h.accounts.list(), []);
}

/// a failed verdict lands on lastError and a fresh attempt clears it
#[rt::test(paused)]
async fn a_failed_verdict_lands_on_last_error() {
    let poll_body = json!({ "error": "access_denied", "error_description": "authorization denied" });
    let h = setup(Grok { poll_status: 400, poll_body, ..Default::default() }).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_to_completion(&h.service).await;
    assert_eq!(h.service.status().last_error.as_deref(), Some("authorization denied"));
    assert!(h.service.start().await.unwrap().is_ok());
    assert_eq!(h.service.status().last_error, None);
}

/// a poll that throws ends the link with its message
#[rt::test(paused)]
async fn a_poll_that_throws_ends_the_link() {
    let h = setup(Grok { poll_body: Value::Null, ..Default::default() }).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_to_completion(&h.service).await;
    let error = h.service.status().last_error.unwrap();
    assert!(error.contains("access_token"), "{error}");
}

/// a Grok poll waits out a server that is down or overloaded
#[rt::test(paused)]
async fn a_grok_poll_waits_out_an_outage() {
    let h = setup(Grok { outage: outage(), ..Default::default() }).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_past_outage(&h.service, &h.token_requests).await;
    poll_to_completion(&h.service).await;
    assert_eq!(h.service.status(), idle());
    assert_eq!(h.accounts.list().len(), 1);
}

/// a failed import is reported as the link's error
#[rt::test(paused)]
async fn a_failed_import_is_the_links_error() {
    let h = setup(Grok::default()).await;
    let accounts_dir = h.accounts.dir.join("accounts");
    sync::rm(&accounts_dir, RmOptions::RECURSIVE).unwrap();
    sync::write_file(&accounts_dir, "a file obstructs account persistence").unwrap();
    assert!(h.service.start().await.unwrap().is_ok());
    poll_to_completion(&h.service).await;
    let error = h.service.status().last_error.unwrap();
    assert!(error.contains("ENOTDIR") || error.contains("EEXIST"), "the granted link failed specifically while creating its account home: {error}");
    assert_eq!(h.accounts.list(), []);
}

struct Request {
    url: String,
    body: String,
    content_type: Option<String>,
}
struct CodexFixture {
    accounts: Accounts,
    service: Rc<DeviceLinkService<CodexDeviceHandle, CodexDeviceTokens>>,
    requests: Rc<RefCell<Vec<Request>>>,
    polls: Rc<Cell<usize>>,
    _fetch: FetchOverrideGuard,
}
async fn setup_codex(outage: VecDeque<Result<Response>>, pending_polls: usize, poll_status: u16, token_status: u16) -> CodexFixture {
    let accounts = accounts_fixture("orq-codex-link-", "2026-10-18T12:00:00Z").await;
    let (requests, polls) = (Rc::new(RefCell::new(vec![])), Rc::new(Cell::new(0)));
    let (log, polled, outage) = (requests.clone(), polls.clone(), RefCell::new(outage));
    let fetch = override_fetch(fetch_fn(move |url, init| {
        let content_type = Headers::new(init.headers).unwrap().get("content-type").map(str::to_owned);
        log.borrow_mut().push(Request { url: url.clone(), body: init.body.text(), content_type });
        let response = match url.as_str() {
            "https://auth.openai.com/api/accounts/deviceauth/usercode" => {
                let expires_at = "2026-10-18T12:15:00.000000+00:00";
                let body = json!({ "device_auth_id": "dev-auth-1", "user_code": "WXYZ-1234", "interval": "5", "expires_at": expires_at });
                Response::from_json(&body, 200)
            }
            "https://auth.openai.com/api/accounts/deviceauth/token" => {
                polled.set(polled.get() + 1);
                let down = outage.borrow_mut().pop_front();
                if let Some(down) = down {
                    down
                } else if polled.get() <= pending_polls {
                    Response::from_json(&json!({ "error": "pending" }), 403)
                } else {
                    let body = json!({ "authorization_code": "auth-code", "code_challenge": "challenge", "code_verifier": "verifier" });
                    Response::from_json(&body, poll_status)
                }
            }
            "https://auth.openai.com/oauth/token" => {
                let claims = json!({ "email": "codex@example.com", "https://api.openai.com/auth": { "chatgpt_account_id": "acct-1" } });
                let body = json!({ "id_token": jwt(claims), "access_token": "codex-at", "refresh_token": "codex-rt" });
                Response::from_json(&body, token_status)
            }
            url => panic!("unexpected fetch {url}"),
        };
        async move { response }
    }));
    let service = accounts.link("Codex", Rc::new(HttpCodexDeviceAuth), |tokens| Ok(codex_auth_json_from_device_tokens(tokens, date::now())));
    CodexFixture { accounts, service, requests, polls, _fetch: fetch }
}

/// a Codex link polls past pending, exchanges the code, and imports a codex auth.json
#[rt::test(paused)]
async fn a_codex_link_polls_past_pending() {
    let h = setup_codex(VecDeque::new(), 1, 200, 200).await;
    let started = h.service.start().await.unwrap().unwrap();
    let link = DeviceLink {
        url: "https://auth.openai.com/codex/device".into(),
        user_code: "WXYZ-1234".into(),
        expires_at: "2026-10-18T12:15:00.000Z".into(),
    };
    assert_eq!(started, link);
    assert_eq!(json::parse(&h.requests.borrow()[0].body).unwrap(), json!({ "client_id": "app_EMoamEEZ73f0CkXaXp7hrann" }));

    time::advance(5_000).await;
    assert_eq!(h.polls.get(), 1);
    assert_eq!(h.service.status().state, AccountLinkState::Linking, "403 is still pending");
    poll_to_completion(&h.service).await;

    let requests = h.requests.borrow();
    let poll = requests.iter().find(|request| request.url.ends_with("/deviceauth/token")).unwrap();
    assert_eq!(json::parse(&poll.body).unwrap(), json!({ "device_auth_id": "dev-auth-1", "user_code": "WXYZ-1234" }));
    let exchange = requests.iter().find(|request| request.url == "https://auth.openai.com/oauth/token").unwrap();
    assert_eq!(exchange.content_type.as_deref(), Some("application/x-www-form-urlencoded"));
    let form = UrlSearchParams::parse(&exchange.body);
    let expected = BTreeMap::from([
        ("grant_type", "authorization_code"),
        ("code", "auth-code"),
        ("redirect_uri", "https://auth.openai.com/deviceauth/callback"),
        ("client_id", "app_EMoamEEZ73f0CkXaXp7hrann"),
        ("code_verifier", "verifier"),
    ]);
    assert_eq!(form.iter().collect::<BTreeMap<_, _>>(), expected);

    let account = &h.accounts.list()[0];
    assert_eq!((account.agent.as_str(), account.email.as_deref()), ("codex", Some("codex@example.com")));
    let native = h.accounts.auth_json(ManagedAgent::Codex, &account.id);
    assert_eq!(native["auth_mode"], "chatgpt");
    assert_eq!(native.get("OPENAI_API_KEY"), Some(&Value::Null));
    assert_eq!(native["tokens"]["access_token"], "codex-at");
    assert_eq!(native["tokens"]["refresh_token"], "codex-rt");
    assert_eq!(native["tokens"]["account_id"], "acct-1");
    assert_eq!(native["last_refresh"], "2026-10-18T12:00:10.000Z");
    assert_eq!(h.service.status(), idle());
}

/// a Codex link whose code exchange fails ends with that error and imports nothing
#[rt::test(paused)]
async fn a_failed_codex_exchange_imports_nothing() {
    let h = setup_codex(VecDeque::new(), 0, 200, 400).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_to_completion(&h.service).await;
    assert!(h.service.status().last_error.unwrap().contains("OpenAI token exchange failed"));
    assert_eq!(h.accounts.list(), []);
}

/// a Codex poll error other than pending is the link's verdict
#[rt::test(paused)]
async fn another_codex_poll_error_is_the_verdict() {
    let h = setup_codex(VecDeque::new(), 0, 400, 200).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_to_completion(&h.service).await;
    assert!(h.service.status().last_error.unwrap().contains("OpenAI device authorization failed"));
}

/// a Codex poll waits out a server that is down or overloaded
#[rt::test(paused)]
async fn a_codex_poll_waits_out_an_outage() {
    let h = setup_codex(outage(), 0, 200, 200).await;
    assert!(h.service.start().await.unwrap().is_ok());
    poll_past_outage(&h.service, &h.polls).await;
    poll_to_completion(&h.service).await;
    assert_eq!(h.service.status(), idle());
    assert_eq!(h.accounts.list().len(), 1);
}
