//! Port of apps/daemon/src/boxes/github/oidc.ts
//!
//! GitHub Actions OIDC tokens (spec §5 "Authentication", §11.2): macOS runners prove which dispatch they belong to with a JWT GitHub
//! signs for the job, so the control repo holds no secret.
//!
//! Where a runner sends it:
//! - Downloading `orq-agent`: `GET <daemonUrl>/api/boxes/agent/darwin-arm64` with `Authorization: GitHubOIDC <jwt>` and
//!   `X-Orq-Box-Id: <boxId>` ([`GITHUB_OIDC_AUTH_SCHEME`], [`BOX_ID_HEADER`], parsed by [`parse_github_oidc_authorization`]).
//! - Connecting: `orq-agent` with `ORQ_GITHUB_OIDC=1` requests its own JWT from the runner (`ACTIONS_ID_TOKEN_REQUEST_URL` +
//!   `&audience=<daemon origin>`, bearer `ACTIONS_ID_TOKEN_REQUEST_TOKEN`) for every connect and sends it in `hello` as
//!   `{ kind: "github-oidc", boxId, jwt }`.
//!
//! In both cases the audience is the daemon's origin (`https://host[:port]`, no path), and the daemon checks repository and run id
//! against the dispatch it recorded for the box (`StoredBox.provider_ref`).
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{GithubOidcExpectation, OkOrMessage, VerifyGithubOidc, VerifyGithubOidcOptions};
use rt::abort::AbortSignal;
use rt::crypto::KeyObject;
use rt::fetch::RequestInit;
use rt::url::Url;
use rt::{Deferred, Error, Promise, Result, crypto, json, str16};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub const GITHUB_OIDC_ISSUER: &str = "https://token.actions.githubusercontent.com";
/// `Authorization: GitHubOIDC <jwt>` on box-authenticated HTTP routes.
pub const GITHUB_OIDC_AUTH_SCHEME: &str = "GitHubOIDC";
/// Names the box a GitHub OIDC request is for (the JWT itself only names the run).
pub const BOX_ID_HEADER: &str = "X-Orq-Box-Id";

/// Clock skew tolerated on exp/nbf/iat.
const CLOCK_SKEW_SECONDS: i64 = 60;
/// How long fetched signing keys are trusted before they are fetched again.
const JWKS_TTL_MS: i64 = 60 * 60 * 1000;
/// An unknown `kid` refetches the keys (GitHub rotates them), at most this often.
const JWKS_MIN_REFETCH_MS: i64 = 60 * 1000;
const FETCH_TIMEOUT_MS: i64 = 15_000;

/// What [`parse_github_oidc_authorization`] reads. Not `Debug`: the JWT is a credential.
#[derive(Clone, PartialEq, Eq)]
pub struct GithubOidcAuthorization {
    pub jwt: String,
    pub box_id: String,
}

/// The JWT and box id from `Authorization: GitHubOIDC <jwt>` + `X-Orq-Box-Id`; `None` when the scheme differs.
pub fn parse_github_oidc_authorization(authorization: Option<&str>, box_id_header: Option<&str>) -> Option<GithubOidcAuthorization> {
    let (authorization, box_id) = (str16::trim(authorization?), str16::trim(box_id_header?));
    let found = rt::re!(r"^GitHubOIDC\s+([A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)$", "i").exec(authorization)?;
    if !rt::re!(r"^[A-Za-z0-9-]{8,64}$").test(box_id) {
        return None;
    }
    Some(GithubOidcAuthorization { jwt: found.str(1).to_owned(), box_id: box_id.to_owned() })
}

/// The daemon origin used as audience, from a daemon URL that may carry a base path. Fails on a malformed URL.
pub fn github_oidc_audience(daemon_url: &str) -> Result<String> {
    Ok(Url::parse(daemon_url)?.origin())
}

struct JwtParts {
    header: Value,
    payload: Value,
    signed_data: String,
    signature: Vec<u8>,
}

fn decode_segment(segment: &str) -> Option<Vec<u8>> {
    rt::re!(r"^[A-Za-z0-9_-]*$").test(segment).then(|| rt::base64::decode(segment))
}

