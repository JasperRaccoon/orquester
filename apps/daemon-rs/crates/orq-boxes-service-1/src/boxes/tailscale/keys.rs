//! Port of apps/daemon/src/boxes/tailscale/keys.ts
//!
//! Tailscale for boxes (spec §6), over the Tailscale API v2 with either an API access token (`tskey-api-…`, used as a bearer) or an OAuth
//! client (client credentials → access token, cached until shortly before it expires).
//!
//! - [`TailscaleKeys::mint_auth_key`]: a single-use, pre-authorized, ephemeral auth key tagged `tag:orq-box`; the box joins with
//!   `--hostname orq-<boxId>`.
//! - [`TailscaleKeys::remove_node`]: deletes the box's node(s) by that hostname (only nodes carrying `tag:orq-box`).
//! - [`TailscaleKeysService::check_tailnet_policy`] / [`policy_snippet`]: whether the owner's policy declares the tag and restricts it, and
//!   the snippet the settings page shows. Orquester never edits the policy.
//!
//! Credentials and minted keys never appear in errors or logs. It calls the global `rt::fetch` (through `provider_request`).
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_boxes_1::boxes::contracts::{OkOrMessage, ProviderCallOptions, TailscaleKeys, TailscaleMintAuthKeyOptions, TailscaleRemoveNodeOptions};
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
const DEFAULT_API: &str = "https://api.tailscale.com";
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
    /// Default `-` (the credentials' own tailnet).
    pub tailnet: Option<String>,
    /// Default https://api.tailscale.com.
    pub api_url: Option<String>,
}
impl TailscaleKeysDeps {
    /// The credentials, with every option at its default.
    pub fn new(credentials: Rc<dyn Fn() -> Option<TailscaleCredentials>>) -> Self {
        Self { credentials, tailnet: None, api_url: None }
    }
}

/// How the owner's policy treats boxes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailnetPolicyCheck {
    /// `tagOwners` declares `tag:orq-box`.
    pub tag_owner: bool,
    /// A grant (or ACL) lets `tag:orq-box` reach specific destinations, not everything.
    pub box_grant: bool,
    /// A rule lets `tag:orq-box` (directly or via `*`) reach every destination.
    pub unrestricted: bool,
    /// One line for the settings page.
    pub message: String,
}

/// A minted auth key. Not `Debug`: the key is a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct MintedAuthKey {
    pub id: String,
    pub key: String,
    pub expires: Option<String>,
}

/// [`TailscaleKeys`] with what the settings page and tests need. An `Rc` of it is also an `Rc<dyn TailscaleKeys>`.
#[async_trait(?Send)]
pub trait TailscaleKeysService: TailscaleKeys {
    /// Delete an auth key by id (cleanup of a key a box never used). Missing keys resolve.
    async fn delete_auth_key(&self, key_id: &str, signal: AbortSignal) -> Result<()>;
    /// Mint like [`TailscaleKeys::mint_auth_key`] and also return the key's id and expiry.
    async fn mint_auth_key_detailed(&self, options: TailscaleMintAuthKeyOptions) -> Result<MintedAuthKey>;
    async fn check_tailnet_policy(&self, signal: AbortSignal) -> Result<TailnetPolicyCheck>;
    /// A cheap authenticated read (lists keys) to validate stored credentials; bad ones are `Ok(Err(message))`, `Err` only an abort.
    async fn validate(&self, signal: AbortSignal) -> Result<OkOrMessage>;
}

fn string_list(value: Option<&Value>) -> Vec<&str> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect()
}

/// Whether a source list includes boxes: the tag itself or `*`.
fn covers_boxes(sources: &[&str]) -> bool {
    sources.contains(&TAILSCALE_BOX_TAG) || sources.contains(&"*")
}

/// Whether a destination list is "everything". ACL destinations are `host:port`; grants use `dst` + `ip`.
fn everywhere(destinations: &[&str]) -> bool {
    destinations.iter().any(|destination| *destination == "*" || *destination == "*:*")
}

