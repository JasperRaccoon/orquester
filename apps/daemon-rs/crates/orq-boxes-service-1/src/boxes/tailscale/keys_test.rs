//! Port of apps/daemon/src/boxes/tailscale/keys.test.ts
use super::*;
use rt::fetch::{FetchOverrideGuard, Headers, RequestInit, Response, fetch_fn, override_fetch};
use rt::url::Url;
use std::cell::Cell;
use std::collections::VecDeque;

#[derive(Clone)]
struct Call {
    method: String,
    url: String,
    authorization: Option<String>,
    body: String,
}
type Calls = Rc<RefCell<Vec<Call>>>;

/// A fake Tailscale API: answers by "METHOD path" (`None`: 404) and records every call.
fn fake_api(route: impl Fn(&str, &Call) -> Option<Result<Response>> + 'static) -> (Calls, FetchOverrideGuard) {
    let calls = Calls::default();
    let log = calls.clone();
    let guard = override_fetch(fetch_fn(move |url: String, init: RequestInit| {
        let url = Url::parse(&url).unwrap();
        let call = Call {
            method: init.method.unwrap_or_else(|| "GET".into()),
            url: format!("{}{}", url.pathname(), url.search()),
            authorization: Headers::new(init.headers).unwrap().get("authorization").map(str::to_owned),
            body: init.body.text(),
        };
        log.borrow_mut().push(call.clone());
        let answer = route(&format!("{} {}", call.method, url.pathname()), &call);
        let answer = answer.unwrap_or_else(|| Response::new(json::stringify(&json!({ "message": "not found" })), 404));
        async move { answer }
    }));
    (calls, guard)
}
fn answer(value: Value) -> Option<Result<Response>> {
    Some(Response::from_json(&value, ()))
}

/// Split so secret scanners do not read the fake key as a real one.
const MINTED_KEY: &str = concat!("tskey-auth-", "k123-SECRET");

fn token_keys(token: &'static str) -> Rc<dyn TailscaleKeysService> {
    create_tailscale_keys(TailscaleKeysDeps::new(Rc::new(move || Some(TailscaleCredentials::ApiToken { api_token: token.into() }))))
}
fn mint(box_id: &str, ttl_seconds: i64) -> TailscaleMintAuthKeyOptions {
    TailscaleMintAuthKeyOptions { box_id: box_id.into(), ttl_seconds, signal: AbortSignal::never() }
}

/// mints a single-use, ephemeral, pre-authorized, tagged key with an API token
#[rt::test]
async fn mints_a_tagged_key_with_an_api_token() {
    let (calls, _fetch) = fake_api(|route, _| match route {
        "POST /api/v2/tailnet/-/keys" => answer(json!({ "id": "k123", "key": MINTED_KEY, "expires": "2026-10-20T12:05:00Z" })),
        _ => None,
    });
    let keys = token_keys("tskey-api-TOKEN");
    let key = keys.mint_auth_key(mint("box-0123456789abcdef0123456789abcdef0123456789", 600)).await.unwrap();
    assert_eq!(key, MINTED_KEY);
    assert_eq!(calls.borrow().len(), 1);
    let call = calls.borrow()[0].clone();
    assert_eq!(call.authorization.as_deref(), Some("Bearer tskey-api-TOKEN"));
    let body = json::parse(&call.body).unwrap();
    assert_eq!(
        body["capabilities"],
        json!({ "devices": { "create": { "reusable": false, "ephemeral": true, "preauthorized": true, "tags": ["tag:orq-box"] } } })
    );
    assert_eq!(json::get_int(&body, &["expirySeconds"]), Some(600));
    let description = body["description"].as_str().unwrap();
    assert!(description.starts_with("orq box box-0123"));
    assert!(description.len() <= 50);
}

