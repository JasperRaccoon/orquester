//! Port of apps/daemon/src/agent-accounts.test.ts
use crate::agent_account_identity::agent_account_identity_test::jwt;
use crate::agent_account_paths::AgentAccountError;
use crate::agent_accounts::{
    AccountRefreshOutcome, AgentAccountsOptions, AgentAccountsService, ImportAccountIdentity, ImportAccountInput, ManagedAgent, RefreshNowOptions,
};
use indexmap::IndexSet;
use orq_api_5::api_pkg::{AgentAccount, AgentAccountsResponse, SYSTEM_ACCOUNT_ID, SetAgentAccountDefaultsRequest};
use rt::console::Logger;
use rt::fetch::{FetchOverrideGuard, Response, fetch_fn, override_fetch};
use rt::fs::{MkdirOptions, RmOptions, Stats, sync};
use rt::json::{self, Value};
use rt::path::{basename, join};
use rt::testing::{TempDir, read_json, temp_dir, write};
use rt::{Deferred, Result, date, env, promise, time};
use serde_json::json;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The shared store of this service is under `base` only once the agent home overrides are gone: a test run by an agent inherits
/// them, they name a real account's home, and each test has an environment of its own. So every service here is made without them.
fn service(base: &TempDir, now: impl Fn() -> i64 + 'static) -> Rc<AgentAccountsService> {
    service_logging(base, now, None)
}
fn service_logging(base: &TempDir, now: impl Fn() -> i64 + 'static, logger: Option<Rc<dyn Logger>>) -> Rc<AgentAccountsService> {
    for name in ["CLAUDE_CONFIG_DIR", "CODEX_HOME", "GROK_HOME"] {
        env::delete(name);
    }
    AgentAccountsService::new(AgentAccountsOptions {
        index_file: base.join("agent-accounts.json"),
        accounts_dir: base.join("agent-accounts"),
        userhome: base.path().into(),
        now: Rc::new(now),
        logger,
    })
}
/// The service as a start of the daemon on the same directory makes it.
async fn restarted(base: &TempDir) -> Rc<AgentAccountsService> {
    let svc = service(base, || 1_000);
    svc.init().await.unwrap();
    svc
}
#[derive(Default)]
struct Warnings(RefCell<Vec<String>>);
impl Logger for Warnings {
    fn warn(&self, line: &str) {
        self.0.borrow_mut().push(line.to_owned());
    }
}
/// A service on a directory of its own, which is also the daemon user's home.
async fn make_service() -> (TempDir, Rc<AgentAccountsService>) {
    let base = temp_dir("orq-accts-");
    let svc = service(&base, || 1_000);
    svc.init().await.unwrap();
    (base, svc)
}
async fn make_service_with_fetch(now: impl Fn() -> i64 + 'static, respond: impl Fn(&str) -> (u16, Value) + 'static) -> (TempDir, Rc<AgentAccountsService>, FetchOverrideGuard) {
    let fetch = answer(respond);
    let base = temp_dir("orq-fresh-");
    let svc = service(&base, now);
    svc.init().await.unwrap();
    (base, svc, fetch)
}
fn answer(respond: impl Fn(&str) -> (u16, Value) + 'static) -> FetchOverrideGuard {
    override_fetch(fetch_fn(move |url, _| {
        let (status, body) = respond(&url);
        async move { Response::from_json(&body, status) }
    }))
}
/// Always this answer, and how many times it was asked for.
fn counted(status: u16, body: Value) -> (Rc<Cell<usize>>, impl Fn(&str) -> (u16, Value)) {
    let called = Rc::new(Cell::new(0));
    let count = called.clone();
    (called, move |_: &str| {
        count.set(count.get() + 1);
        (status, body.clone())
    })
}

async fn try_import(svc: &AgentAccountsService, content: &Value, label: Option<&str>) -> Result<AgentAccount> {
    let input = ImportAccountInput { content: Some(content.to_string()), from: None, label: label.map(str::to_owned) };
    svc.import_account(input, ImportAccountIdentity::default()).await
}
async fn import(svc: &AgentAccountsService, content: &Value, label: &str) -> AgentAccount {
    try_import(svc, content, Some(label)).await.unwrap()
}
async fn import_unlabelled(svc: &AgentAccountsService, content: &Value) -> AgentAccount {
    try_import(svc, content, None).await.unwrap()
}
fn claude_blob(access_token: &str) -> Value {
    json!({ "claudeAiOauth": { "accessToken": access_token } })
}
fn codex_blob(access_exp_sec: i64) -> Value {
    json!({ "tokens": {
        "access_token": jwt(json!({ "exp": access_exp_sec })),
        "refresh_token": "OLDR",
        "account_id": "acc1",
        "id_token": jwt(json!({ "email": "c@x.com" }))
    } })
}

fn text(path: &str) -> String {
    sync::read_file_to_string(path).unwrap_or_else(|error| panic!("{error}"))
}
fn mkdirs(path: &str) {
    sync::mkdir(path, MkdirOptions::RECURSIVE).unwrap();
}
fn stat(path: &str) -> Stats {
    sync::stat(path).unwrap()
}
fn is_link(path: &str) -> bool {
    sync::lstat(path).unwrap().is_symbolic_link()
}
fn sorted(mut names: Vec<String>) -> Vec<String> {
    names.sort_unstable();
    names
}
fn missing(path: &str) -> bool {
    sync::lstat(path).unwrap_err().code() == Some("ENOENT")
}
fn ids(ids: &[&str]) -> IndexSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}
/// Imported homes hold the credential under these names.
fn credentials(svc: &AgentAccountsService, agent: &str, id: &str) -> String {
    join(&[&svc.home_path(agent, id), if agent == "claude" { ".credentials.json" } else { "auth.json" }])
}

/// import a codex blob derives identity and writes a 0700 home + marker
#[rt::test]
async fn a_codex_import_writes_its_home() {
    let (_base, svc) = make_service().await;
    let blob = json!({ "tokens": { "access_token": "a", "account_id": "acc1", "id_token": jwt(json!({ "email": "c@x.com" })) } });
    let acct = import_unlabelled(&svc, &blob).await;
    assert_eq!((acct.agent.as_str(), acct.email.as_deref(), acct.label.as_str()), ("codex", Some("c@x.com"), "c@x.com"));
    let home = svc.home_path("codex", &acct.id);
    assert_eq!(read_json(&join(&[&home, "auth.json"]))["tokens"]["access_token"], "a");
    assert_eq!(text(&join(&[&home, ".orq-account"])).trim(), acct.id);
    assert_eq!(stat(&home).mode & 0o777, 0o700);
}

/// import claude requires a label and stores subscriptionType as plan
#[rt::test]
async fn a_claude_import_requires_a_label() {
    let (_base, svc) = make_service().await;
    let blob = json!({ "claudeAiOauth": { "accessToken": "t", "refreshToken": "r", "subscriptionType": "max" } });
    let error = try_import(&svc, &blob, None).await.unwrap_err();
    assert!(error.message().to_lowercase().contains("label"), "{error}");
    let acct = import(&svc, &blob, "Work").await;
    assert_eq!((acct.agent.as_str(), acct.label.as_str(), acct.plan.as_deref()), ("claude", "Work", Some("max")));
    assert_eq!(read_json(&credentials(&svc, "claude", &acct.id))["claudeAiOauth"]["refreshToken"], "r");
}

/// import claude rejects a blob with empty OAuth tokens
#[rt::test]
async fn a_claude_import_needs_a_token() {
    let (_base, svc) = make_service().await;
    let cleared = json!({ "claudeAiOauth": {
        "accessToken": "",
        "refreshToken": "",
        "expiresAt": 0,
        "refreshTokenExpiresAt": 1_791_749_244_038_i64,
        "scopes": ["user:inference"],
        "subscriptionType": "max",
        "rateLimitTier": "default_claude_max_20x"
    } });
    for content in [cleared, json!({ "claudeAiOauth": {} }), json!({ "claudeAiOauth": { "accessToken": 1, "refreshToken": null } })] {
        let error = try_import(&svc, &content, Some("Work")).await.unwrap_err();
        assert!(error.is::<AgentAccountError>() && error.message().contains("contains no OAuth tokens"), "{error}");
    }
    assert_eq!(svc.list().accounts, []);
}

