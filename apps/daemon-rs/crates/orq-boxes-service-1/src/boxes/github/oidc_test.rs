//! Port of apps/daemon/src/boxes/github/oidc.test.ts
use super::*;
use rt::crypto::{generate_key_pair_rsa};
use rt::fetch::{FetchOverrideGuard, Response, fetch_fn, override_fetch};
use serde_json::json;
use std::sync::LazyLock;

/// 2026-10-20T12:00:00Z.
fn now() -> i64 {
    rt::date::utc(2026, 9, 20, 12, 0, 0, 0)
}
fn now_s() -> i64 {
    now() / 1000
}
fn expected() -> GithubOidcExpectation {
    GithubOidcExpectation {
        repository: "Arakuma-Studio/orquester-macos-boxes".into(),
        run_id: "1234567890".into(),
        audience: "https://orq.example.com:8443".into(),
    }
}

/// A private key and its public JWK.
struct Pair {
    private_key: KeyObject,
    jwk: Value,
}
fn key_pair() -> Pair {
    let pair = generate_key_pair_rsa(2048).unwrap();
    Pair { private_key: pair.private_key, jwk: pair.public_key.export_jwk() }
}
static PRIMARY: LazyLock<Pair> = LazyLock::new(key_pair);
static OTHER: LazyLock<Pair> = LazyLock::new(key_pair);

/// `{ ...jwk, ...more }`.
fn with(jwk: &Value, more: Value) -> Value {
    let mut jwk = jwk.as_object().unwrap().clone();
    json::spread(&mut jwk, &more);
    jwk.into()
}

fn signed(claims: Value, kid: &str, key: &KeyObject, alg: &str) -> String {
    let header = json!({ "alg": alg, "typ": "JWT", "kid": kid });
    let expect = expected();
    let payload = json!({
        "iss": GITHUB_OIDC_ISSUER,
        "aud": expect.audience,
        "repository": expect.repository,
        "run_id": expect.run_id,
        "iat": now_s() - 10,
        "nbf": now_s() - 10,
        "exp": now_s() + 300,
    });
    let encode = |value: &Value| rt::base64::encode_url(json::stringify(value));
    let data = format!("{}.{}", encode(&header), encode(&with(&payload, claims)));
    let signature = crypto::sign(Some("RSA-SHA256"), data.as_bytes(), key).unwrap();
    format!("{data}.{}", rt::base64::encode_url(signature))
}
fn jwt(claims: Value) -> String {
    signed(claims, "key-1", &PRIMARY.private_key, "RS256")
}

/// A fetch serving GitHub's discovery document and a JWKS; counts JWKS fetches.
struct FakeGithub {
    keys: Rc<RefCell<Vec<Value>>>,
    jwks_fetches: Rc<Cell<usize>>,
    _fetch: FetchOverrideGuard,
}
fn fake_github(keys: Vec<Value>) -> FakeGithub {
    let keys = Rc::new(RefCell::new(keys));
    let count = Rc::new(Cell::new(0));
    let (current, counted) = (keys.clone(), count.clone());
    let fetch = override_fetch(fetch_fn(move |url, _| {
        let answer = if url == format!("{GITHUB_OIDC_ISSUER}/.well-known/openid-configuration") {
            Response::from_json(&json!({ "issuer": GITHUB_OIDC_ISSUER, "jwks_uri": format!("{GITHUB_OIDC_ISSUER}/.well-known/jwks") }), ())
        } else if url == format!("{GITHUB_OIDC_ISSUER}/.well-known/jwks") {
            counted.set(counted.get() + 1);
            Response::from_json(&json!({ "keys": *current.borrow() }), ())
        } else {
            Response::new("not found", 404)
        };
        async move { answer }
    }));
    FakeGithub { keys, jwks_fetches: count, _fetch: fetch }
}

fn at(clock: impl Fn() -> i64 + 'static) -> VerifyGithubOidcOptions {
    VerifyGithubOidcOptions { signal: AbortSignal::never(), now: Some(Rc::new(clock)) }
}
async fn check(verify: &VerifyGithubOidc, token: &str) -> OkOrMessage {
    verify(token.to_owned(), expected(), at(now)).await.unwrap()
}

/// accepts a correctly signed token for the expected run and caches the keys
#[rt::test]
async fn accepts_a_correctly_signed_token_and_caches_the_keys() {
    let github = fake_github(vec![with(&PRIMARY.jwk, json!({ "kid": "key-1", "use": "sig", "alg": "RS256" }))]);
    let verify = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
    assert_eq!(check(&verify, &jwt(json!({}))).await, Ok(()));
    // Repository names compare case-insensitively; a numeric run_id claim is accepted.
    assert_eq!(check(&verify, &jwt(json!({ "repository": "arakuma-studio/Orquester-macOS-boxes", "run_id": 1234567890 }))).await, Ok(()));
    assert_eq!(check(&verify, &jwt(json!({ "aud": ["other", expected().audience] }))).await, Ok(()));
    assert_eq!(github.jwks_fetches.get(), 1);
}

