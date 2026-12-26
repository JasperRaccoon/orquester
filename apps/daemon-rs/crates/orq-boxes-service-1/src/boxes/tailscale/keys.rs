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
use orq_boxes_1::boxes::contracts::{OkOrMessage, TailscaleKeys, TailscaleMintAuthKeyOptions, TailscaleRemoveNodeOptions};
use rt::Result;
use rt::abort::AbortSignal;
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

/// The policy snippet for the settings page: declare the tag, name the daemon host, and grant boxes only the daemon's ports. Merge it into
/// the existing `hosts`, `tagOwners` and `grants`.
pub fn policy_snippet(daemon_host_alias: &str, ports: &[u16], daemon_tailnet_ip: Option<&str>) -> String {
    todo!()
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
    todo!()
}

#[async_trait(?Send)]
impl TailscaleKeys for ApiKeys {
    async fn mint_auth_key(&self, options: TailscaleMintAuthKeyOptions) -> Result<String> {
        Ok(self.mint_auth_key_detailed(options).await?.key)
    }
    async fn remove_node(&self, options: TailscaleRemoveNodeOptions) -> Result<()> {
        todo!()
    }
}

#[async_trait(?Send)]
impl TailscaleKeysService for ApiKeys {
    async fn delete_auth_key(&self, key_id: &str, signal: AbortSignal) -> Result<()> {
        todo!()
    }
    async fn mint_auth_key_detailed(&self, options: TailscaleMintAuthKeyOptions) -> Result<MintedAuthKey> {
        todo!()
    }
    async fn check_tailnet_policy(&self, signal: AbortSignal) -> Result<TailnetPolicyCheck> {
        todo!()
    }
    async fn validate(&self, signal: AbortSignal) -> Result<OkOrMessage> {
        todo!()
    }
}