/// import claude accepts a refresh-token-only blob
#[rt::test]
async fn a_claude_import_takes_a_refresh_token_alone() {
    let (_base, svc) = make_service().await;
    let blob = json!({ "claudeAiOauth": { "accessToken": "", "refreshToken": "r", "expiresAt": 0 } });
    let acct = import(&svc, &blob, "Work").await;
    assert_eq!(acct.agent.as_str(), "claude");
    assert_eq!(read_json(&credentials(&svc, "claude", &acct.id))["claudeAiOauth"]["refreshToken"], "r");
}

/// resolveLaunchEnv selects Claude/Codex homes and unsets competing API credentials
#[rt::test]
async fn a_launch_selects_the_home_and_unsets_api_keys() {
    let (_base, svc) = make_service().await;
    let claude = import(&svc, &claude_blob("t"), "L").await;
    let launch = svc.resolve_launch_env("claude", Some(&claude.id)).await.unwrap().unwrap();
    assert_eq!(launch.env["CLAUDE_CONFIG_DIR"], svc.home_path("claude", &claude.id));
    assert_eq!(launch.unset.unwrap(), ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"]);
    let codex = import_unlabelled(&svc, &json!({ "tokens": { "access_token": "a", "id_token": jwt(json!({ "email": "z@z.com" })) } })).await;
    let launch = svc.resolve_launch_env("codex", Some(&codex.id)).await.unwrap().unwrap();
    assert_eq!(launch.env["CODEX_HOME"], svc.home_path("codex", &codex.id));
    assert_eq!(launch.unset.unwrap(), ["OPENAI_API_KEY"]);
}

/// resolveLaunchEnv returns the EFFECTIVE account id (explicit and default)
#[rt::test]
async fn a_launch_reports_the_effective_account() {
    let (_base, svc) = make_service().await;
    let a = import(&svc, &claude_blob("t"), "A").await;
    let b = import(&svc, &claude_blob("u"), "B").await;
    // Explicit selection reports itself.
    assert_eq!(svc.resolve_launch_env("claude", Some(&b.id)).await.unwrap().unwrap().account_id, b.id);
    // No explicit id: resolves to (and reports) the per-agent default, so the session is recorded under the account it actually uses.
    // The live ids then have it and the refresher won't rotate its live token.
    assert_eq!(svc.list().defaults.claude.as_ref(), Some(&a.id));
    let launch = svc.resolve_launch_env("claude", None).await.unwrap().unwrap();
    assert_eq!(launch.account_id, a.id);
    assert_eq!(launch.env["CLAUDE_CONFIG_DIR"], svc.home_path("claude", &a.id));
}

/// resolveLaunchEnv honors the SYSTEM_ACCOUNT_ID sentinel over a default
#[rt::test]
async fn a_system_launch_bypasses_the_default() {
    let (_base, svc) = make_service().await;
    import(&svc, &claude_blob("t"), "L").await;
    // A default exists, but an explicit System launch must bypass it ($HOME).
    assert_eq!(svc.resolve_launch_env("claude", Some(SYSTEM_ACCOUNT_ID)).await.unwrap(), None);
    assert_eq!(svc.resolve_launch_env("gemini", None).await.unwrap(), None, "an agent without managed accounts uses System");
}

/// remove deletes the home and clears it from defaults
#[rt::test]
async fn a_removed_account_leaves_nothing() {
    let (_base, svc) = make_service().await;
    let acct = import_unlabelled(&svc, &json!({ "tokens": { "access_token": "a", "id_token": jwt(json!({ "email": "d@d.com" })) } })).await;
    svc.remove_account(&acct.id).await.unwrap();
    assert_eq!(svc.list().accounts, []);
    assert_eq!(svc.list().defaults.codex, None);
    assert!(missing(&svc.home_path("codex", &acct.id)));
}

/// setDefaults refuses the whole patch when one of its ids is unknown
#[rt::test]
async fn a_refused_defaults_patch_changes_nothing() {
    let (_base, svc) = make_service().await;
    let a = import(&svc, &claude_blob("t"), "A").await;
    let b = import(&svc, &claude_blob("u"), "B").await;
    let patch = SetAgentAccountDefaultsRequest { claude: Some(Some(b.id)), codex: Some(Some("unknown".into())), ..Default::default() };
    let error = svc.set_defaults(patch).await.unwrap_err();
    assert!(error.message().contains("No codex account with id unknown"), "{error}");
    assert_eq!(svc.list().defaults.claude, Some(a.id));
}

/// an accounts index that is not JSON is moved aside, and the sweep removes no account home it named
#[rt::test]
async fn a_corrupt_index_costs_no_account_home() {
    let (base, svc) = make_service().await;
    let acct = import(&svc, &claude_blob("t"), "Work").await;
    let index = base.join("agent-accounts.json");
    let whole = text(&index);
    write(&index, &whole[..whole.len() - 20]);

    let warnings = Rc::new(Warnings::default());
    let next = service_logging(&base, || 1_000, Some(warnings.clone()));
    next.init().await.unwrap();
    assert_eq!(next.list().accounts, []);
    assert_eq!(next.prune_orphan_homes(&ids(&[])).await, Vec::<String>::new());
    stat(&credentials(&next, "claude", &acct.id));
    let aside = sync::readdir(base.path()).unwrap().into_iter().find(|name| name.starts_with("agent-accounts.json.corrupt-")).unwrap();
    assert!(warnings.0.borrow().iter().any(|line| line.contains(&aside)), "{:?}", warnings.0.borrow());
    assert!(text(&base.join(&aside)).contains("\"Work\""));

    // Nor once a new sign-in has saved an index without it.
    import(&next, &claude_blob("u"), "Again").await;
    let later = restarted(&base).await;
    assert_eq!(later.prune_orphan_homes(&ids(&[])).await, Vec::<String>::new());
    stat(&credentials(&later, "claude", &acct.id));
}

/// an account record this version cannot use neither hides the others nor is lost on the next save
#[rt::test]
async fn an_unusable_record_is_kept() {
    let (base, svc) = make_service().await;
    let acct = import(&svc, &claude_blob("t"), "Work").await;
    let index = base.join("agent-accounts.json");
    let mut file = read_json(&index);
    let newer = json!({ "id": "n1", "agent": "newer", "label": "N", "createdAt": "t", "importedAt": "t", "region": "eu" });
    file["accounts"].as_array_mut().unwrap().insert(0, newer.clone());
    write(&index, file.to_string());

    let next = restarted(&base).await;
    assert_eq!(next.list().accounts.iter().map(|account| &account.id).collect::<Vec<_>>(), [&acct.id]);
    assert_eq!(next.list().defaults.claude, Some(acct.id));
    next.set_defaults(SetAgentAccountDefaultsRequest { claude: Some(None), ..Default::default() }).await.unwrap();
    let saved = read_json(&index);
    let saved = saved["accounts"].as_array().unwrap();
    assert_eq!((saved.len(), saved.contains(&newer)), (2, true));
}

/// what a newer version stored in a usable record, the defaults or the index survives a save, and no answer shows it
#[rt::test]
async fn unknown_fields_survive_a_save() {
    let (base, svc) = make_service().await;
    import(&svc, &claude_blob("t"), "Work").await;
    let index = base.join("agent-accounts.json");
    let mut file = read_json(&index);
    file["theme"] = "x-top".into();
    file["accounts"][0]["region"] = "x-region".into();
    file["defaults"]["newer"] = "x-default".into();
    write(&index, file.to_string());

    let next = restarted(&base).await;
    let answer = next.set_defaults(SetAgentAccountDefaultsRequest { claude: Some(None), ..Default::default() }).await.unwrap();
    assert!(!json::to_value(&answer).to_string().contains("x-"));
    file["defaults"]["claude"] = Value::Null;
    assert_eq!(read_json(&index), file);
}

/// an accounts index that cannot be read refuses changes instead of being replaced
#[rt::test]
async fn an_unreadable_index_is_not_replaced() {
    let (base, _svc) = make_service().await;
    mkdirs(&base.join("agent-accounts.json")); // reading it fails with EISDIR, whoever runs the test
    let svc = restarted(&base).await;
    let error = try_import(&svc, &claude_blob("t"), Some("Work")).await.unwrap_err();
    assert!(error.is::<AgentAccountError>() && error.message().contains("could not be read (EISDIR)"), "{error}");
    assert_eq!(sync::readdir(&base.join("agent-accounts")).unwrap(), Vec::<String>::new(), "no home without a record");
}

/// index and API responses carry no token material
#[rt::test]
async fn no_token_in_the_index_or_the_list() {
    let (base, svc) = make_service().await;
    import(&svc, &claude_blob("SECRET"), "L").await;
    assert!(!text(&base.join("agent-accounts.json")).contains("SECRET"));
    assert!(!json::to_value(&svc.list()).to_string().contains("SECRET"));
}

/// ensureFreshForUsage refreshes an idle Codex account whose token is expiring
#[rt::test]
async fn an_expiring_idle_codex_account_is_refreshed() {
    let now = 1_000_000;
    let fresh = jwt(json!({ "email": "fresh@x.com" }));
    let (called, respond) = counted(200, json!({ "access_token": "NEW", "refresh_token": "NEWR", "id_token": fresh }));
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let acct = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    let file = credentials(&svc, "codex", &acct.id);
    let before = stat(&file);
    svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &ids(&[])).await.unwrap();
    assert_eq!(called.get(), 1);
    // Replaced by rename: a running host Codex reloads auth.json before refreshing (never a torn read).
    let after = stat(&file);
    assert_ne!(after.ino, before.ino, "a new file renamed over the old one");
    assert_eq!(after.mode & 0o777, 0o600);
    // `account_id` is preserved.
    assert_eq!(read_json(&file)["tokens"], json!({ "access_token": "NEW", "refresh_token": "NEWR", "id_token": fresh, "account_id": "acc1" }));
}