/// an OAuth client gets an access token once and reuses it until it nearly expires
#[rt::test(paused)]
async fn an_oauth_token_is_reused_until_it_nearly_expires() {
    rt::time::mock_now(1_000_000);
    let issued = Rc::new(Cell::new(0));
    let issuing = issued.clone();
    let (calls, _fetch) = fake_api(move |route, call| match route {
        "POST /api/v2/oauth/token" => {
            issuing.set(issuing.get() + 1);
            let form = UrlSearchParams::parse(&call.body);
            assert_eq!(form.get("grant_type"), Some("client_credentials"));
            assert_eq!(form.get("client_id"), Some("client-id"));
            assert_eq!(form.get("client_secret"), Some("tskey-client-SECRET"));
            answer(json!({ "access_token": format!("oauth-{}", issuing.get()), "expires_in": 3600, "token_type": "Bearer" }))
        }
        "POST /api/v2/tailnet/-/keys" => answer(json!({ "id": "k1", "key": "tskey-auth-1" })),
        "DELETE /api/v2/tailnet/-/keys/k1" => Some(Response::new((), 200)),
        _ => None,
    });
    let keys = create_tailscale_keys(TailscaleKeysDeps::new(Rc::new(|| {
        Some(TailscaleCredentials::OauthClient { oauth_client_id: "client-id".into(), oauth_client_secret: "tskey-client-SECRET".into() })
    })));
    keys.mint_auth_key(mint("box-0123456789ab", 300)).await.unwrap();
    keys.delete_auth_key("k1", AbortSignal::never()).await.unwrap();
    assert_eq!(issued.get(), 1);
    let used: Vec<_> = calls.borrow().iter().filter(|call| !call.url.contains("oauth")).filter_map(|call| call.authorization.clone()).collect();
    assert_eq!(used, ["Bearer oauth-1", "Bearer oauth-1"]);
    rt::time::advance(3_600_000 - 30_000).await; // within the refresh margin
    keys.mint_auth_key(mint("box-0123456789ab", 300)).await.unwrap();
    assert_eq!(issued.get(), 2);
    assert_eq!(calls.borrow().last().unwrap().authorization.as_deref(), Some("Bearer oauth-2"));
}

/// Not in the TS suite: a lifetime beyond an integer's range is an expired token, not an overflow.
#[rt::test]
async fn an_oauth_token_with_an_absurd_lifetime_is_not_reused() {
    let issued = Rc::new(Cell::new(0));
    let issuing = issued.clone();
    let (_calls, _fetch) = fake_api(move |route, _| match route {
        "POST /api/v2/oauth/token" => {
            issuing.set(issuing.get() + 1);
            answer(json!({ "access_token": "oauth", "expires_in": -1e300 }))
        }
        "DELETE /api/v2/tailnet/-/keys/k1" => Some(Response::new((), 200)),
        _ => None,
    });
    let keys = create_tailscale_keys(TailscaleKeysDeps::new(Rc::new(|| {
        Some(TailscaleCredentials::OauthClient { oauth_client_id: "client-id".into(), oauth_client_secret: "tskey-client-SECRET".into() })
    })));
    keys.delete_auth_key("k1", AbortSignal::never()).await.unwrap();
    keys.delete_auth_key("k1", AbortSignal::never()).await.unwrap();
    assert_eq!(issued.get(), 2);
}

/// removeNode deletes only tagged devices named orq-<boxId>
#[rt::test]
async fn remove_node_deletes_only_the_boxs_tagged_devices() {
    let (calls, _fetch) = fake_api(|route, _| match route {
        "GET /api/v2/tailnet/-/devices" => answer(json!({
            "devices": [
                { "id": "1", "nodeId": "n1", "hostname": "orq-box-0123456789ab", "name": "orq-box-0123456789ab.tail1.ts.net", "tags": ["tag:orq-box"] },
                { "id": "2", "nodeId": "n2", "hostname": "laptop", "name": "orq-box-0123456789ab-1.tail1.ts.net", "tags": ["tag:orq-box"] },
                { "id": "3", "nodeId": "n3", "hostname": "orq-box-0123456789ab", "name": "orq-box-0123456789ab-2.tail1.ts.net", "tags": [] },
                { "id": "4", "nodeId": "n4", "hostname": "orq-box-other0000000", "name": "orq-box-other0000000.tail1.ts.net", "tags": ["tag:orq-box"] }
            ]
        })),
        "DELETE /api/v2/device/n1" => Some(Response::new((), 200)),
        _ => None,
    });
    let keys = token_keys("tskey-api-TOKEN");
    keys.remove_node(TailscaleRemoveNodeOptions { box_id: "box-0123456789ab".into(), signal: AbortSignal::never() }).await.unwrap();
    let deleted: Vec<_> = calls.borrow().iter().filter(|call| call.method == "DELETE").map(|call| call.url.clone()).collect();
    assert_eq!(deleted, ["/api/v2/device/n1"]);
}

