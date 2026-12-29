//! Port of apps/daemon/src/boxes/tailscale/keys.ts
//!
//! Tailscale for boxes, over the Tailscale API v2 with either an API access token (`tskey-api-…`, used as a bearer) or an OAuth
//! client (client credentials → access token, cached until shortly before it expires).
//!
//! - [`TailscaleKeys::mint_auth_key`]: a single-use, pre-authorized, ephemeral auth key tagged `tag:orq-box`; the box joins with
//!   `--hostname orq-<boxId>`.
//! - [`TailscaleKeys::remove_node`]: deletes the box's node(s) by that hostname (only nodes carrying `tag:orq-box`).
//!
//! Credentials and minted keys never appear in errors or logs. It calls the global `rt::fetch` (through `provider_request`).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{ProviderCallOptions, TailscaleKeys, TailscaleMintAuthKeyOptions, TailscaleRemoveNodeOptions};
use orq_boxes_providers_1::boxes::providers::http::{ProviderHttpError, ProviderMethod, ProviderRequest, provider_request};
use rt::abort::AbortSignal;
use rt::time::now_ms;
use rt::uri::encode_uri_component;
use rt::url::UrlSearchParams;
use rt::{Error, Result, json, str16};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;

pub const TAILSCALE_BOX_TAG: &str = "tag:orq-box";
const PROVIDER: &str = "Tailscale";
const API_URL: &str = "https://api.tailscale.com";
/// `-` is the credentials' own tailnet.
const TAILNET_PATH: &str = "/api/v2/tailnet/-";
/// Refresh an OAuth access token this long before it expires.
const OAUTH_EXPIRY_MARGIN_MS: i64 = 60_000;
/// Tailscale caps key descriptions at 50 characters.
const DESCRIPTION_MAX: i64 = 50;

/// How to authenticate at Tailscale's API. Not `Debug`: it holds secrets.
#[derive(Clone, PartialEq, Eq)]
pub enum TailscaleCredentials {
    ApiToken { api_token: String },
    OauthClient { oauth_client_id: String, oauth_client_secret: String },
}

/// What [`create_tailscale_keys`] uses.
#[derive(Clone)]
pub struct TailscaleKeysDeps {
    /// Read on every call, so credential changes in the settings take effect at once.
    pub credentials: Rc<dyn Fn() -> Option<TailscaleCredentials>>,
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
}

/// `value.key` of a value TS only cast: reading one off `null` throws.
fn field<'v>(value: &'v Value, key: &str) -> Result<Option<&'v Value>> {
    if value.is_null() {
        return Err(Error::type_error(format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(value.get(key))
}

/// An OAuth client's access token, with the epoch ms it expires at.
#[derive(Clone)]
struct OauthToken {
    client_id: String,
    token: String,
    expires_at: i64,
}

struct ApiKeys {
    credentials: Rc<dyn Fn() -> Option<TailscaleCredentials>>,
    oauth_cache: RefCell<Option<OauthToken>>,
}

/// The keys of the tailnet the credentials belong to.
pub fn create_tailscale_keys(deps: TailscaleKeysDeps) -> Rc<dyn TailscaleKeys> {
    Rc::new(ApiKeys { credentials: deps.credentials, oauth_cache: RefCell::default() })
}

/// One call of [`ApiKeys::api`]; `Default` is a GET.
#[derive(Default)]
struct ApiRequest {
    method: Option<ProviderMethod>,
    path: String,
    body: Option<Value>,
    ok_statuses: Vec<u16>,
    attempts: Option<u32>,
}

/// The HTTP status a failed call carries.
fn status_of(error: &Error) -> Option<u16> {
    error.downcast_ref::<ProviderHttpError>().map(|error| error.status)
}

impl ApiKeys {
    async fn access_token(&self, signal: &AbortSignal) -> Result<String> {
        let (client_id, client_secret) = match (self.credentials)() {
            None => return Err(Error::new("Tailscale is not configured")),
            Some(TailscaleCredentials::ApiToken { api_token }) => return Ok(api_token),
            Some(TailscaleCredentials::OauthClient { oauth_client_id, oauth_client_secret }) => (oauth_client_id, oauth_client_secret),
        };
        if let Some(cached) = &*self.oauth_cache.borrow()
            && cached.client_id == client_id
            && cached.expires_at.saturating_sub(OAUTH_EXPIRY_MARGIN_MS) > now_ms()
        {
            return Ok(cached.token.clone());
        }
        let form = [("client_id", client_id.as_str()), ("client_secret", &client_secret), ("grant_type", "client_credentials")];
        let response = provider_request(
            PROVIDER,
            ProviderRequest {
                method: Some(ProviderMethod::Post),
                url: format!("{API_URL}/api/v2/oauth/token"),
                headers: IndexMap::from([("Content-Type".to_owned(), "application/x-www-form-urlencoded".to_owned())]),
                body: Some(UrlSearchParams::from_pairs(form).to_string().into()),
                ..Default::default()
            },
            &ProviderCallOptions { signal: signal.clone() },
        )
        .await?;
        let Some(token) = json::non_empty(json::get_str(&response.data, &["access_token"])) else {
            return Err(Error::new("Tailscale: the OAuth token response had no access token"));
        };
        let expires_in = json::get_num(&response.data, &["expires_in"]).unwrap_or(3600.0);
        let expires_at = (now_ms() as f64 + expires_in * 1000.0) as i64;
        self.oauth_cache.replace(Some(OauthToken { client_id, token: token.to_owned(), expires_at }));
        Ok(token.to_owned())
    }

    /// The answer's body.
    async fn api(&self, signal: &AbortSignal, request: ApiRequest) -> Result<Value> {
        let token = self.access_token(signal).await?;
        let call = ProviderRequest {
            method: request.method,
            url: format!("{API_URL}{}", request.path),
            headers: IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]),
            body: request.body,
            ok_statuses: request.ok_statuses,
            attempts: request.attempts,
            ..Default::default()
        };
        match provider_request(PROVIDER, call, &ProviderCallOptions { signal: signal.clone() }).await {
            Ok(response) => Ok(response.data),
            Err(error) => {
                // A revoked or expired cached OAuth token: forget it so the next call mints a new one.
                if status_of(&error) == Some(401) {
                    self.oauth_cache.take();
                }
                Err(error)
            }
        }
    }
}