/// an empty or missing refresh token is never posted: Claude, Codex and Grok accounts are unavailable to refresh
#[rt::test]
async fn an_empty_refresh_token_is_never_posted() {
    let now = 1_000_000;
    let (called, respond) = counted(400, json!({ "error": "invalid_grant" }));
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let access = jwt(json!({ "exp": (now + 60_000) / 1000 }));
    let id_token = jwt(json!({ "email": "c@x.com" }));
    let grok = json!({ "https://auth.x.ai::client": { "key": "k", "expires_at": date::iso(now + 60_000), "email": "g@x.com" } });
    let accounts = [
        import_unlabelled(&svc, &json!({ "tokens": { "access_token": access, "refresh_token": "", "account_id": "acc1", "id_token": id_token } })).await,
        import(&svc, &json!({ "tokens": { "access_token": access, "account_id": "acc2" } }), "No refresh").await,
        import(&svc, &json!({ "claudeAiOauth": { "accessToken": "t", "refreshToken": "", "expiresAt": now + 60_000 } }), "Claude").await,
        import(&svc, &json!({ "claudeAiOauth": { "accessToken": "t", "expiresAt": now + 60_000 } }), "Claude 2").await,
        import_unlabelled(&svc, &grok).await,
    ];
    for account in &accounts {
        let agent = ManagedAgent::from_name(account.agent.as_str()).unwrap();
        let outcome = svc.refresh_now(agent, &account.id, RefreshNowOptions::default()).await.unwrap();
        assert_eq!(outcome, AccountRefreshOutcome::Unavailable, "{}", account.label);
        svc.ensure_fresh_for_usage(agent, &account.id, &ids(&[])).await.unwrap();
    }
    assert_eq!(called.get(), 0, "no token endpoint was called");
    assert!(!svc.list().accounts.iter().any(|account| account.needs_reauth), "nothing was marked for re-auth");
}

/// ensureFreshForUsage does not refresh an account with a live session
#[rt::test]
async fn a_live_account_is_not_refreshed() {
    let now = 1_000_000;
    let (called, respond) = counted(200, json!({}));
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let acct = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &ids(&[&acct.id])).await.unwrap();
    assert_eq!(called.get(), 0);
}

/// account login metadata follows CLI credential changes, including live accounts
#[rt::test]
async fn login_metadata_follows_the_credential_file() {
    const DAY: i64 = 86_400_000;
    let (base, svc) = make_service().await;
    let expiry = date::parse_ms("2026-10-19T12:00:00Z").unwrap();
    let blob = |at: i64, access: &str, refresh: &str| {
        json!({ "claudeAiOauth": { "accessToken": access, "refreshToken": refresh, "expiresAt": 1, "refreshTokenExpiresAt": at } })
    };
    let signed_in = |at: i64| blob(at, "secret", "refresh-secret");
    let account = import(&svc, &signed_in(expiry), "Work").await;
    assert_eq!(account.login_expires_at, Some(date::iso(expiry)));
    let path = credentials(&svc, "claude", &account.id);
    let events = Rc::new(RefCell::new(Vec::<AgentAccountsResponse>::new()));
    let log = events.clone();
    svc.events.on(move |payload| log.borrow_mut().push(payload.clone()));
    write(&path, signed_in(expiry + DAY).to_string());
    svc.ensure_fresh_for_usage(ManagedAgent::Claude, &account.id, &ids(&[&account.id])).await.unwrap();
    assert_eq!(svc.list().accounts[0].login_expires_at, Some(date::iso(expiry + DAY)));
    assert_eq!(events.borrow().len(), 1);
    svc.refresh_login_statuses().await;
    assert_eq!(events.borrow().len(), 1, "unchanged credentials do not broadcast");
    write(&path, blob(expiry, "", "").to_string());
    svc.refresh_login_statuses().await;
    assert!(svc.list().accounts[0].needs_reauth);
    write(&path, signed_in(expiry + 2 * DAY).to_string());
    svc.init().await.unwrap();
    assert!(!svc.list().accounts[0].needs_reauth);
    assert_eq!(svc.list().accounts[0].login_expires_at, Some(date::iso(expiry + 2 * DAY)));
    assert!(!json::to_value(&*events.borrow()).to_string().contains("secret"));
    assert!(!text(&base.join("agent-accounts.json")).contains("secret"));
}

/// ensureFreshForUsage skips a token that is not near expiry
#[rt::test]
async fn a_token_far_from_expiry_is_left_alone() {
    let now = 1_000_000;
    let (called, respond) = counted(200, json!({}));
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let acct = import_unlabelled(&svc, &codex_blob((now + 60 * 60_000) / 1000)).await;
    svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &ids(&[])).await.unwrap();
    assert_eq!(called.get(), 0);
}

/// an account the retired model proxy owned is refreshed by the account service again
#[rt::test]
async fn a_once_proxy_owned_account_is_refreshed() {
    let now = 1_000_000;
    let answer = json!({ "access_token": "NEW", "refresh_token": "NEWR", "id_token": jwt(json!({ "email": "c@x.com" })) });
    let (base, first, _fetch) = make_service_with_fetch(move || now, move |_| (200, answer.clone())).await;
    let acct = import_unlabelled(&first, &codex_blob((now + 60_000) / 1000)).await;
    let index_file = base.join("agent-accounts.json");
    let mut index = read_json(&index_file);
    index["accounts"][0]["proxyOwned"] = json!(true);
    write(&index_file, index.to_string());
    let svc = service(&base, move || now);
    svc.init().await.unwrap();
    svc.ensure_fresh_for_usage(ManagedAgent::Codex, &acct.id, &ids(&[])).await.unwrap();
    let tokens = &read_json(&credentials(&svc, "codex", &acct.id))["tokens"];
    assert_eq!((&tokens["access_token"], &tokens["refresh_token"], &tokens["account_id"]), (&json!("NEW"), &json!("NEWR"), &json!("acc1")));
}

/// A daemon user's home as `prepare` leaves it, and its service.
async fn home_service(prefix: &str, prepare: impl FnOnce(&TempDir)) -> (TempDir, Rc<AgentAccountsService>) {
    let base = temp_dir(prefix);
    prepare(&base);
    let svc = service(&base, || 1);
    svc.init().await.unwrap();
    (base, svc)
}
fn z_codex_blob() -> Value {
    json!({ "tokens": { "access_token": "a", "id_token": jwt(json!({ "email": "z@z" })) } })
}