/// `value.key` of a value TS only cast: reading one off `null` throws.
fn field<'v>(value: &'v Value, key: &str) -> Result<Option<&'v Value>> {
    if value.is_null() {
        return Err(Error::type_error(format!("Cannot read properties of null (reading '{key}')")));
    }
    Ok(value.get(key))
}

/// Evaluate a policy (JSON form of the HuJSON file).
fn evaluate_tailnet_policy(policy: &Value) -> Result<TailnetPolicyCheck> {
    let tag_owner = policy.get("tagOwners").and_then(Value::as_object).is_some_and(|owners| owners.contains_key(TAILSCALE_BOX_TAG));
    let mut box_grant = false;
    let mut unrestricted = false;
    let mut rule = |rule: &Value| {
        let sources = string_list(rule.get("src"));
        if !covers_boxes(&sources) {
            return;
        }
        if everywhere(&string_list(rule.get("dst"))) {
            unrestricted = true;
        } else if sources.contains(&TAILSCALE_BOX_TAG) {
            box_grant = true;
        }
    };
    for grant in policy.get("grants").and_then(Value::as_array).into_iter().flatten() {
        field(grant, "src")?;
        rule(grant);
    }
    for acl in policy.get("acls").and_then(Value::as_array).into_iter().flatten() {
        if field(acl, "action")?.is_some_and(|action| action.as_str() != Some("accept")) {
            continue;
        }
        rule(acl);
    }
    let message = if !tag_owner {
        format!("The tailnet policy does not declare {TAILSCALE_BOX_TAG} in tagOwners; paste the snippet below.")
    } else if unrestricted {
        format!("The tailnet policy lets {TAILSCALE_BOX_TAG} reach every device; restrict it with the grant below.")
    } else if !box_grant {
        format!("The tailnet policy has no grant for {TAILSCALE_BOX_TAG}; boxes cannot reach the daemon yet.")
    } else {
        format!("The tailnet policy declares {TAILSCALE_BOX_TAG} and restricts what it can reach.")
    };
    Ok(TailnetPolicyCheck { tag_owner, box_grant, unrestricted, message })
}

/// The policy snippet for the settings page: declare the tag, name the daemon host, and grant boxes only the daemon's ports. Merge it into
/// the existing `hosts`, `tagOwners` and `grants`.
pub fn policy_snippet(daemon_host_alias: &str, ports: &[u16], daemon_tailnet_ip: Option<&str>) -> String {
    let alias = if rt::re!(r"^[a-z0-9][a-z0-9-]*$", "i").test(daemon_host_alias) { daemon_host_alias } else { "orq-host" };
    let ip = daemon_tailnet_ip.filter(|ip| rt::re!(r"^[0-9a-f:.]+$", "i").test(ip)).unwrap_or("<this machine's Tailscale IP, 100.x.y.z>");
    let ports = if ports.is_empty() { &[443] } else { ports };
    let port_list = ports.iter().map(|port| format!("\"tcp:{port}\"")).collect::<Vec<_>>().join(", ");
    format!(
        r#"// Orquester: the daemon host, for box VMs.
"hosts": {{
  "{alias}": "{ip}",
}},

// Orquester: box VMs join tagged {TAILSCALE_BOX_TAG}.
"tagOwners": {{
  "{TAILSCALE_BOX_TAG}": ["autogroup:admin"],
}},

"grants": [
  // Orquester box VMs may only reach the Orquester daemon.
  {{"src": ["{TAILSCALE_BOX_TAG}"], "dst": ["{alias}"], "ip": [{port_list}]}},
  // If a rule has "src": ["*"], change it to ["autogroup:member"] so boxes stay restricted.
],"#
    )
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
    api_url: String,
    /// As a path segment.
    tailnet: String,
    oauth_cache: RefCell<Option<OauthToken>>,
}

