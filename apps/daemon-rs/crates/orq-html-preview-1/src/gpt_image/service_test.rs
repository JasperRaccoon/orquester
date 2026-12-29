//! The GPT Image service through its one operation and its settings: account choice, the login path, upstream answers (the redacted fixtures,
//! `gpt-image/fixtures/README.md`), the request it builds, and the settings routes. The network is a fake `fetch`; logins are a fake accounts port.
use super::super::accounts::CodexLogin;
use super::super::routes::{GptImageRoutesDeps, register_gpt_image_routes};
use super::super::tool_port::GptImageToolImage;
use super::super::upstream::{CHATGPT_IMAGES_URL, MAX_ATTEMPTS};
use super::*;
use fastify::{Fastify, FastifyOptions, Inject};
use orq_api_5::api_pkg::{ChatImageMimeType, gpt_image_routes};
use orq_root_4::agent_accounts::{AccountRefreshOutcome, ManagedAgent, RefreshNowOptions};
use rt::date::{Date, utc};
use rt::fetch::{ReadableStream, Response, ResponseInit, fetch_fn};
use rt::http::HttpHeaders;
use rt::promise::Deferred;

const HOUR: i64 = 60 * 60_000;

fn start_of_tests() -> i64 {
    utc(2026, 10, 10, 12, 0, 0, 0)
}

fn fixture(name: &str) -> Value {
    json::parse(&rt::testing::fixture(&format!("gpt-image/fixtures/{name}"))).unwrap()
}

/// `{ status, headers?, body }` as the endpoint's answer.
fn respond(answer: &Value) -> Response {
    let mut headers = HttpHeaders::from([("content-type", "application/json")]);
    for (name, value) in answer["headers"].as_object().into_iter().flatten() {
        headers.set(name, value.as_str().unwrap());
    }
    let init = ResponseInit { status: answer["status"].as_u64().unwrap() as u16, headers: headers.into(), ..Default::default() };
    Response::new(json::stringify(&answer["body"]), init).unwrap()
}

fn ok() -> Value {
    fixture("generations-200.json")
}
fn usage_limit(resets_at: i64) -> Value {
    let error = json!({ "type": "usage_limit_reached", "message": "The usage limit has been reached", "plan_type": "plus", "resets_at": resets_at });
    json!({ "status": 429, "body": { "error": error } })
}

#[derive(Clone)]
struct AccountSpec {
    id: &'static str,
    plan: &'static str,
    needs_reauth: bool,
    /// Token life left, ms.
    life: i64,
}
fn account(id: &'static str) -> AccountSpec {
    AccountSpec { id, plan: "plus", needs_reauth: false, life: 6 * HOUR }
}
impl AccountSpec {
    fn plan(self, plan: &'static str) -> Self {
        Self { plan, ..self }
    }
    fn needs_reauth(self) -> Self {
        Self { needs_reauth: true, ..self }
    }
    fn life(self, life: i64) -> Self {
        Self { life, ..self }
    }
    /// A token whose claim names the time `at`, however odd.
    fn expires_at(self, at: i64) -> Self {
        self.life(at.wrapping_sub(start_of_tests()))
    }
}