/// resolveLaunchEnv seeds a Claude home: onboarding, mcps, stripped identity, symlinked skills/plugins
#[rt::test]
async fn a_claude_home_is_seeded() {
    let (_base, svc) = home_service("orq-seed-", |base| {
        let system = json!({
            "oauthAccount": { "emailAddress": "sys@x" }, "userID": "u1", "mcpServers": { "foo": { "command": "x" } },
            "hasCompletedOnboarding": false, "tipsHistory": { "a": 1 }
        });
        base.write(".claude.json", system.to_string());
        mkdirs(&base.join(".claude/skills"));
        mkdirs(&base.join(".claude/plugins"));
    })
    .await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    let home = svc.home_path("claude", &acct.id);
    let seeded = read_json(&join(&[&home, ".claude.json"]));
    assert_eq!(seeded["hasCompletedOnboarding"], true);
    assert_eq!(seeded["mcpServers"], json!({ "foo": { "command": "x" } }));
    assert_eq!((seeded.get("oauthAccount"), seeded.get("userID")), (None, None));
    assert_eq!(seeded["tipsHistory"], json!({ "a": 1 }));
    assert!(is_link(&join(&[&home, "skills"])));
    assert!(is_link(&join(&[&home, "plugins"])));
}

/// Claude re-sync refreshes mcpServers but preserves the account's own identity
#[rt::test]
async fn a_claude_resync_keeps_the_identity() {
    let system = |servers: Value| json!({ "mcpServers": servers, "hasCompletedOnboarding": false }).to_string();
    let (base, svc) = home_service("orq-seed2-", |base| {
        mkdirs(&base.join(".claude"));
        base.write(".claude.json", system(json!({ "foo": {} })));
    })
    .await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let file = join(&[&svc.home_path("claude", &acct.id), ".claude.json"]);
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    let mut seeded = read_json(&file);
    seeded["oauthAccount"] = json!({ "emailAddress": "acct@x" }); // claude bound its own identity
    write(&file, seeded.to_string());
    base.write(".claude.json", system(json!({ "foo": {}, "bar": {} }))); // system added an MCP
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    let synced = read_json(&file);
    assert_eq!(synced["mcpServers"], json!({ "foo": {}, "bar": {} }));
    assert_eq!(synced["oauthAccount"]["emailAddress"], "acct@x");
}

/// Claude re-sync leaves an account's .claude.json that does not parse as it is, and the warning quotes none of it
#[rt::test]
async fn a_claude_resync_leaves_an_unparsable_config_as_it_is() {
    let (base, warnings) = (temp_dir("orq-seed3-"), Rc::new(Warnings::default()));
    let svc = service_logging(&base, || 1_000, Some(warnings.clone()));
    svc.init().await.unwrap();
    base.write(".claude.json", json!({ "mcpServers": {} }).to_string());
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let file = join(&[&svc.home_path("claude", &acct.id), ".claude.json"]);
    for broken in [r#"{"oauthAccount":{"emailAddress":"acct@x"},}"#, r#"["acct@x"]"#] {
        write(&file, broken);
        svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
        assert_eq!(text(&file), broken);
        assert_eq!(warnings.0.take(), [format!("{file} could not be read as a JSON object, so it was left as it is.")]);
    }
}

/// resolveLaunchEnv shares Claude settings.json (symlink, replaces a stale real file)
#[rt::test]
async fn claude_settings_are_shared() {
    let (_base, svc) = home_service("orq-set-", |base| {
        base.write(".claude.json", json!({ "mcpServers": {} }).to_string());
        base.write(".claude/settings.json", json!({ "hooks": { "Stop": [{ "user": 1 }] } }).to_string());
    })
    .await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let settings = join(&[&svc.home_path("claude", &acct.id), "settings.json"]);
    write(&settings, json!({ "hooks": { "Stop": [{ "managed": 1 }] } }).to_string()); // stale daemon-written file
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    assert!(is_link(&settings));
    assert_eq!(read_json(&settings)["hooks"]["Stop"], json!([{ "user": 1 }]), "reads through to the shared system settings");
}

/// resolveLaunchEnv shares Codex config.toml + hooks.json (replaces stale real files)
#[rt::test]
async fn codex_config_and_hooks_are_shared() {
    let (_base, svc) = home_service("orq-chooks-", |base| {
        base.write(".codex/config.toml", "model='sys'\n[mcp_servers.foo]\n");
        base.write(".codex/.personality_migration", "1");
        base.write(".codex/.sandbox_migration", "2");
        base.write(".codex/hooks.json", json!({ "hooks": { "Stop": [{ "user": 1 }] } }).to_string());
    })
    .await;
    let acct = import_unlabelled(&svc, &z_codex_blob()).await;
    let home = svc.home_path("codex", &acct.id);
    let file = |name: &str| join(&[&home, name]);
    write(&file("config.toml"), "model='stale'\n"); // stale real file (old daemon trust write)
    svc.resolve_launch_env("codex", Some(&acct.id)).await.unwrap();
    assert!(is_link(&file("config.toml")));
    assert!(text(&file("config.toml")).contains("mcp_servers.foo"));
    assert!(is_link(&file("hooks.json")));
    assert_eq!(text(&file(".personality_migration")), "1");
    assert_eq!(text(&file(".sandbox_migration")), "2");
}

/// resolveLaunchEnv symlinks an empty/absent Codex sessions/ to the shared store
#[rt::test]
async fn codex_sessions_are_the_shared_store() {
    let (_base, svc) = home_service("orq-hist2-", |base| mkdirs(&base.join(".codex/sessions/s1"))).await;
    let acct = import_unlabelled(&svc, &z_codex_blob()).await;
    let home = svc.home_path("codex", &acct.id);
    svc.resolve_launch_env("codex", Some(&acct.id)).await.unwrap();
    assert!(is_link(&join(&[&home, "sessions"])));
    assert!(sync::lstat(&join(&[&home, "sessions/s1"])).unwrap().is_directory(), "reads through to shared sessions");
}

/// shared history recursively merges a COLLIDING project dir, then symlinks
#[rt::test]
async fn a_colliding_project_dir_is_merged() {
    let (base, svc) = home_service("orq-histc-", |base| {
        base.write(".claude/projects/P/s1.jsonl", "sys");
    })
    .await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let home = svc.home_path("claude", &acct.id);
    // The SAME project name (it collides) but a different session file; and another project.
    write(&join(&[&home, "projects/P/s2.jsonl"]), "acct");
    write(&join(&[&home, "projects/Q/s3.jsonl"]), "other project");
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    assert!(is_link(&join(&[&home, "projects"])), "merged fully: symlinked");
    assert_eq!(text(&base.join(".claude/projects/P/s1.jsonl")), "sys", "the system's kept");
    assert_eq!(text(&base.join(".claude/projects/P/s2.jsonl")), "acct", "the account's merged in");
    assert_eq!(text(&join(&[&home, "projects/P/s1.jsonl"])), "sys");
    assert_eq!(text(&base.join(".claude/projects/Q/s3.jsonl")), "other project");
}

/// a transcript that differs from the shared copy of the same name is kept beside it, and an identical one is dropped
#[rt::test]
async fn a_differing_transcript_is_kept_beside_the_shared_one() {
    let base = temp_dir("orq-histd-");
    let warnings = Rc::new(Warnings::default());
    let svc = service_logging(&base, || 1, Some(warnings.clone()));
    svc.init().await.unwrap();
    base.write(".claude/projects/P/s.jsonl", "shared");
    base.write(".claude/projects/P/same.jsonl", "same");
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let home = svc.home_path("claude", &acct.id);
    write(&join(&[&home, "projects/P/s.jsonl"]), "the account's");
    write(&join(&[&home, "projects/P/same.jsonl"]), "same");
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    let kept = format!("s.jsonl.account-{}.bak", &acct.id[..8]);
    let shared = base.join(".claude/projects/P");
    assert_eq!(sorted(sync::readdir(&shared).unwrap()), ["s.jsonl", kept.as_str(), "same.jsonl"]);
    assert_eq!(text(&join(&[&shared, "s.jsonl"])), "shared");
    assert_eq!(text(&join(&[&shared, &kept])), "the account's");
    assert!(is_link(&join(&[&home, "projects"])));
    assert!(warnings.0.borrow().iter().any(|line| line.contains(&kept)), "{:?}", warnings.0.borrow());
}