/// `None` when it is not a JWT.
fn parse_jwt(jwt: &str) -> Option<JwtParts> {
    let segments: Vec<&str> = jwt.split('.').collect();
    let &[header, payload, signature] = segments.as_slice() else { return None };
    let object = |segment: &str| {
        let value = json::parse(&String::from_utf8_lossy(&decode_segment(segment)?)).ok()?;
        (value.is_object() || value.is_array()).then_some(value)
    };
    Some(JwtParts { header: object(header)?, payload: object(payload)?, signed_data: format!("{header}.{payload}"), signature: decode_segment(signature)? })
}

type Keys = Rc<IndexMap<String, KeyObject>>;

#[derive(Default)]
struct KeyCache {
    keys: RefCell<Keys>,
    fetched_at: Cell<i64>,
    inflight: RefCell<Option<Promise<Result<Keys>>>>,
}

async fn fetch_json(url: &str, signal: &AbortSignal) -> Result<Value> {
    let init = RequestInit {
        headers: vec![("Accept", "application/json")].into(),
        signal: Some(AbortSignal::any(&[signal.clone(), AbortSignal::timeout(FETCH_TIMEOUT_MS)])),
        ..Default::default()
    };
    let response = rt::fetch(url, init).await?;
    if !response.ok() {
        return Err(Error::new(format!("GitHub OIDC: {url} answered HTTP {}", response.status())));
    }
    response.json().await
}

/// `value.key` of a value TS only cast: reading one off `null` throws.
fn field<'v>(value: &'v Value, key: &str) -> Result<Option<&'v Value>> {
    if value.is_null() {
        return Err(Error::type_error(format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(value.get(key))
}

async fn load_keys(issuer: &str, signal: &AbortSignal) -> Result<Keys> {
    let config = fetch_json(&format!("{issuer}/.well-known/openid-configuration"), signal).await?;
    // The keys must come from the issuer's own host.
    let jwks_uri = match field(&config, "jwks_uri")?.and_then(Value::as_str) {
        Some(uri) if Url::parse(uri)?.origin() == Url::parse(issuer)?.origin() => uri,
        _ => return Err(Error::new("GitHub OIDC: the discovery document has no usable jwks_uri")),
    };
    let jwks = fetch_json(jwks_uri, signal).await?;
    let Some(entries) = field(&jwks, "keys")?.and_then(Value::as_array) else { return Err(Error::new("GitHub OIDC: the JWKS has no keys")) };
    let mut keys = IndexMap::new();
    for jwk in entries {
        if field(jwk, "kty")?.and_then(Value::as_str) != Some("RSA") {
            continue;
        }
        let Some(kid) = json::get_str(jwk, &["kid"]) else { continue };
        if jwk.get("use").is_some_and(|usage| usage.as_str() != Some("sig")) {
            continue;
        }
        let mut key = serde_json::Map::from_iter([("kty".to_owned(), Value::from("RSA"))]);
        for name in ["n", "e"] {
            if let Some(value) = jwk.get(name) {
                key.insert(name.to_owned(), value.clone());
            }
        }
        // A malformed key is skipped; tokens signed with it fail as "unknown key".
        if let Ok(key) = crypto::create_public_key_jwk(&key.into()) {
            keys.insert(kid.to_owned(), key);
        }
    }
    Ok(Rc::new(keys))
}

fn claim_string(payload: &Value, name: &str) -> Option<String> {
    payload.get(name).filter(|value| value.is_string() || value.is_number()).map(json::string)
}

/// Why the claims are not the expected ones.
fn check_claims(payload: &Value, expectation: &GithubOidcExpectation, issuer: &str, now_seconds: i64) -> Option<&'static str> {
    let (now, skew) = (now_seconds as f64, CLOCK_SKEW_SECONDS as f64);
    if json::get_str(payload, &["iss"]) != Some(issuer) {
        return Some("the token was not issued by GitHub Actions");
    }
    let audiences = match payload.get("aud") {
        Some(Value::Array(audiences)) => audiences.as_slice(),
        Some(audience) => std::slice::from_ref(audience),
        None => &[],
    };
    if !audiences.iter().any(|audience| audience.as_str() == Some(&expectation.audience)) {
        return Some("the token's audience is not this daemon");
    }
    if json::get_num(payload, &["exp"]).is_none_or(|exp| exp + skew < now) {
        return Some("the token has expired");
    }
    if payload.get("nbf").is_some_and(|nbf| json::num(nbf).is_none_or(|nbf| nbf - skew > now)) {
        return Some("the token is not valid yet");
    }
    if json::get_num(payload, &["iat"]).is_none_or(|iat| iat - skew > now) {
        return Some("the token was issued in the future");
    }
    if claim_string(payload, "repository").is_none_or(|repository| repository.to_lowercase() != expectation.repository.to_lowercase()) {
        return Some("the token is for a different repository");
    }
    if claim_string(payload, "run_id").as_ref() != Some(&expectation.run_id) {
        return Some("the token is for a different workflow run");
    }
    None
}

/// Options of [`create_github_oidc_verifier`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubOidcVerifierOptions {
    /// Default [`GITHUB_OIDC_ISSUER`].
    pub issuer: Option<String>,
}