#[async_trait(?Send)]
impl TailscaleKeys for ApiKeys {
    async fn mint_auth_key(&self, options: TailscaleMintAuthKeyOptions) -> Result<String> {
        let request = ApiRequest {
            method: Some(ProviderMethod::Post),
            path: format!("{TAILNET_PATH}/keys"),
            body: Some(json!({
                "capabilities": {
                    "devices": { "create": { "reusable": false, "ephemeral": true, "preauthorized": true, "tags": [TAILSCALE_BOX_TAG] } }
                },
                "expirySeconds": options.ttl_seconds.max(60),
                "description": str16::slice(&format!("orq box {}", options.box_id), 0, DESCRIPTION_MAX),
            })),
            // Not idempotent: a retried create could leave a second live key.
            attempts: Some(1),
            ..Default::default()
        };
        let data = self.api(&options.signal, request).await?;
        match json::get_str(&data, &["key"]) {
            Some(key) => Ok(key.to_owned()),
            None => Err(Error::new("Tailscale: the key response had no key")),
        }
    }
    async fn remove_node(&self, options: TailscaleRemoveNodeOptions) -> Result<()> {
        let hostname = format!("orq-{}", options.box_id);
        let data = self.api(&options.signal, ApiRequest { path: format!("{TAILNET_PATH}/devices"), ..Default::default() }).await?;
        let devices = match data.get("devices") {
            None | Some(Value::Null) => &[],
            Some(Value::Array(devices)) => devices.as_slice(),
            Some(_) => return Err(Error::type_error("((intermediate value) ?? []).filter is not a function")),
        };
        let mut matches = Vec::new();
        for device in devices {
            let name = field(device, "name")?.and_then(Value::as_str).unwrap_or("");
            let named = json::get_str(device, &["hostname"]) == Some(&hostname) || name == hostname || name.starts_with(&format!("{hostname}."));
            // Only ever delete box nodes: a device without the tag is someone's machine.
            if named && string_list(device.get("tags")).contains(&TAILSCALE_BOX_TAG) {
                matches.push(device);
            }
        }
        for device in matches {
            let Some(id) = json::get_str(device, &["nodeId"]).or_else(|| json::get_str(device, &["id"])) else { continue };
            let path = format!("/api/v2/device/{}", encode_uri_component(id));
            self.api(&options.signal, ApiRequest { method: Some(ProviderMethod::Delete), path, ok_statuses: vec![404], ..Default::default() }).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "keys_test.rs"]
mod keys_test;