/// an account home the daemon user's own ~/.claude names keeps its transcripts and settings
#[rt::test]
async fn the_daemon_users_own_home_keeps_its_files() {
    let (base, svc) = make_service().await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let home = svc.home_path("claude", &acct.id);
    let transcript = join(&[&home, "projects/P/s.jsonl"]);
    let settings = join(&[&home, "settings.json"]);
    write(&transcript, "only copy");
    write(&settings, "{}");
    sync::symlink(&home, &base.join(".claude")).unwrap();
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    assert_eq!(text(&transcript), "only copy");
    assert_eq!(text(&settings), "{}");
}

/// a project dir the shared store links to in the account home stays where the link finds it
#[rt::test]
async fn a_project_dir_the_shared_store_links_to_stays() {
    let (base, svc) = make_service().await;
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let own = join(&[&svc.home_path("claude", &acct.id), "projects/P"]);
    write(&join(&[&own, "s.jsonl"]), "only copy");
    sync::mkdir(&base.join(".claude/projects"), MkdirOptions::RECURSIVE).unwrap();
    sync::symlink(&own, &base.join(".claude/projects/P")).unwrap();
    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    assert_eq!(text(&base.join(".claude/projects/P/s.jsonl")), "only copy");
}

const GROK_KEY: &str = "https://auth.x.ai::b1a00492-073a-47ea-816f-4c329264a828";
fn grok_blob() -> Value {
    json!({ GROK_KEY: { "key": "at", "refresh_token": "rt", "email": "g@x.com", "user_id": "u-9", "expires_at": "2026-08-06T03:29:17Z" } })
}
fn expiring_grok_blob(now: i64) -> Value {
    json!({ GROK_KEY: { "key": "at", "refresh_token": "rt", "email": "g@x.com", "expires_at": date::iso(now + 60_000) } })
}
fn october() -> i64 {
    date::parse_ms("2026-10-18T00:00:00Z").unwrap()
}

/// import a grok auth.json derives identity and resolves GROK_HOME at launch
#[rt::test]
async fn a_grok_import_resolves_its_home() {
    let (_base, svc) = make_service().await;
    let acct = import_unlabelled(&svc, &grok_blob()).await;
    assert_eq!((acct.agent.as_str(), acct.email.as_deref(), acct.label.as_str()), ("grok", Some("g@x.com"), "g@x.com"));
    assert_eq!(svc.list().defaults.grok.as_ref(), Some(&acct.id));
    assert_eq!(read_json(&credentials(&svc, "grok", &acct.id)).as_object().unwrap().len(), 1);
    let launch = svc.resolve_launch_env("grok", Some(&acct.id)).await.unwrap().unwrap();
    assert_eq!(launch.env["GROK_HOME"], svc.home_path("grok", &acct.id));
    assert_eq!(launch.unset.unwrap(), ["XAI_API_KEY"]);
    assert_eq!(launch.account_id, acct.id);
}

fn leftovers(home: &str) -> Vec<String> {
    sync::readdir(home).unwrap().into_iter().filter(|name| name.ends_with(".tmp")).collect()
}

/// a Grok refresh replaces auth.json by rename (as the CLI does), 0600, nothing left behind
#[rt::test]
async fn a_grok_refresh_replaces_the_file() {
    let (called, respond) = counted(200, json!({ "access_token": "NEW", "refresh_token": "NEWR", "expires_in": 3600 }));
    let (_base, svc, _fetch) = make_service_with_fetch(october, respond).await;
    let acct = import_unlabelled(&svc, &expiring_grok_blob(october())).await;
    let file = credentials(&svc, "grok", &acct.id);
    let before = stat(&file);
    svc.ensure_fresh_for_usage(ManagedAgent::Grok, &acct.id, &ids(&[])).await.unwrap();
    assert_eq!(called.get(), 1);
    let after = stat(&file);
    assert_ne!(after.ino, before.ino, "a new file renamed over the old one");
    assert_eq!(after.mode & 0o777, 0o600);
    let entry = &read_json(&file)[GROK_KEY];
    assert_eq!((&entry["key"], &entry["refresh_token"], &entry["email"]), (&json!("NEW"), &json!("NEWR"), &json!("g@x.com")));
    assert_eq!(leftovers(&svc.home_path("grok", &acct.id)), Vec::<String>::new());
}

/// a Claude refresh replaces .credentials.json by rename, 0600, holding the rotated refresh token
#[rt::test]
async fn a_claude_refresh_replaces_the_file() {
    let (_, respond) = counted(200, json!({ "access_token": "NEW", "refresh_token": "NEWR", "expires_in": 3600 }));
    let (_base, svc, _fetch) = make_service_with_fetch(|| 1_000_000, respond).await;
    let acct = import(&svc, &json!({ "claudeAiOauth": { "accessToken": "OLD", "refreshToken": "OLDR", "expiresAt": 0 } }), "Work").await;
    let file = credentials(&svc, "claude", &acct.id);
    let before = stat(&file);
    let outcome = svc.refresh_now(ManagedAgent::Claude, &acct.id, RefreshNowOptions::default()).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::Refreshed);
    let after = stat(&file);
    assert_ne!(after.ino, before.ino, "a new file renamed over the old one");
    assert_eq!(after.mode & 0o777, 0o600);
    assert_eq!(read_json(&file)["claudeAiOauth"]["refreshToken"], "NEWR");
    assert_eq!(leftovers(&svc.home_path("claude", &acct.id)), Vec::<String>::new());
}

/// the refresher re-reads the live sessions before spending a refresh token (a chat that just started)
#[rt::test]
async fn the_live_sessions_are_read_again_before_a_refresh() {
    let (called, respond) = counted(200, json!({ "access_token": "NEW" }));
    let (_base, svc, _fetch) = make_service_with_fetch(october, respond).await;
    let acct = import_unlabelled(&svc, &expiring_grok_blob(october())).await;
    // A Grok chat (Global or Agent Profile: both pin the account) starts after the caller's snapshot.
    let live = Rc::new(RefCell::new(ids(&[&acct.id])));
    let current = live.clone();
    svc.start_refresher(Rc::new(move || current.borrow().clone()));
    svc.ensure_fresh_for_usage(ManagedAgent::Grok, &acct.id, &ids(&[])).await.unwrap();
    assert_eq!(called.get(), 0);
    live.borrow_mut().clear();
    svc.ensure_fresh_for_usage(ManagedAgent::Grok, &acct.id, &ids(&[])).await.unwrap();
    assert_eq!(called.get(), 1);
    svc.stop_refresher();
}