/// A [`VerifyGithubOidc`] with its own signing-key cache (discovery → JWKS, cached for an hour, refetched early when a token names an
/// unknown key). Failure messages never quote the token. It fetches through the global `rt::fetch`; `Err` only once its signal aborted.
pub fn create_github_oidc_verifier(options: GithubOidcVerifierOptions) -> VerifyGithubOidc {
    let verifier = Rc::new(Verifier {
        issuer: options.issuer.as_deref().unwrap_or(GITHUB_OIDC_ISSUER).trim_end_matches('/').to_owned(),
        cache: KeyCache::default(),
    });
    Rc::new(move |jwt, expectation, options| {
        let verifier = verifier.clone();
        Box::pin(async move { verifier.verify(&jwt, &expectation, options).await })
    })
}

struct Verifier {
    issuer: String,
    cache: KeyCache,
}
impl Verifier {
    /// The keys as fetched now, or by whoever is fetching them.
    fn refresh(self: &Rc<Self>, signal: AbortSignal, now: i64) -> Promise<Result<Keys>> {
        if let Some(inflight) = &*self.cache.inflight.borrow() {
            return inflight.clone();
        }
        let done = Deferred::new();
        let inflight = done.promise();
        self.cache.inflight.replace(Some(inflight.clone()));
        let this = self.clone();
        rt::spawn(async move {
            let loaded = load_keys(&this.issuer, &signal).await;
            if let Ok(keys) = &loaded {
                this.cache.keys.replace(keys.clone());
                this.cache.fetched_at.set(now);
            }
            this.cache.inflight.take();
            done.resolve(loaded);
        })
        .detach();
        inflight
    }

    async fn verify(self: Rc<Self>, jwt: &str, expectation: &GithubOidcExpectation, options: VerifyGithubOidcOptions) -> Result<OkOrMessage> {
        let refuse = |message: &str| Ok(Err(message.to_owned()));
        let now = options.now.map_or_else(rt::time::now_ms, |now| now());
        let Some(parts) = parse_jwt(jwt) else { return refuse("not a JWT") };
        if json::get_str(&parts.header, &["alg"]) != Some("RS256") {
            return refuse("unsupported token algorithm");
        }
        let Some(kid) = json::get_str(&parts.header, &["kid"]) else { return refuse("the token names no signing key") };

        let age = now - self.cache.fetched_at.get();
        let mut key = if age < JWKS_TTL_MS { self.cache.keys.borrow().get(kid).cloned() } else { None };
        if key.is_none() && (age >= JWKS_MIN_REFETCH_MS || self.cache.keys.borrow().is_empty()) {
            key = match self.refresh(options.signal.clone(), now).await {
                Ok(keys) => keys.get(kid).cloned(),
                Err(error) => {
                    options.signal.throw_if_aborted()?;
                    return refuse(&format!("could not fetch GitHub's signing keys: {}", error.message()));
                }
            };
        }
        let Some(key) = key else { return refuse("the token is signed with an unknown key") };

        if !crypto::verify(Some("RSA-SHA256"), parts.signed_data.as_bytes(), &key, &parts.signature)? {
            return refuse("the token signature is invalid");
        }
        Ok(match check_claims(&parts.payload, expectation, &self.issuer, now.div_euclid(1000)) {
            None => Ok(()),
            Some(problem) => Err(problem.to_owned()),
        })
    }
}

thread_local! {
    static DAEMON_VERIFIER: VerifyGithubOidc = create_github_oidc_verifier(GithubOidcVerifierOptions::default());
}

/// The daemon-wide verifier (one key cache), TS's `verifyGithubOidc` constant.
pub fn verify_github_oidc() -> VerifyGithubOidc {
    DAEMON_VERIFIER.with(Clone::clone)
}

#[cfg(test)]
#[path = "oidc_test.rs"]
mod oidc_test;