/// The keys of the tailnet the credentials belong to.
pub fn create_tailscale_keys(deps: TailscaleKeysDeps) -> Rc<dyn TailscaleKeysService> {
    Rc::new(ApiKeys {
        credentials: deps.credentials,
        api_url: deps.api_url.as_deref().unwrap_or(DEFAULT_API).trim_end_matches('/').to_owned(),
        tailnet: encode_uri_component(deps.tailnet.as_deref().unwrap_or("-")),
        oauth_cache: RefCell::default(),
    })
}

/// One call of [`ApiKeys::api`]; `Default` is a GET.
#[derive(Default)]
struct ApiRequest {
    method: Option<ProviderMethod>,
    path: String,
    body: Option<Value>,
    ok_statuses: Vec<u16>,
    attempts: Option<u32>,
    accept: Option<&'static str>,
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
                url: format!("{}/api/v2/oauth/token", self.api_url),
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
        let mut headers = IndexMap::from([("Authorization".to_owned(), format!("Bearer {token}"))]);
        if let Some(accept) = request.accept {
            headers.insert("Accept".to_owned(), accept.to_owned());
        }
        let call = ProviderRequest {
            method: request.method,
            url: format!("{}{}", self.api_url, request.path),
            headers,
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
        Ok(self.mint_auth_key_detailed(options).await?.key)
    }
    async fn remove_node(&self, options: TailscaleRemoveNodeOptions) -> Result<()> {
        let hostname = format!("orq-{}", options.box_id);
        let data = self.api(&options.signal, ApiRequest { path: format!("/api/v2/tailnet/{}/devices", self.tailnet), ..Default::default() }).await?;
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

#[async_trait(?Send)]
impl TailscaleKeysService for ApiKeys {
    async fn delete_auth_key(&self, key_id: &str, signal: AbortSignal) -> Result<()> {
        let path = format!("/api/v2/tailnet/{}/keys/{}", self.tailnet, encode_uri_component(key_id));
        self.api(&signal, ApiRequest { method: Some(ProviderMethod::Delete), path, ok_statuses: vec![404], ..Default::default() }).await?;
        Ok(())
    }
    async fn mint_auth_key_detailed(&self, options: TailscaleMintAuthKeyOptions) -> Result<MintedAuthKey> {
        let request = ApiRequest {
            method: Some(ProviderMethod::Post),
            path: format!("/api/v2/tailnet/{}/keys", self.tailnet),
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
        let (Some(id), Some(key)) = (json::get_str(&data, &["id"]), json::get_str(&data, &["key"])) else {
            return Err(Error::new("Tailscale: the key response had no key"));
        };
        Ok(MintedAuthKey { id: id.to_owned(), key: key.to_owned(), expires: json::get_str(&data, &["expires"]).map(str::to_owned) })
    }
    async fn check_tailnet_policy(&self, signal: AbortSignal) -> Result<TailnetPolicyCheck> {
        let request = ApiRequest { path: format!("/api/v2/tailnet/{}/acl", self.tailnet), accept: Some("application/json"), ..Default::default() };
        let data = self.api(&signal, request).await?;
        if !(data.is_object() || data.is_array()) {
            return Err(Error::new("Tailscale: the policy file is not JSON"));
        }
        evaluate_tailnet_policy(&data)
    }
    async fn validate(&self, signal: AbortSignal) -> Result<OkOrMessage> {
        let Err(error) = self.api(&signal, ApiRequest { path: format!("/api/v2/tailnet/{}/keys", self.tailnet), ..Default::default() }).await else {
            return Ok(Ok(()));
        };
        signal.throw_if_aborted()?;
        if matches!(status_of(&error), Some(401 | 403)) {
            return Ok(Err("Tailscale rejected the credentials (or they lack the auth_keys scope)".to_owned()));
        }
        Ok(Err(error.message().to_owned()))
    }
}

#[cfg(test)]
#[path = "keys_test.rs"]
mod keys_test;