/// unconfigured credentials and API errors fail without leaking secrets
#[rt::test]
async fn unconfigured_credentials_and_api_errors_do_not_leak_secrets() {
    let unconfigured = create_tailscale_keys(TailscaleKeysDeps::new(Rc::new(|| None)));
    let error = unconfigured.mint_auth_key(mint("box-0123456789ab", 60)).await.unwrap_err();
    assert!(error.message().contains("not configured"));

    let (calls, _fetch) = fake_api(|route, _| match route {
        "GET /api/v2/tailnet/-/keys" => Some(Response::from_json(&json!({ "message": "API token invalid" }), 401)),
        "POST /api/v2/tailnet/-/keys" => {
            Some(Response::from_json(&json!({ "message": "requested tags [tag:orq-box] are invalid or not permitted" }), 400))
        }
        _ => None,
    });
    let keys = token_keys(concat!("tskey-api-", "SECRET-VALUE"));
    assert!(keys.validate(AbortSignal::never()).await.unwrap().is_err());
    let error = keys.mint_auth_key(mint("box-0123456789ab", 60)).await.unwrap_err();
    assert!(error.message().contains("tags [tag:orq-box] are invalid"), "{error:?}");
    assert!(!error.message().contains("SECRET"));
    // A failed create is not retried (it could leave a second key).
    assert_eq!(calls.borrow().iter().filter(|call| call.method == "POST").count(), 1);
}

/// evaluates the tailnet policy
#[rt::test]
async fn evaluates_the_tailnet_policy() {
    let policies = RefCell::new(VecDeque::from([
        json!({
            "hosts": { "orq-host": "100.80.44.62" },
            "tagOwners": { "tag:orq-box": ["autogroup:admin"] },
            "grants": [
                { "src": ["autogroup:member"], "dst": ["*"], "ip": ["*"] },
                { "src": ["tag:orq-box"], "dst": ["orq-host"], "ip": ["tcp:8443"] }
            ]
        }),
        json!({ "tagOwners": { "tag:orq-box": [] }, "grants": [{ "src": ["*"], "dst": ["*"], "ip": ["*"] }] }),
        json!({ "acls": [{ "action": "accept", "src": ["tag:orq-box"], "dst": ["orq-host:8443"] }] }),
        json!({}),
    ]));
    let (calls, _fetch) = fake_api(move |route, _| match route {
        "GET /api/v2/tailnet/-/acl" => answer(policies.borrow_mut().pop_front().unwrap()),
        _ => None,
    });
    let keys = token_keys("tskey-api-TOKEN");
    for expected in [(true, true, false), (true, false, true), (false, true, false), (false, false, false)] {
        let check = keys.check_tailnet_policy(AbortSignal::never()).await.unwrap();
        assert_eq!((check.tag_owner, check.box_grant, check.unrestricted), expected);
    }
    assert_eq!(calls.borrow().len(), 4);
}

/// the policy snippet names the alias, IP and ports
#[test]
fn the_policy_snippet_names_the_alias_ip_and_ports() {
    let snippet = policy_snippet("orq-host", &[8443, 10000], Some("100.80.44.62"));
    assert!(snippet.contains(r#""orq-host": "100.80.44.62""#));
    assert!(snippet.contains(r#""tag:orq-box": ["autogroup:admin"]"#));
    assert!(snippet.contains(r#"{"src": ["tag:orq-box"], "dst": ["orq-host"], "ip": ["tcp:8443", "tcp:10000"]}"#));
    assert!(policy_snippet("bad alias!", &[], None).contains(r#""orq-host": "<this machine's Tailscale IP"#));
}