/// the refresher renews held accounts before their CLI, respects its lock, and renews after the lock clears on the next hourly tick
#[rt::test(paused)]
async fn the_refresher_renews_held_accounts() {
    const HOUR: i64 = 60 * 60_000;
    let now = Rc::new(Cell::new(october()));
    let urls = Rc::new(RefCell::new(Vec::<String>::new()));
    let requested = Rc::new(RefCell::new(Deferred::<()>::new()));
    let (clock, log, waiting, issued_at) = (now.clone(), urls.clone(), requested.clone(), now.clone());
    let respond = move |url: &str| {
        log.borrow_mut().push(url.to_owned());
        let waiting = waiting.borrow().clone();
        waiting.resolve(());
        let access_token = jwt(json!({ "exp": issued_at.get() / 1000 + 864_000 }));
        (200, json!({ "access_token": access_token, "refresh_token": "NEWR", "expires_in": 28_800 }))
    };
    let (_base, svc, _fetch) = make_service_with_fetch(move || clock.get(), respond).await;
    // Import Claude first: observing the later Codex request means the first scan already checked and skipped Claude's lock, without
    // inspecting the scanner.
    let oauth = json!({ "accessToken": "at", "refreshToken": "rt", "expiresAt": now.get() + 80 * 60_000 });
    let claude = import(&svc, &json!({ "claudeAiOauth": oauth }), "L").await;
    let codex = import_unlabelled(&svc, &codex_blob((now.get() + 40 * 60_000) / 1000)).await;
    let lock = join(&[&svc.home_path("claude", &claude.id), ".oauth_refresh.lock"]);
    mkdirs(&lock);
    let held = ids(&[&claude.id, &codex.id]);
    let request = requested.borrow().promise();
    svc.start_refresher(Rc::new(move || held.clone()));
    request.await;
    // refresh_now joins this account's in-flight request through the public service API.
    let outcome = svc.refresh_now(ManagedAgent::Codex, &codex.id, RefreshNowOptions::default()).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::Refreshed);
    assert_eq!(*urls.borrow(), ["https://auth.openai.com/oauth/token"]);
    assert_eq!(read_json(&credentials(&svc, "codex", &codex.id))["tokens"]["refresh_token"], "NEWR");

    sync::rm(&lock, RmOptions::RECURSIVE).unwrap();
    *requested.borrow_mut() = Deferred::new();
    let request = requested.borrow().promise();
    now.set(now.get() + HOUR);
    time::advance(HOUR as u64).await;
    request.await;
    let outcome = svc.refresh_now(ManagedAgent::Claude, &claude.id, RefreshNowOptions { allow_held: true }).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::Refreshed);
    assert_eq!(*urls.borrow(), ["https://auth.openai.com/oauth/token", "https://platform.claude.com/v1/oauth/token"]);
    assert_eq!(read_json(&credentials(&svc, "claude", &claude.id))["claudeAiOauth"]["refreshToken"], "NEWR");
    svc.stop_refresher();
}

/// an account whose home is gone does not stop the refresh of the accounts after it
#[rt::test]
async fn a_broken_account_does_not_stop_the_others() {
    let now = 1_000_000;
    let requested = Deferred::<()>::new();
    let asked = requested.clone();
    let respond = move |_: &str| {
        asked.resolve(());
        (200, json!({ "access_token": "NEW", "refresh_token": "NEWR" }))
    };
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let broken = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    let idle = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    sync::rm(&svc.home_path("codex", &broken.id), RmOptions::RECURSIVE).unwrap();
    svc.start_refresher(Rc::new(|| ids(&[])));
    requested.promise().await;
    let outcome = svc.refresh_now(ManagedAgent::Codex, &idle.id, RefreshNowOptions::default()).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::Refreshed);
    svc.stop_refresher();
}

/// an account deleted while its refresh is in flight does not get its credentials written back
#[rt::test]
async fn a_deleted_account_is_not_written_back() {
    let now = 1_000_000;
    let (base, requested, answered) = (temp_dir("orq-fresh-"), Deferred::<()>::new(), Deferred::<()>::new());
    let (asked, answer) = (requested.clone(), answered.clone());
    let _fetch = override_fetch(fetch_fn(move |_, _| {
        asked.resolve(());
        let answer = answer.promise();
        async move {
            answer.await;
            Response::from_json(&json!({ "access_token": "NEW", "refresh_token": "NEWR" }), 200)
        }
    }));
    let svc = service(&base, move || now);
    svc.init().await.unwrap();
    let acct = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    let refresh = svc.refresh_now(ManagedAgent::Codex, &acct.id, RefreshNowOptions::default());
    requested.promise().await;
    svc.remove_account(&acct.id).await.unwrap();
    answered.resolve(());
    assert_eq!(refresh.await.unwrap(), AccountRefreshOutcome::Unavailable);
    assert!(missing(&svc.home_path("codex", &acct.id)));
}

/// an invalid_grant for a refresh token a host CLI already rotated is that CLI's refresh, not a login to redo
#[rt::test]
async fn a_token_the_cli_rotated_is_no_reauth() {
    let now = 1_000_000;
    let file = Rc::new(RefCell::new(String::new()));
    let rotated = file.clone();
    let respond = move |_: &str| {
        write(&rotated.borrow(), codex_blob(now / 1000 + 864_000).to_string().replace("OLDR", "CLIR"));
        (400, json!({ "error": "invalid_grant" }))
    };
    let (_base, svc, _fetch) = make_service_with_fetch(move || now, respond).await;
    let acct = import_unlabelled(&svc, &codex_blob((now + 60_000) / 1000)).await;
    *file.borrow_mut() = credentials(&svc, "codex", &acct.id);
    let outcome = svc.refresh_now(ManagedAgent::Codex, &acct.id, RefreshNowOptions::default()).await.unwrap();
    assert!(!svc.get_record(&acct.id).unwrap().needs_reauth);
    assert_eq!(outcome, AccountRefreshOutcome::Refreshed);
    // The file still holding what was posted: a real invalid_grant.
    let _refused = answer(|_| (400, json!({ "error": "invalid_grant" })));
    let outcome = svc.refresh_now(ManagedAgent::Codex, &acct.id, RefreshNowOptions::default()).await.unwrap();
    assert_eq!(outcome, AccountRefreshOutcome::InvalidGrant);
    assert!(svc.get_record(&acct.id).unwrap().needs_reauth);
}

// ---------------------------------------------------------------------------
// the owner's instructions, commands, rules and skills are shared into every managed account home.
// ---------------------------------------------------------------------------

/// One account of `agent`, its home and the daemon user's own agent home.
struct Linking {
    base: TempDir,
    system: String,
    svc: Rc<AgentAccountsService>,
    agent: &'static str,
    acct: AgentAccount,
    home: String,
    id8: String,
}
async fn linking_fixture(agent: &'static str) -> Linking {
    let (base, svc) = home_service(&format!("orq-link-{agent}-"), |base| mkdirs(&base.join(&format!(".{agent}")))).await;
    let acct = match agent {
        "claude" => import(&svc, &claude_blob("t"), "L").await,
        "codex" => import_unlabelled(&svc, &z_codex_blob()).await,
        _ => import_unlabelled(&svc, &grok_blob()).await,
    };
    let (system, home) = (base.join(&format!(".{agent}")), svc.home_path(agent, &acct.id));
    let id8 = acct.id[..8].to_owned();
    Linking { base, system, svc, agent, acct, home, id8 }
}
impl Linking {
    async fn launch(&self) {
        self.svc.resolve_launch_env(self.agent, Some(&self.acct.id)).await.unwrap();
    }
    /// In the account's home.
    fn own(&self, relative: &str) -> String {
        join(&[&self.home, relative])
    }
    /// In the shared agent home.
    fn shared(&self, relative: &str) -> String {
        join(&[&self.system, relative])
    }
    /// The account's entry is the link to the shared one.
    #[track_caller]
    fn assert_linked(&self, relative: &str) {
        assert_eq!(sync::readlink(&self.own(relative)).unwrap(), self.shared(relative));
    }
    fn backups(&self) -> Vec<String> {
        sync::readdir(&self.system).unwrap().into_iter().filter(|name| name.contains(".bak")).collect()
    }
}

/// Claude: CLAUDE.md is linked even before it exists (a dangling link reads as missing) and commands/ is created 0700
#[rt::test]
async fn claude_md_is_linked_before_it_exists() {
    let f = linking_fixture("claude").await;
    f.launch().await;
    f.assert_linked("CLAUDE.md");
    let dangling = sync::read_file_to_string(&f.own("CLAUDE.md")).unwrap_err();
    assert_eq!(dangling.code(), Some("ENOENT"), "dangling: the CLI sees no file");
    f.assert_linked("commands");
    assert_eq!(stat(&f.shared("commands")).mode & 0o777, 0o700);
    // The owner writes the global file once; every account sees it at once.
    write(&f.shared("CLAUDE.md"), "be terse\n");
    assert_eq!(text(&f.own("CLAUDE.md")), "be terse\n");
    write(&f.shared("commands/ship.md"), "ship it");
    assert_eq!(text(&f.own("commands/ship.md")), "ship it");
    // Idempotent: a second launch changes nothing.
    f.launch().await;
    f.assert_linked("CLAUDE.md");
    assert!(missing(&f.own("agents")), "agents/ is not shared");
}

/// Claude: an account's own CLAUDE.md moves to the shared path when the owner has none
#[rt::test]
async fn an_accounts_claude_md_moves_across() {
    let f = linking_fixture("claude").await;
    write(&f.own("CLAUDE.md"), "account notes");
    f.launch().await;
    assert!(is_link(&f.own("CLAUDE.md")));
    assert_eq!(text(&f.shared("CLAUDE.md")), "account notes");
}