struct Port {
    /// With each token's version.
    records: RefCell<IndexMap<&'static str, (AccountSpec, i64)>>,
    accounts: RefCell<Vec<AgentAccount>>,
    refresh: AccountRefreshOutcome,
    refresh_calls: RefCell<Vec<(ManagedAgent, String, bool)>>,
    flagged: RefCell<Vec<String>>,
    events: Emitter<()>,
}
#[async_trait(?Send)]
impl GptImageAccountsPort for Port {
    fn list(&self) -> Vec<AgentAccount> {
        self.accounts.borrow().clone()
    }
    async fn codex_login(&self, id: &str) -> Result<Option<CodexLogin>> {
        Ok(self.records.borrow().get(id).map(|(record, version)| CodexLogin {
            access_token: format!("token-{id}-v{version}"),
            chatgpt_account_id: Some(format!("workspace-{id}")),
            expires_at: Some(start_of_tests().wrapping_add(record.life)),
            plan: Some(record.plan.to_owned()),
        }))
    }
    async fn refresh_now(&self, agent: ManagedAgent, id: &str, options: RefreshNowOptions) -> Result<AccountRefreshOutcome> {
        self.refresh_calls.borrow_mut().push((agent, id.to_owned(), options.allow_held));
        if self.refresh == AccountRefreshOutcome::Refreshed {
            let mut records = self.records.borrow_mut();
            let (record, version) = records.get_mut(id).unwrap();
            *version += 1;
            record.life = 6 * HOUR;
        }
        Ok(self.refresh)
    }
    async fn mark_needs_reauth(&self, id: &str, value: bool) -> Result<()> {
        if value {
            self.flagged.borrow_mut().push(id.to_owned());
        }
        if let Some(account) = self.accounts.borrow_mut().iter_mut().find(|account| account.id == id) {
            account.needs_reauth = value;
        }
        Ok(())
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Option<Subscription> {
        Some(self.events.on(move |()| listener()))
    }
}

struct Plugins {
    settings: RefCell<Map<String, Value>>,
    enabled: Cell<bool>,
    events: Emitter<()>,
}
#[async_trait(?Send)]
impl PluginSettingsHost for Plugins {
    fn is_enabled(&self, id: PluginId) -> bool {
        id == PluginId::GptImage && self.enabled.get()
    }
    fn plugin_settings(&self, _id: PluginId) -> Option<Value> {
        Some(Value::Object(self.settings.borrow().clone()))
    }
    async fn update_plugin_settings(&self, id: PluginId, patch: IndexMap<String, Option<Value>>) -> Result<Value> {
        self.settings.borrow_mut().extend(patch.into_iter().filter_map(|(key, value)| Some((key, value?))));
        Ok(self.plugin_settings(id).unwrap())
    }
    fn on_changed(&self, listener: Rc<dyn Fn()>) -> Subscription {
        self.events.on(move |()| listener())
    }
}

struct SentRequest {
    url: String,
    headers: HashMapOf,
    body: Value,
}
type HashMapOf = std::collections::HashMap<String, String>;

/// `(token, attempt)`.
type Answer = Rc<dyn Fn(&str, usize) -> Response>;

struct Harness {
    service: Rc<GptImageService>,
    port: Rc<Port>,
    plugins: Rc<Plugins>,
    requests: Rc<RefCell<Vec<SentRequest>>>,
    sleeps: Rc<RefCell<Vec<i64>>>,
    answer: Rc<RefCell<Answer>>,
}
struct Options {
    enabled: bool,
    settings: Value,
    refresh: AccountRefreshOutcome,
}
impl Default for Options {
    fn default() -> Self {
        Self { enabled: true, settings: json!({}), refresh: AccountRefreshOutcome::Refreshed }
    }
}

async fn harness_with<const N: usize>(specs: [AccountSpec; N], options: Options) -> Harness {
    let accounts = specs.iter().map(|spec| AgentAccount {
        id: spec.id.into(),
        agent: AgentAccountAgent::Codex,
        label: format!("{}@example.invalid", spec.id),
        email: Some(format!("{}@example.invalid", spec.id)),
        needs_reauth: spec.needs_reauth,
        ..Default::default()
    });
    let port = Rc::new(Port {
        accounts: RefCell::new(accounts.collect()),
        records: RefCell::new(specs.into_iter().map(|spec| (spec.id, (spec, 1))).collect()),
        refresh: options.refresh,
        refresh_calls: RefCell::default(),
        flagged: RefCell::default(),
        events: Emitter::new(),
    });
    let settings = RefCell::new(options.settings.as_object().unwrap().clone());
    let plugins = Rc::new(Plugins { settings, enabled: Cell::new(options.enabled), events: Emitter::new() });
    let requests = Rc::<RefCell<Vec<SentRequest>>>::default();
    let answer: Rc<RefCell<Answer>> = Rc::new(RefCell::new(Rc::new(|_, _| respond(&ok()))));
    let (sent, answers) = (requests.clone(), answer.clone());
    let fetch = fetch_fn(move |url, init| {
        let headers = rt::fetch::Headers::new(init.headers.clone()).unwrap();
        let headers: HashMapOf = headers.iter().map(|(name, value)| (name.to_lowercase(), value.to_owned())).collect();
        let token = headers["authorization"].trim_start_matches("Bearer ").to_owned();
        sent.borrow_mut().push(SentRequest { url, headers, body: init.body.json().unwrap() });
        let (answer, attempt) = (answers.borrow().clone(), sent.borrow().len());
        async move { Ok(answer(&token, attempt)) }
    });
    let sleeps = Rc::<RefCell<Vec<i64>>>::default();
    let slept = sleeps.clone();
    let service = GptImageService::new(GptImageServiceDeps {
        fetch: Some(fetch),
        now: Some(Rc::new(start_of_tests)),
        sleep: Some(Rc::new(move |ms, _signal| {
            slept.borrow_mut().push(ms);
            Box::pin(async { Ok(()) })
        })),
        ..GptImageServiceDeps::new(plugins.clone(), port.clone(), Rc::new(|| "/nonexistent".to_owned()))
    });
    service.start().await;
    Harness { service, port, plugins, requests, sleeps, answer }
}
async fn harness<const N: usize>(specs: [AccountSpec; N]) -> Harness {
    harness_with(specs, Options::default()).await
}
impl Harness {
    fn answer(&self, answer: impl Fn(&str, usize) -> Response + 'static) {
        *self.answer.borrow_mut() = Rc::new(answer);
    }
    fn set_enabled(&self, value: bool) {
        self.plugins.enabled.set(value);
        self.plugins.events.emit(&());
    }
    fn authorizations(&self) -> Vec<String> {
        self.requests.borrow().iter().map(|request| request.headers["authorization"].clone()).collect()
    }
    async fn generate(&self, input: GptImageToolInput) -> Result<GptImageToolResult> {
        self.service.generate(input, AbortSignal::never()).await
    }
    async fn refusal(&self) -> GptImageError {
        let error = self.generate(input()).await.expect_err("expected a refusal");
        error.downcast_ref::<GptImageError>().unwrap_or_else(|| panic!("{error:?}")).clone()
    }
    async fn refused_as(&self, code: GptImageErrorCode) -> GptImageError {
        let refused = self.refusal().await;
        assert_eq!(refused.code, code, "{}", refused.message);
        refused
    }
}

fn input() -> GptImageToolInput {
    GptImageToolInput { prompt: "a red apple".into(), ..Default::default() }
}

/// auto uses the first account in Settings order that is signed in and not on Free
#[rt::test]
async fn auto_uses_the_first_account_that_is_signed_in_and_not_on_free() {
    let h = harness([account("a").needs_reauth(), account("b").plan("free"), account("c"), account("d").plan("pro")]).await;
    let made = h.generate(input()).await.unwrap();
    assert_eq!(made.account, "c@example.invalid");
    assert_eq!(h.authorizations(), ["Bearer token-c-v1"]);
    assert_eq!(h.requests.borrow()[0].headers["chatgpt-account-id"], "workspace-c");
    assert!(!format!("{made:?}").contains("token-c"), "the result never carries the token");
}

/// auto fails over once on a used-up limit; a pinned account never does, and says when it resets
#[rt::test]
async fn auto_fails_over_once_on_a_used_up_limit_and_a_pinned_account_never_does() {
    let resets_at = start_of_tests() / 1000 + 3600;
    let h = harness([account("a"), account("b"), account("c")]).await;
    h.answer(move |token, _| respond(&if token.starts_with("token-a") { usage_limit(resets_at) } else { ok() }));
    assert_eq!(h.generate(input()).await.unwrap().account, "b@example.invalid");

    h.requests.borrow_mut().clear();
    h.answer(move |token, _| respond(&if token.starts_with("token-c") { ok() } else { usage_limit(resets_at) }));
    h.refused_as(GptImageErrorCode::GptImageQuota).await;
    assert_eq!(h.authorizations(), ["Bearer token-a-v1", "Bearer token-b-v1"], "one failover only");

    let pinned = harness_with([account("a"), account("b")], Options { settings: json!({ "account": "a" }), ..Default::default() }).await;
    pinned.answer(move |_, _| respond(&usage_limit(resets_at)));
    let error = pinned.refused_as(GptImageErrorCode::GptImageQuota).await;
    let at = Date::from_ms(resets_at * 1000).to_iso_string().unwrap();
    assert!(error.message.contains(&at[..16]), "{}", error.message);
    assert_eq!(pinned.requests.borrow().len(), 1, "a pinned account is never swapped");
}

/// no eligible account, or a pinned one that needs signing in or is on Free: refused before any request
#[rt::test]
async fn no_eligible_account_or_a_blocked_pinned_one_is_refused_before_any_request() {
    let none = harness([account("a").needs_reauth()]).await;
    assert!(!none.service.tools_available());
    none.refused_as(GptImageErrorCode::GptImageNoAccount).await;
    let free = harness([account("a").plan("free")]).await;
    free.refused_as(GptImageErrorCode::GptImageFreePlan).await;
    let pinned = harness_with([account("a").needs_reauth(), account("b")], Options { settings: json!({ "account": "a" }), ..Default::default() }).await;
    let error = pinned.refused_as(GptImageErrorCode::GptImageNeedsSignIn).await;
    assert!(error.message.contains("a@example.invalid needs signing in again"), "{}", error.message);
    let off = harness_with([account("a")], Options { enabled: false, ..Default::default() }).await;
    off.refused_as(GptImageErrorCode::GptImageDisabled).await;
    for h in [none, free, pinned, off] {
        assert!(h.requests.borrow().is_empty());
    }
}

/// a token near expiry is renewed through refreshNow only; nothing but the image endpoint is called
#[rt::test]
async fn a_token_near_expiry_is_renewed_through_refresh_now_only() {
    let h = harness([account("a").life(5 * 60_000)]).await;
    h.generate(input()).await.unwrap();
    assert_eq!(*h.port.refresh_calls.borrow(), [(ManagedAgent::Codex, "a".to_owned(), true)]);
    assert_eq!(h.authorizations(), ["Bearer token-a-v2"]);
    for request in h.requests.borrow().iter() {
        assert!(request.url.starts_with(&format!("{CHATGPT_IMAGES_URL}/")), "{}", request.url);
        assert!(!json::stringify(&request.body).contains("refresh"));
    }
}

/// a token that names a time before any date is due for renewal, and is not used when nothing renews it
#[rt::test]
async fn a_token_with_an_absurd_expiry_is_due_for_renewal() {
    let h = harness([account("a").expires_at(i64::MIN)]).await;
    h.generate(input()).await.unwrap();
    assert_eq!(h.authorizations(), ["Bearer token-a-v2"]);

    let held = harness_with([account("a").expires_at(i64::MIN)], Options { refresh: AccountRefreshOutcome::Held, ..Default::default() }).await;
    held.refused_as(GptImageErrorCode::GptImageUnavailable).await;
    assert!(held.requests.borrow().is_empty());
}

/// a refused token is renewed once; refused again, the account is flagged as needing sign-in (401 fixture)
#[rt::test]
async fn a_refused_token_is_renewed_once_and_refused_again_the_account_is_flagged() {
    let h = harness([account("a")]).await;
    h.answer(|_, _| respond(&fixture("error-401-invalid-token.json")));
    h.refused_as(GptImageErrorCode::GptImageNeedsSignIn).await;
    assert_eq!(h.authorizations(), ["Bearer token-a-v1", "Bearer token-a-v2"]);
    assert_eq!(h.port.refresh_calls.borrow().len(), 1);
    assert_eq!(*h.port.flagged.borrow(), ["a"]);
    assert!(!h.service.tools_available(), "the flagged account no longer counts");

    // A renewal the sign-in service refuses: flagged, nothing more sent.
    let gone = harness_with([account("a").life(60_000)], Options { refresh: AccountRefreshOutcome::InvalidGrant, ..Default::default() }).await;
    gone.refused_as(GptImageErrorCode::GptImageNeedsSignIn).await;
    assert!(gone.requests.borrow().is_empty());
}

/// a renewal a live chat holds, or one with nothing to renew now, never flags the account: its token while it works, else try again
#[rt::test]
async fn a_renewal_that_is_held_or_unavailable_never_flags_the_account() {
    for refresh in [AccountRefreshOutcome::Held, AccountRefreshOutcome::Unavailable] {
        let options = || Options { refresh, ..Default::default() };
        // Due for renewal but still good: the current token is used.
        let due = harness_with([account("a").life(5 * 60_000)], options()).await;
        due.generate(input()).await.unwrap();
        assert_eq!(due.authorizations(), ["Bearer token-a-v1"], "{refresh:?}");

        // About to expire, or refused by the endpoint: a passing refusal, nothing sent with it.
        let expiring = harness_with([account("a").life(60_000)], options()).await;
        expiring.refused_as(GptImageErrorCode::GptImageUnavailable).await;
        assert!(expiring.requests.borrow().is_empty());
        let refused = harness_with([account("a")], options()).await;
        refused.answer(|_, _| respond(&fixture("error-401-invalid-token.json")));
        refused.refused_as(GptImageErrorCode::GptImageUnavailable).await;

        for h in [due, expiring, refused] {
            assert!(h.port.flagged.borrow().is_empty(), "{refresh:?}");
            assert!(h.service.tools_available(), "{refresh:?}");
        }
    }
}

/// an image answer that breaks off is not asked for again: the plan already paid for it
#[rt::test]
async fn an_image_answer_that_breaks_off_is_not_asked_for_again() {
    let h = harness([account("a")]).await;
    h.answer(|_, _| {
        let source = rt::fetch::UnderlyingSource::new().start(|controller| {
            controller.enqueue(&br#"{"data":[{"b64_json":"iVBOR"#[..]).unwrap();
            controller.error(Error::new("socket hang up"));
        });
        let init = ResponseInit { headers: HttpHeaders::from([("content-type", "application/json")]).into(), ..Default::default() };
        Response::new(ReadableStream::new(source), init).unwrap()
    });
    h.refused_as(GptImageErrorCode::GptImageUnavailable).await;
    assert_eq!(h.requests.borrow().len(), 1);
}

/// upstream refusals map to plain errors; only passing failures are retried
#[rt::test]
async fn upstream_refusals_map_to_plain_errors_and_only_passing_failures_are_retried() {
    let h = harness([account("a")]).await;
    h.answer(|_, _| respond(&fixture("error-400-invalid-image.json")));
    let invalid = h.refused_as(GptImageErrorCode::GptImageInvalid).await;
    assert!(invalid.message.contains("Invalid image data"), "{}", invalid.message);
    assert_eq!(h.requests.borrow().len(), 1);

    h.requests.borrow_mut().clear();
    h.answer(|_, _| {
        let error = json!({ "message": "Your request was rejected by the safety system.", "type": "image_generation_user_error", "code": "moderation_blocked" });
        respond(&json!({ "status": 400, "body": { "error": error } }))
    });
    let safety = h.refused_as(GptImageErrorCode::GptImageRefused).await;
    assert!(safety.message.contains("safety system"), "{}", safety.message);
    assert_eq!(h.requests.borrow().len(), 1, "a safety refusal is not retried");

    h.requests.borrow_mut().clear();
    h.answer(|_, _| respond(&json!({ "status": 429, "body": { "error": { "type": "usage_not_included" } } })));
    h.refused_as(GptImageErrorCode::GptImageFreePlan).await;

    let busy = harness([account("a")]).await;
    busy.answer(|_, attempt| {
        respond(&match attempt {
            1 => json!({ "status": 429, "headers": { "retry-after": "2" }, "body": { "error": { "type": "rate_limit" } } }),
            _ => json!({ "status": 503, "body": {} }),
        })
    });
    busy.refused_as(GptImageErrorCode::GptImageUnavailable).await;
    assert_eq!(busy.requests.borrow().len() as i64, MAX_ATTEMPTS);
    assert_eq!(busy.sleeps.borrow()[0], 2_000, "Retry-After is honored");

    let far = harness([account("a")]).await;
    far.answer(|_, _| respond(&json!({ "status": 503, "headers": { "retry-after": "30.0005" }, "body": {} })));
    far.refused_as(GptImageErrorCode::GptImageUnavailable).await;
    assert_eq!(far.requests.borrow().len(), 1, "a wait past the longest one allowed, however little, is not waited for");

    let odd = harness([account("a")]).await;
    odd.answer(|_, _| respond(&json!({ "status": 200, "body": { "data": [] } })));
    odd.refused_as(GptImageErrorCode::GptImageUnexpected).await;
}

/// requests: no reference → generations; references → edits with data URLs; transparent asks for alpha
#[rt::test]
async fn requests_go_to_generations_or_with_references_to_edits() {
    let h = harness([account("a")]).await;
    let plain = h.generate(input()).await.unwrap();
    assert_eq!(h.requests.borrow()[0].url, format!("{CHATGPT_IMAGES_URL}/generations"));
    let body = json!({ "prompt": "a red apple", "model": "gpt-image-2", "background": "opaque", "quality": "auto", "size": "auto" });
    assert_eq!(h.requests.borrow()[0].body, body);
    assert_eq!((plain.mime_type, plain.width, plain.height, plain.transparent), (ChatImageMimeType::Png, Some(2), Some(2), false));
    assert_eq!(plain.name, "a-red-apple.png");

    h.answer(|_, _| respond(&fixture("generations-transparent-200.json")));
    let images = vec![GptImageToolImage { bytes: "reference-bytes".into(), mime_type: ChatImageMimeType::Webp }];
    let edited = h.generate(GptImageToolInput { prompt: "make it glass".into(), transparent: true, images, ..input() }).await.unwrap();
    let requests = h.requests.borrow();
    assert_eq!(requests[1].url, format!("{CHATGPT_IMAGES_URL}/edits"));
    let data_url = format!("data:image/webp;base64,{}", rt::base64::encode("reference-bytes"));
    assert_eq!(requests[1].body["images"], json!([{ "image_url": data_url }]));
    assert_eq!(requests[1].body["background"], "transparent");
    assert!(edited.transparent);
}

/// availability follows the plugin switch and the accounts
#[rt::test]
async fn availability_follows_the_plugin_switch_and_the_accounts() {
    let h = harness_with([account("a")], Options { enabled: false, ..Default::default() }).await;
    assert!(!h.service.tools_available());
    let flips = Rc::new(Cell::new(0));
    let count = flips.clone();
    h.service.on_tools_change(move || count.set(count.get() + 1));
    h.set_enabled(true);
    assert!(h.service.tools_available());
    let changed = Deferred::new();
    let heard = changed.clone();
    h.service.on_tools_change(move || _ = heard.resolve(()));
    h.port.accounts.borrow_mut()[0].needs_reauth = true;
    h.port.events.emit(&());
    changed.promise().await;
    assert!(!h.service.tools_available());
    assert_eq!(flips.get(), 2);
}

/// settings routes: GET lists accounts without tokens; PUT takes auto or a Codex account and a safe folder
#[rt::test]
async fn settings_routes_list_accounts_without_tokens_and_take_a_known_account_and_a_safe_folder() {
    let h = harness([account("a").plan("pro"), account("b").needs_reauth()]).await;
    let app = Fastify::new(FastifyOptions::default());
    register_gpt_image_routes(&app, GptImageRoutesDeps { service: h.service.clone(), logger: Some(rt::console::silent()) });
    let get = app.inject(Inject::get(gpt_image_routes::SETTINGS)).await.unwrap();
    let read = get.json().unwrap();
    assert_eq!(read["settings"], json!({ "account": "auto", "saveTo": { "kind": "chat" } }));
    let accounts: Vec<_> = read["accounts"].as_array().unwrap().iter().map(|account| json!([account["id"], account["plan"], account.get("blocked")])).collect();
    assert_eq!(accounts, [json!(["a", "pro", null]), json!(["b", "plus", "needs-reauth"])]);
    assert_eq!(read["activeAccountId"], "a");
    assert!(!get.body().contains("token-"));

    let put = async |payload: Value| app.inject(Inject::put(gpt_image_routes::SETTINGS).json(&payload)).await.unwrap();
    let saved = put(json!({ "account": "a", "saveTo": { "kind": "project", "folder": "public/img/" } })).await;
    assert_eq!(saved.status_code, 200);
    assert_eq!(saved.json().unwrap()["settings"], json!({ "account": "a", "saveTo": { "kind": "project", "folder": "public/img" } }));
    for payload in [
        json!({ "account": "claude-1" }),
        json!({ "account": "" }),
        json!({ "saveTo": { "kind": "project", "folder": "../out" } }),
        json!({ "saveTo": { "kind": "project", "folder": "/etc" } }),
        json!({ "saveTo": { "kind": "disk" } }),
        json!([]),
    ] {
        let refused = put(payload.clone()).await;
        assert_eq!(refused.status_code, 400, "{payload}");
        let code = refused.json().unwrap()["code"].clone();
        assert!(matches!(code.as_str(), Some("GPT_IMAGE_INVALID" | "GPT_IMAGE_UNKNOWN_ACCOUNT")), "{code}");
    }
    let kept = GptImageSettings { account: "a".into(), save_to: GptImageSaveTo::Project { folder: "public/img".into() } };
    assert_eq!(h.service.settings(), kept, "a refused PUT changes nothing");
    app.close().await.unwrap();
}
