//! Port of apps/daemon/src/claude-oauth-link.test.ts
use crate::agent_accounts::{AgentAccountsOptions, AgentAccountsService, ImportAccountInput};
use crate::claude_oauth::{ClaudeAuthorizationCode, parse_claude_authorization_code};
use crate::claude_oauth_link::{ClaudeLinkErrorCode, ClaudeOAuthLinkOptions, ClaudeOAuthLinkService};
use orq_api_5::api_pkg::{AccountLinkState, ClaudeOAuthLinkStatus};
use rt::fetch::{FetchOverrideGuard, Headers, Response, fetch_fn, override_fetch};
use rt::fs::sync;
use rt::json::{self, Value};
use rt::testing::{TempDir, temp_dir};
use rt::url::Url;
use rt::{base64, crypto, date, time};
use serde_json::json;
use std::cell::RefCell;
use std::rc::Rc;

const START: &str = "2026-10-18T12:00:00Z";

struct Fixture {
    service: Rc<ClaudeOAuthLinkService>,
    accounts: Rc<AgentAccountsService>,
    exchanges: Rc<RefCell<Vec<Value>>>,
    _fetch: FetchOverrideGuard,
    _dir: TempDir,
}
async fn setup(token_status: u16, profile_status: u16) -> Fixture {
    let dir = temp_dir("orq-claude-link-");
    let accounts = AgentAccountsService::new(AgentAccountsOptions {
        index_file: dir.join("accounts.json"),
        accounts_dir: dir.join("accounts"),
        userhome: dir.path().into(),
        now: Rc::new(date::now),
        logger: None,
    });
    accounts.init().await.unwrap();
    time::mock_now(date::parse_ms(START).unwrap());
    let exchanges = Rc::new(RefCell::new(vec![]));
    let log = exchanges.clone();
    let fetch = override_fetch(fetch_fn(move |url, init| {
        let response = if url == "https://platform.claude.com/v1/oauth/token" {
            log.borrow_mut().push(init.body.json().unwrap());
            if token_status == 200 {
                let account = json!({ "uuid": "u-1", "email_address": "me@example.com" });
                let body = json!({
                    "access_token": "claude-at", "refresh_token": "claude-rt", "expires_in": 28800,
                    "scope": "user:inference user:profile", "account": account
                });
                Response::from_json(&body, 200)
            } else {
                Response::from_json(&json!({ "error": "invalid_grant", "error_description": "Invalid code" }), token_status)
            }
        } else {
            assert_eq!(url, "https://api.anthropic.com/api/oauth/profile");
            assert_eq!(Headers::new(init.headers).unwrap().get("authorization"), Some("Bearer claude-at"));
            let organization = json!({ "organization_type": "claude_max", "rate_limit_tier": "default_claude_max_20x" });
            Response::from_json(&json!({ "organization": organization }), profile_status)
        };
        async move { response }
    }));
    let importer = accounts.clone();
    let service = ClaudeOAuthLinkService::new(ClaudeOAuthLinkOptions {
        import_account: Rc::new(move |content, identity| {
            let accounts = importer.clone();
            Box::pin(async move { accounts.import_account(ImportAccountInput { content: Some(content), ..Default::default() }, identity).await })
        }),
    });
    Fixture { service, accounts, exchanges, _fetch: fetch, _dir: dir }
}
impl Fixture {
    fn started(&self) -> Url {
        Url::parse(&self.service.start().unwrap().url).unwrap()
    }
    async fn refused(&self, input: &str) -> (ClaudeLinkErrorCode, String) {
        let refusal = self.service.submit(input).await.unwrap().unwrap_err();
        (refusal.code, refusal.error)
    }
}
fn param(url: &Url, name: &str) -> String {
    url.search_params().get(name).unwrap_or_default().to_owned()
}

/// start hands out the CLI's Claude.ai authorize URL with a PKCE challenge
#[rt::test(paused)]
async fn start_hands_out_the_authorize_url() {
    let h = setup(200, 200).await;
    let url = h.started();
    assert_eq!(format!("{}{}", url.origin(), url.pathname()), "https://claude.com/cai/oauth/authorize");
    assert_eq!(param(&url, "code"), "true");
    assert_eq!(param(&url, "client_id"), "9d1c250a-e61b-44d9-88ed-5944d1962f5e");
    assert_eq!(param(&url, "response_type"), "code");
    assert_eq!(param(&url, "redirect_uri"), "https://platform.claude.com/oauth/code/callback");
    assert!(param(&url, "scope").split(' ').any(|scope| scope == "user:inference"));
    assert_eq!(param(&url, "code_challenge_method"), "S256");
    assert_ne!(param(&url, "code_challenge"), "");
    assert_ne!(param(&url, "state"), "");
    let status = h.service.status();
    assert_eq!(status.state, AccountLinkState::Linking);
    assert_eq!(status.link.unwrap().expires_at, "2026-10-18T12:15:00.000Z");
    assert_eq!(h.service.start().unwrap_err().code, ClaudeLinkErrorCode::Conflict);
}