/// Claude: a differing CLAUDE.md keeps the owner's and saves the account's beside it; an identical one is dropped
#[rt::test]
async fn a_differing_claude_md_is_saved_beside_the_owners() {
    let f = linking_fixture("claude").await;
    write(&f.shared("CLAUDE.md"), "owner");
    write(&f.own("CLAUDE.md"), "account");
    f.launch().await;
    assert_eq!(text(&f.own("CLAUDE.md")), "owner");
    assert_eq!(text(&f.shared(&format!("CLAUDE.md.account-{}.bak", f.id8))), "account");

    let g = linking_fixture("claude").await;
    write(&g.shared("CLAUDE.md"), "same");
    write(&g.own("CLAUDE.md"), "same");
    g.launch().await;
    assert!(is_link(&g.own("CLAUDE.md")));
    assert_eq!(g.backups(), Vec::<String>::new());
}

/// Claude: a real commands/ merges in — unique moved, identical dropped, a collision kept as <name>-<id8>
#[rt::test]
async fn a_real_commands_dir_merges_in() {
    let f = linking_fixture("claude").await;
    mkdirs(&f.shared("commands/team"));
    write(&f.shared("commands/b.md"), "owner b");
    write(&f.shared("commands/c.md"), "same c");
    write(&f.own("commands/a.md"), "account a");
    write(&f.own("commands/b.md"), "account b");
    write(&f.own("commands/c.md"), "same c");
    write(&f.own("commands/team/deploy.md"), "deploy");
    f.launch().await;
    f.assert_linked("commands");
    let shared = |name: &str| text(&f.shared(&format!("commands/{name}")));
    let (renamed, team) = (format!("b-{}.md", f.id8), format!("team-{}", f.id8));
    assert_eq!(shared("a.md"), "account a");
    assert_eq!(shared("b.md"), "owner b");
    assert_eq!(shared(&renamed), "account b");
    assert_eq!(shared("c.md"), "same c");
    assert_eq!(shared(&format!("{team}/deploy.md")), "deploy", "a colliding dir is one item, kept whole");
    let expected = ["a.md", "b.md", &renamed, "c.md", "team", &team].map(str::to_owned).to_vec();
    assert_eq!(sorted(sync::readdir(&f.shared("commands")).unwrap()), sorted(expected));
}

/// Claude: a symlink pointing elsewhere is replaced by the shared link
#[rt::test]
async fn a_link_elsewhere_is_replaced() {
    let f = linking_fixture("claude").await;
    mkdirs(&f.base.join("elsewhere"));
    sync::symlink(&f.base.join("elsewhere"), &f.own("commands")).unwrap();
    f.launch().await;
    f.assert_linked("commands");
}

/// Codex: skills/ merges user skills, drops the account's bundled .system when the shared dir has one
#[rt::test]
async fn codex_skills_merge() {
    let f = linking_fixture("codex").await;
    write(&f.shared("skills/.system/imagegen/SKILL.md"), "bundled v2");
    write(&f.shared("skills/dup/SKILL.md"), "owner dup");
    write(&f.own("skills/.system/imagegen/SKILL.md"), "bundled v1");
    write(&f.own("skills/mine/SKILL.md"), "my skill");
    write(&f.own("skills/dup/SKILL.md"), "account dup");
    f.launch().await;
    f.assert_linked("skills");
    let shared = |name: &str| text(&f.shared(&format!("skills/{name}/SKILL.md")));
    let renamed = format!("dup-{}", f.id8);
    assert_eq!(shared(".system/imagegen"), "bundled v2", "the shared .system is kept");
    assert_eq!(shared("mine"), "my skill");
    assert_eq!(shared("dup"), "owner dup");
    assert_eq!(shared(&renamed), "account dup", "never lose a user skill");
    let expected = [".system", "dup", &renamed, "mine"].map(str::to_owned).to_vec();
    assert_eq!(sorted(sync::readdir(&f.shared("skills")).unwrap()), sorted(expected));
}

/// Codex: AGENTS.md is shared — linked even before it exists, and an account's own copy moves across
#[rt::test]
async fn codex_agents_md_is_shared() {
    let f = linking_fixture("codex").await;
    write(&f.own("AGENTS.md"), "account rules");
    f.launch().await;
    f.assert_linked("AGENTS.md");
    assert_eq!(text(&f.shared("AGENTS.md")), "account rules");

    let g = linking_fixture("codex").await;
    g.launch().await;
    g.assert_linked("AGENTS.md"); // dangling until the owner writes it
}

/// Codex: the account's .system moves across when the shared skills/ has none; an absent shared dir is created
#[rt::test]
async fn codex_bundled_skills_move_across() {
    let f = linking_fixture("codex").await;
    write(&f.own("skills/.system/imagegen/SKILL.md"), "bundled");
    f.launch().await;
    assert!(is_link(&f.own("skills")));
    assert_eq!(text(&f.shared("skills/.system/imagegen/SKILL.md")), "bundled");

    let g = linking_fixture("codex").await;
    g.launch().await;
    g.assert_linked("skills");
    assert_eq!(stat(&g.shared("skills")).mode & 0o777, 0o700);
}

/// Grok: AGENTS.md, commands/ and rules/ are shared; agents/ is not
#[rt::test]
async fn grok_shares_its_instructions() {
    let f = linking_fixture("grok").await;
    write(&f.shared("AGENTS.md"), "grok rules");
    write(&f.own("rules/style.md"), "account style");
    mkdirs(&f.shared("agents"));
    f.launch().await;
    assert_eq!(text(&f.own("AGENTS.md")), "grok rules");
    f.assert_linked("commands");
    f.assert_linked("rules");
    assert_eq!(text(&f.shared("rules/style.md")), "account style");
    assert!(missing(&f.own("agents")));
}

/// nothing is linked into an agent home the daemon user does not have
#[rt::test]
async fn an_absent_agent_home_is_never_created() {
    let (base, svc) = home_service("orq-link-nohome-", |_| ()).await;
    let acct = import_unlabelled(&svc, &grok_blob()).await;
    svc.resolve_launch_env("grok", Some(&acct.id)).await.unwrap();
    let home = svc.home_path("grok", &acct.id);
    assert!(missing(&join(&[&home, "AGENTS.md"])));
    assert!(missing(&join(&[&home, "commands"])));
    assert!(missing(&base.join(".grok")), "the agent home itself is never created");
}

/// Claude: two accounts launched at once both keep their own command and CLAUDE.md (no move overwrites another)
#[rt::test]
async fn two_accounts_at_once_keep_their_own() {
    let f = linking_fixture("claude").await;
    let other = import(&f.svc, &claude_blob("u"), "M").await;
    let homes = [(f.acct.id.clone(), f.home.clone()), (other.id.clone(), f.svc.home_path("claude", &other.id))];
    for (id, home) in &homes {
        write(&join(&[home, "commands/review.md"]), format!("review from {id}"));
        write(&join(&[home, "CLAUDE.md"]), format!("notes from {id}"));
    }
    let launches = homes.clone().map(|(id, _)| {
        let svc = f.svc.clone();
        async move { svc.resolve_launch_env("claude", Some(&id)).await }
    });
    promise::all(launches).await.unwrap();
    let contents = |dir: &str, prefix: &str| -> Vec<String> {
        let names = sync::readdir(dir).unwrap();
        names.iter().filter(|name| name.starts_with(prefix)).map(|name| text(&join(&[dir, name]))).collect()
    };
    let (reviews, notes) = (contents(&f.shared("commands"), ""), contents(&f.system, "CLAUDE.md"));
    for (id, home) in &homes {
        assert!(reviews.contains(&format!("review from {id}")), "{id}'s command survived: {reviews:?}");
        assert!(notes.contains(&format!("notes from {id}")), "{id}'s CLAUDE.md survived: {notes:?}");
        for shared in [f.shared("commands"), f.shared("CLAUDE.md")] {
            assert_eq!(sync::readlink(&join(&[home, &basename(&shared)])).unwrap(), shared);
        }
    }
}