/// rejects wrong claims, bad signatures and unsupported tokens with a reason
#[rt::test]
async fn rejects_wrong_claims_bad_signatures_and_unsupported_tokens() {
    let _github = fake_github(vec![with(&PRIMARY.jwk, json!({ "kid": "key-1" }))]);
    let verify = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
    let cases = [
        (jwt(json!({ "iss": "https://evil.example.com" })), "not issued by GitHub"),
        (jwt(json!({ "aud": "https://other.example.com" })), "audience"),
        (jwt(json!({ "repository": "someone/else" })), "different repository"),
        (jwt(json!({ "run_id": "999" })), "different workflow run"),
        (jwt(json!({ "exp": now_s() - 120 })), "expired"),
        (jwt(json!({ "nbf": now_s() + 300 })), "not valid yet"),
        (jwt(json!({ "iat": now_s() + 300 })), "future"),
        (signed(json!({}), "key-1", &OTHER.private_key, "RS256"), "signature is invalid"),
        (signed(json!({}), "key-1", &PRIMARY.private_key, "HS256"), "algorithm"),
        ("not-a-jwt".to_owned(), "not a JWT"),
        ("a.b".to_owned(), "not a JWT"),
    ];
    for (token, reason) in cases {
        let message = check(&verify, &token).await.unwrap_err();
        assert!(message.contains(reason), "{message}");
        assert!(!message.contains(&token), "the message never quotes the token");
    }
    // Within the skew window: expired 30 s ago still passes.
    assert_eq!(check(&verify, &jwt(json!({ "exp": now_s() - 30 }))).await, Ok(()));
}

/// an unknown kid refetches the keys (rotation), but not more than once a minute
#[rt::test]
async fn an_unknown_kid_refetches_the_keys_at_most_once_a_minute() {
    let github = fake_github(vec![with(&PRIMARY.jwk, json!({ "kid": "key-1" }))]);
    let verify = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
    let clock = Rc::new(Cell::new(now()));
    let reading = clock.clone();
    let options = at(move || reading.get());
    assert_eq!(verify(jwt(json!({})), expected(), options.clone()).await.unwrap(), Ok(()));

    github.keys.replace(vec![with(&PRIMARY.jwk, json!({ "kid": "key-1" })), with(&OTHER.jwk, json!({ "kid": "key-2" }))]);
    let rotated = signed(json!({}), "key-2", &OTHER.private_key, "RS256");
    let refusal = verify(rotated.clone(), expected(), options.clone()).await.unwrap().unwrap_err();
    assert!(refusal.contains("unknown key"), "{refusal}");
    assert_eq!(github.jwks_fetches.get(), 1);

    clock.set(clock.get() + 61_000);
    assert_eq!(verify(rotated, expected(), options).await.unwrap(), Ok(()));
    assert_eq!(github.jwks_fetches.get(), 2);
}

/// a discovery failure is reported, not thrown
#[rt::test]
async fn a_discovery_failure_is_reported_not_thrown() {
    let verify = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
    let _fetch = override_fetch(fetch_fn(|_, _| async { Response::new("down", 503) }));
    let message = check(&verify, &jwt(json!({}))).await.unwrap_err();
    assert!(rt::re!("signing keys.*HTTP 503").test(&message), "{message}");
}

/// the GitHubOIDC authorization header and audience helpers
#[test]
fn the_authorization_header_and_audience_helpers() {
    let token = jwt(json!({}));
    let (ours, id) = (format!("GitHubOIDC {token}"), Some("box-0123456789ab"));
    let parsed = parse_github_oidc_authorization(Some(&ours), id).unwrap();
    assert_eq!((parsed.jwt.as_str(), parsed.box_id.as_str()), (token.as_str(), "box-0123456789ab"));
    assert!(parse_github_oidc_authorization(Some(&format!("Bearer {token}")), id).is_none());
    assert!(parse_github_oidc_authorization(Some(&ours), None).is_none());
    assert!(parse_github_oidc_authorization(Some(&ours), Some("bad id!")).is_none());
    assert_eq!(github_oidc_audience("https://ryzen7700.taila64f1b.ts.net:8443/t4").unwrap(), "https://ryzen7700.taila64f1b.ts.net:8443");
    assert_eq!(github_oidc_audience("https://orq.example.com/").unwrap(), "https://orq.example.com");
}