/// a pasted code#state becomes a labelled Claude account with the CLI's credentials file
#[rt::test(paused)]
async fn a_pasted_code_becomes_an_account() {
    let h = setup(200, 200).await;
    let url = h.started();
    let state = param(&url, "state");
    assert!(h.service.submit(&format!("  auth-code#{state}\n")).await.unwrap().is_ok());

    let exchange = h.exchanges.borrow()[0].clone();
    assert_eq!(exchange["grant_type"], "authorization_code");
    assert_eq!(exchange["code"], "auth-code");
    assert_eq!(exchange["state"], state);
    assert_eq!(exchange["redirect_uri"], "https://platform.claude.com/oauth/code/callback");
    let challenge = base64::encode_url(crypto::sha256().update(exchange["code_verifier"].as_str().unwrap()).digest());
    assert_eq!(challenge, param(&url, "code_challenge"), "the verifier matches the challenge the authorize URL carried");

    let account = h.accounts.list().accounts.remove(0);
    assert_eq!(account.agent.as_str(), "claude");
    assert_eq!(account.label, "me@example.com");
    assert_eq!(account.email.as_deref(), Some("me@example.com"));
    assert_eq!(account.plan.as_deref(), Some("max"));
    let file = format!("{}/.credentials.json", h.accounts.home_path("claude", &account.id));
    let oauth = json!({
        "accessToken": "claude-at",
        "refreshToken": "claude-rt",
        "expiresAt": date::parse_ms(START).unwrap() + 28_800_000,
        "scopes": ["user:inference", "user:profile"],
        "subscriptionType": "max",
        "rateLimitTier": "default_claude_max_20x"
    });
    assert_eq!(json::parse(&sync::read_file_to_string(&file).unwrap()).unwrap(), json!({ "claudeAiOauth": oauth }));
    assert_eq!(h.service.status(), ClaudeOAuthLinkStatus { state: AccountLinkState::Idle, link: None, last_error: None });
}

/// a failed profile lookup leaves the plan unknown but still links
#[rt::test(paused)]
async fn a_failed_profile_lookup_still_links() {
    let h = setup(200, 500).await;
    let state = param(&h.started(), "state");
    assert!(h.service.submit(&format!("auth-code#{state}")).await.unwrap().is_ok());
    assert_eq!(h.accounts.list().accounts[0].plan, None);
}

/// malformed, foreign, and rejected codes are refused and keep the sign-in pending
#[rt::test(paused)]
async fn bad_codes_keep_the_sign_in_pending() {
    let h = setup(400, 200).await;
    let state = param(&h.started(), "state");
    assert_eq!(h.refused("no-hash-here").await.0, ClaudeLinkErrorCode::Invalid);
    assert_eq!(h.refused("auth-code#someone-elses-state").await.0, ClaudeLinkErrorCode::Invalid);
    assert_eq!(h.exchanges.borrow().len(), 0, "neither reached the token endpoint");

    let (code, error) = h.refused(&format!("auth-code#{state}")).await;
    assert_eq!(code, ClaudeLinkErrorCode::Invalid);
    assert!(error.contains("Invalid code"), "{error}");
    assert_eq!(h.service.status().state, AccountLinkState::Linking);
    assert_eq!(h.accounts.list().accounts, []);
}

/// submitting with nothing pending is refused; an unused sign-in expires
#[rt::test(paused)]
async fn an_unused_sign_in_expires() {
    let h = setup(200, 200).await;
    assert_eq!(h.refused("auth-code#state").await.0, ClaudeLinkErrorCode::Idle);
    h.started();
    time::advance(15 * 60_000).await;
    let status = h.service.status();
    assert_eq!(status.state, AccountLinkState::Idle);
    assert!(status.last_error.unwrap().contains("expired"));
}

/// the pasted code may be the callback URL itself
#[test]
fn the_callback_url_is_a_code() {
    let callback = "https://platform.claude.com/oauth/code/callback?code=abc";
    let expected = ClaudeAuthorizationCode { code: "abc".into(), state: "xyz".into() };
    assert_eq!(parse_claude_authorization_code(&format!("{callback}&state=xyz")), Some(expected));
    assert_eq!(parse_claude_authorization_code(callback), None);
    assert_eq!(parse_claude_authorization_code("#state"), None);
}