/// Claude: overlapping launches of one account never drop the owner's shared commands
#[rt::test]
async fn overlapping_launches_keep_the_owners_commands() {
    let f = linking_fixture("claude").await;
    let start = || {
        let (svc, id) = (f.svc.clone(), f.acct.id.clone());
        rt::spawn(async move { svc.resolve_launch_env("claude", Some(&id)).await })
    };
    for lag in 0..40 {
        // The previous launch linked home/commands; remove that link before resetting the shared dir.
        sync::rm(&f.own("commands"), RmOptions::RECURSIVE_FORCE).unwrap();
        sync::rm(&f.shared("commands"), RmOptions::RECURSIVE_FORCE).unwrap();
        write(&f.shared("commands/owner.md"), "owner");
        write(&f.own("commands/owner.md"), "owner");
        write(&f.own("commands/mine.md"), "mine");
        let first = start();
        // Start the second launch a few event-loop turns into the first (no timers involved).
        for _ in 0..lag {
            promise::tick().await;
        }
        promise::all([first, start()]).await.unwrap();
        assert_eq!(sorted(sync::readdir(&f.shared("commands")).unwrap()), ["mine.md", "owner.md"], "lag {lag}");
        assert_eq!(text(&f.shared("commands/owner.md")), "owner");
    }
}

/// Claude: a shared CLAUDE.md that is itself a link (dotfiles) is compared by what it names
#[rt::test]
async fn a_linked_shared_claude_md_is_followed() {
    let f = linking_fixture("claude").await;
    let dotfile = f.base.write("dotfiles-CLAUDE.md", "same");
    sync::symlink(&dotfile, &f.shared("CLAUDE.md")).unwrap();
    write(&f.own("CLAUDE.md"), "same");
    f.launch().await;
    f.assert_linked("CLAUDE.md");
    assert_eq!(f.backups(), Vec::<String>::new(), "an identical copy is not a conflict");
    assert_eq!(sync::readlink(&f.shared("CLAUDE.md")).unwrap(), dotfile, "the owner's link is kept");
}

/// Claude: an account copy never replaces a dangling shared CLAUDE.md link
#[rt::test]
async fn a_dangling_shared_link_is_kept() {
    let f = linking_fixture("claude").await;
    sync::symlink(&f.base.join("not-yet.md"), &f.shared("CLAUDE.md")).unwrap();
    write(&f.own("CLAUDE.md"), "account");
    f.launch().await;
    assert_eq!(sync::readlink(&f.shared("CLAUDE.md")).unwrap(), f.base.join("not-yet.md"), "the owner's link is kept");
    assert_eq!(text(&f.own("CLAUDE.md")), "account", "the account's copy is left in place");
}

// --- orphan account homes ---------------------------------------------------

const ORPHAN: &str = "836bbf19-80d7-4dc8-adb2-a851fed9bc1f";

/// What a CLI still running under a deleted account leaves: a home with its own `projects/`.
fn orphan_home(base: &TempDir, id: &str, files: &[(&str, &str)]) -> String {
    let dir = base.join(&format!("agent-accounts/claude/{id}"));
    for (path, content) in files {
        write(&join(&[&dir, "home", path]), content);
    }
    dir
}

/// pruneOrphanHomes moves an orphan's history into the shared store and removes it
#[rt::test]
async fn an_orphans_history_is_moved() {
    let (base, svc) = make_service().await;
    let shared = |name: &str| base.join(&format!(".claude/projects/-w-p/{name}"));
    write(&shared("same.jsonl"), "line\n");
    let files = [("projects/-w-p/same.jsonl", "line\n"), ("projects/-w-p/only-here.jsonl", "kept\n"), (".claude.json", "{}")];
    let dir = orphan_home(&base, ORPHAN, &files);
    assert_eq!(svc.prune_orphan_homes(&ids(&[])).await, [dir.clone()]);
    assert!(missing(&dir), "the orphan is gone");
    assert_eq!(text(&shared("only-here.jsonl")), "kept\n");
    assert_eq!(text(&shared("same.jsonl")), "line\n");
}

/// pruneOrphanHomes keeps an orphan whose transcript differs from the shared copy
#[rt::test]
async fn an_orphan_with_a_differing_transcript_is_kept() {
    let (base, svc) = make_service().await;
    base.write(".claude/projects/-w-p/s.jsonl", "short\n");
    let dir = orphan_home(&base, ORPHAN, &[("projects/-w-p/s.jsonl", "short\nand longer\n")]);
    assert_eq!(svc.prune_orphan_homes(&ids(&[])).await, Vec::<String>::new());
    assert_eq!(text(&join(&[&dir, "home/projects/-w-p/s.jsonl"])), "short\nand longer\n");
}

/// pruneOrphanHomes never touches a registered account, one in use, or a foreign dir
#[rt::test]
async fn only_orphans_are_pruned() {
    let (base, svc) = make_service().await;
    mkdirs(&base.join(".claude/projects"));
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let in_use = orphan_home(&base, ORPHAN, &[("projects/-w-p/a.jsonl", "x")]);
    let foreign = orphan_home(&base, "not-an-account", &[("notes.txt", "mine")]);
    assert_eq!(svc.prune_orphan_homes(&ids(&[ORPHAN])).await, Vec::<String>::new());
    for kept in [svc.home_path("claude", &acct.id), in_use, foreign] {
        assert!(!sync::lstat(&kept).unwrap().is_file(), "{kept}");
    }
}

/// a transcript that cannot be moved into the shared store stays in its account home
#[rt::test]
async fn a_transcript_that_cannot_be_moved_stays() {
    if rt::process::getuid() == 0 {
        return; // root ignores file modes
    }
    let (base, svc) = make_service().await;
    let shared = base.join(".claude/projects/-w-p");
    mkdirs(&shared);
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let own = join(&[&svc.home_path("claude", &acct.id), "projects/-w-p/mine.jsonl"]);
    write(&own, "mine\n");
    let orphan = orphan_home(&base, ORPHAN, &[("projects/-w-p/only-here.jsonl", "kept\n")]);
    sync::chmod(&shared, 0o500).unwrap();

    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    let removed = svc.prune_orphan_homes(&ids(&[])).await;
    sync::chmod(&shared, 0o700).unwrap();
    assert_eq!(text(&own), "mine\n");
    assert_eq!(removed, Vec::<String>::new());
    assert_eq!(text(&join(&[&orphan, "home/projects/-w-p/only-here.jsonl"])), "kept\n");
}

/// Removed whatever the test does.
struct Removed(String);
impl Drop for Removed {
    fn drop(&mut self) {
        let _ = sync::rm(&self.0, RmOptions::RECURSIVE_FORCE);
    }
}

/// history moves into a shared store on another filesystem
#[rt::test]
async fn history_moves_across_filesystems() {
    let (base, svc) = make_service().await;
    // As in TS, nothing to check on a host without a second filesystem at /dev/shm.
    let Ok(other) = rt::fs::mkdtemp("/dev/shm/orquester-accounts-").await else { return };
    let other = Removed(other);
    if stat(&other.0).dev == stat(base.path()).dev {
        return;
    }
    env::set("CLAUDE_CONFIG_DIR", &other.0);
    let shared = |name: &str| join(&[&other.0, "projects", name]);
    mkdirs(&shared("P"));
    let acct = import(&svc, &claude_blob("t"), "L").await;
    let own = join(&[&svc.home_path("claude", &acct.id), "projects"]);
    write(&join(&[&own, "P/s2.jsonl"]), "file");
    sync::utimes(&join(&[&own, "P/s2.jsonl"]), 1_000, 1_000).unwrap();
    write(&join(&[&own, "Q/s3.jsonl"]), "dir");

    svc.resolve_launch_env("claude", Some(&acct.id)).await.unwrap();
    assert!(is_link(&own));
    assert_eq!(text(&shared("P/s2.jsonl")), "file");
    assert_eq!(stat(&shared("P/s2.jsonl")).mtime_ms(), 1_000_000.0, "a conversation keeps its age");
    assert_eq!(text(&shared("Q/s3.jsonl")), "dir");
    assert_eq!(sorted(sync::readdir(&shared("")).unwrap()), ["P", "Q"]);
}
