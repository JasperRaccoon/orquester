//! Port of apps/daemon/src/boxes/broker/credentials.ts
//!
//! Reading a managed account's credential file for the token broker (spec 2026-10-19 boxes §7): which file each CLI keeps, how to
//! pull ONLY the access token (and the non-secret facts a box CLI needs next to it) out of it, and the fs implementation of
//! [`CredentialFiles`].
//!
//! A grant is always built field by field from the parsed file, never by spreading or copying a parsed object, so a refresh token or
//! an id token can never ride along.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{BoxFsKind, BoxFsStatParams, BoxLendAgent, box_methods};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxAgentId, BoxConnection, BoxConnectionExt, BoxReadFileOptions, BoxRequestOptions};
use orq_root_4::agent_account_identity::{decode_jwt_payload, grok_auth_entry};
use orq_root_4::agent_account_paths::assert_owned_account_home;
use rt::events::Subscription;
use rt::fs::{self, WatchOptions};
use rt::path::{basename, dirname};
use rt::{Result, json, str16};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::rc::Rc;

pub use orq_root_4::agent_account_refresh::{CLAUDE_REFRESH_LOCK_STALE_MS, claude_refresh_lock_paths};

/// [`CREDENTIAL_FILENAME`]'s type: TS `Record<BoxAgentId, string>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CredentialFilename {
    pub claude: &'static str,
    pub codex: &'static str,
    pub grok: &'static str,
}
impl CredentialFilename {
    /// `CREDENTIAL_FILENAME[agent]`.
    pub const fn get(&self, agent: BoxAgentId) -> &'static str {
        match agent {
            BoxAgentId::Claude => self.claude,
            BoxAgentId::Codex => self.codex,
            BoxAgentId::Grok => self.grok,
        }
    }
}

/// The file each CLI keeps its login in, inside the account home (`agent_accounts.rs`).
pub const CREDENTIAL_FILENAME: CredentialFilename = CredentialFilename { claude: ".credentials.json", codex: "auth.json", grok: "auth.json" };

/// The agent's credential file in an account home.
pub fn credential_path(home: &str, agent: BoxAgentId) -> String {
    rt::path::join(&[home, CREDENTIAL_FILENAME.get(agent)])
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// A finite number, in whole milliseconds.
fn epoch_ms(value: Option<&Value>, unit_ms: f64) -> Option<i64> {
    value.and_then(json::num).map(|at| (at * unit_ms) as i64)
}

/// The grant a credential file's text holds, or `None` when the file has no usable access token.
///
/// - Claude: `claudeAiOauth.accessToken` and `expiresAt`; `extra` carries `subscriptionType`, `rateLimitTier` and `scopes`
///   (space-separated). They are not secrets: with them the box can write a `.credentials.json` holding no refresh token that still
///   selects the subscription's default model (the spike found a bare `CLAUDE_CODE_OAUTH_TOKEN` falls back to Sonnet).
/// - Codex: `tokens.access_token`, its JWT `exp`; `extra.chatgptAccountId` from `tokens.account_id` (else the token's
///   `chatgpt_account_id` claim). `app-server`'s `chatgptAuthTokens` login needs nothing else: no id token.
/// - Grok: the preferred `issuer::client` entry's `key` and `expires_at`. `auth_provider_command` needs only
///   `{access_token, expires_in}`; no issuer or client keys.
pub fn grant_from_credentials(agent: BoxAgentId, text: &str) -> Option<AgentTokenGrant> {
    let parsed = json::parse(text).ok()?;
    match agent {
        BoxAgentId::Claude => {
            let oauth = json::get_object(&parsed, &["claudeAiOauth"])?;
            let access_token = non_empty_string(oauth.get("accessToken"))?;
            let mut extra = IndexMap::new();
            for key in ["subscriptionType", "rateLimitTier"] {
                if let Some(value) = non_empty_string(oauth.get(key)) {
                    extra.insert(key.to_owned(), value.to_owned());
                }
            }
            if let Some(scopes) = oauth.get("scopes").and_then(Value::as_array) {
                let scopes: Vec<&str> = scopes.iter().filter_map(|scope| non_empty_string(Some(scope))).collect();
                if !scopes.is_empty() {
                    extra.insert("scopes".to_owned(), scopes.join(" "));
                }
            }
            let expires_at = epoch_ms(oauth.get("expiresAt"), 1.0);
            Some(AgentTokenGrant { access_token: access_token.to_owned(), expires_at, extra: (!extra.is_empty()).then_some(extra) })
        }
        BoxAgentId::Codex => {
            let tokens = json::get_object(&parsed, &["tokens"])?;
            let access_token = non_empty_string(tokens.get("access_token"))?;
            let claims = decode_jwt_payload(access_token);
            let auth = claims.as_ref().and_then(|claims| claims.get(CODEX_AUTH_CLAIM)).and_then(Value::as_object);
            // `chatgptAuthTokens` cannot log in without the workspace id: a file without one is unusable.
            let chatgpt_account_id =
                non_empty_string(tokens.get("account_id")).or_else(|| non_empty_string(auth.and_then(|auth| auth.get("chatgpt_account_id"))))?;
            let expires_at = epoch_ms(claims.as_ref().and_then(|claims| claims.get("exp")), 1000.0);
            let extra = IndexMap::from([("chatgptAccountId".to_owned(), chatgpt_account_id.to_owned())]);
            Some(AgentTokenGrant { access_token: access_token.to_owned(), expires_at, extra: Some(extra) })
        }
        BoxAgentId::Grok => {
            let entry = grok_auth_entry(&parsed)?;
            let access_token = non_empty_string(entry.get("key"))?;
            let expires_at = entry.get("expires_at").and_then(Value::as_str).and_then(rt::date::parse_ms);
            Some(AgentTokenGrant { access_token: access_token.to_owned(), expires_at, extra: None })
        }
    }
}

/// [`BOX_FILE_MARKER`]'s type; flatten it into the object that carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BoxFileMarker {
    pub lent_by: &'static str,
}

/// Marks a file on a box as written by Orquester: a login file or a lent account index. Both CLIs ignore an extra top-level key
/// (`claude auth status` 2.1.307 and `codex login status` 0.163.0, with fake tokens). What lacks it may be someone's real login:
/// [`is_own_box_login`].
pub const BOX_FILE_MARKER: BoxFileMarker = BoxFileMarker { lent_by: "orquester" };

/// Without an expiry from the broker, the file says one hour; the CLI does not refresh either way.
const UNKNOWN_EXPIRY_MS: i64 = 60 * 60_000;

/// [`ClaudeBoxCredentials::claude_ai_oauth`]. It has no field for a refresh token.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeBoxOauth {
    pub access_token: String,
    pub expires_at: i64,
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_tier: Option<String>,
}

/// What [`claude_box_credentials`] answers: the file's JSON.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeBoxCredentials {
    pub claude_ai_oauth: ClaudeBoxOauth,
    /// [`BOX_FILE_MARKER`].
    #[serde(flatten)]
    pub marker: BoxFileMarker,
}

/// The box's `.credentials.json` for a grant (spikes doc (a)): the access token, its expiry and the non-secret `scopes`
/// (space-separated in `extra`), `subscriptionType` and `rateLimitTier` that give the CLI its subscription defaults. NEVER a
/// `refreshToken`: without one the CLI cannot refresh, so it can never race the host's refresher.
pub fn claude_box_credentials(grant: &AgentTokenGrant, now: i64) -> ClaudeBoxCredentials {
    let extra = |key: &str| grant.extra.as_ref().and_then(|extra| extra.get(key));
    let scopes = extra("scopes").map_or("", String::as_str).split(str16::is_whitespace);
    ClaudeBoxCredentials {
        claude_ai_oauth: ClaudeBoxOauth {
            access_token: grant.access_token.clone(),
            expires_at: grant.expires_at.unwrap_or(now + UNKNOWN_EXPIRY_MS),
            scopes: scopes.filter(|scope| !scope.is_empty()).map(str::to_owned).collect(),
            subscription_type: extra("subscriptionType").cloned(),
            rate_limit_tier: extra("rateLimitTier").cloned(),
        },
        marker: BOX_FILE_MARKER,
    }
}

const CODEX_PROFILE_CLAIM: &str = "https://api.openai.com/profile";
const CODEX_PROFILE_EMAIL_CLAIM: &str = "https://api.openai.com/profile.email";
const CODEX_AUTH_CLAIM: &str = "https://api.openai.com/auth";

/// The `id_token` of a lent Codex login: unsigned, built only from the access token's own claims. Codex reads it for the email and
/// plan and treats a file whose token does not parse as signed out. The real id token never leaves the host, and a token that is
/// not a readable JWT gets a parseable one with no claims.
fn synthetic_codex_id_token(access_token: &str) -> String {
    let claims = decode_jwt_payload(access_token).unwrap_or_default();
    let email = match claims.get(CODEX_PROFILE_CLAIM) {
        Some(Value::Object(profile)) => non_empty_string(profile.get("email")),
        _ => non_empty_string(claims.get(CODEX_PROFILE_EMAIL_CLAIM)),
    };
    let mut own = Map::new();
    if let Some(email) = email {
        own.insert("email".to_owned(), email.into());
    }
    if let Some(auth) = claims.get(CODEX_AUTH_CLAIM).filter(|auth| auth.is_object()) {
        own.insert(CODEX_AUTH_CLAIM.to_owned(), auth.clone());
    }
    let part = |value: &Value| rt::base64::encode_url(json::stringify(value));
    format!("{}.{}.sig", part(&json!({ "alg": "none" })), part(&Value::Object(own)))
}

/// A lent Codex login's `auth.json` (lending spec §5). `refresh_token` is `""` because Codex needs the field to parse the file
/// (posting it is refused and consumes nothing); `last_refresh` is the write time, so its age-based refresh does not fire during a
/// lend.
fn codex_box_auth(grant: &AgentTokenGrant, now: i64) -> Value {
    json!({
        "OPENAI_API_KEY": null,
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": synthetic_codex_id_token(&grant.access_token),
            "access_token": grant.access_token,
            "refresh_token": "",
            "account_id": grant.extra.as_ref().and_then(|extra| extra.get("chatgptAccountId")),
        },
        "last_refresh": rt::date::iso(now),
        "lentBy": BOX_FILE_MARKER.lent_by,
    })
}

/// What [`box_login_file`] answers.
#[derive(Clone, PartialEq, Eq)]
pub struct BoxLoginFile {
    /// Inside the account home.
    pub filename: &'static str,
    pub content: String,
}

/// A lent login: the file name inside the account home, and what it holds (no refresh token, no real id token).
pub fn box_login_file(agent: BoxLendAgent, grant: &AgentTokenGrant, now: i64) -> BoxLoginFile {
    let (filename, login) = match agent {
        BoxLendAgent::Claude => (CREDENTIAL_FILENAME.claude, json::stringify(&claude_box_credentials(grant, now))),
        BoxLendAgent::Codex => (CREDENTIAL_FILENAME.codex, json::stringify(&codex_box_auth(grant, now))),
    };
    BoxLoginFile { filename, content: format!("{login}\n") }
}

/// Exactly what a daemon wrote before [`BOX_FILE_MARKER`]: `claudeAiOauth` alone, with only these fields.
fn is_unmarked_claude_box_login(login: &Map<String, Value>) -> bool {
    let Some(oauth) = login.get("claudeAiOauth").and_then(Value::as_object).filter(|_| login.len() == 1) else { return false };
    const REQUIRED: [&str; 3] = ["accessToken", "expiresAt", "scopes"];
    REQUIRED.iter().all(|field| oauth.contains_key(*field))
        && oauth.keys().all(|field| REQUIRED.contains(&field.as_str()) || field == "subscriptionType" || field == "rateLimitTier")
}

/// Whether a login file found on a box is one Orquester wrote, so it may be replaced or removed. It must say so: an
/// access-token-only file can be a real login too, and may hold more than the token. Never ours: the account's refresh token or an
/// API key in it (someone signed in over ours), or the very bytes of the host's login, which on a machine paired on this host is
/// that same file.
pub fn is_own_box_login(text: &str, host_login: Option<&str>) -> bool {
    if Some(text) == host_login {
        return false;
    }
    let Ok(Value::Object(parsed)) = json::parse(text) else { return false };
    if non_empty_string(parsed.get("OPENAI_API_KEY")).is_some() {
        return false;
    }
    let refresh_token = |login: &str, field: &str| non_empty_string(parsed.get(login).and_then(Value::as_object).and_then(|login| login.get(field)));
    if refresh_token("claudeAiOauth", "refreshToken").or_else(|| refresh_token("tokens", "refresh_token")).is_some() {
        return false;
    }
    parsed.get("lentBy").and_then(Value::as_str) == Some(BOX_FILE_MARKER.lent_by) || is_unmarked_claude_box_login(&parsed)
}

/// The largest file on a box taken for one of ours (a login and an index are small).
const MAX_OWN_FILE_BYTES: i64 = 1024 * 1024;

/// What [`read_own_box_file`] found: TS `string | null | typeof NOT_OURS`.
#[derive(Clone, PartialEq, Eq)]
pub enum OwnBoxFile {
    /// Nothing is there.
    Absent,
    /// TS `NOT_OURS`: it cannot be one of ours (a symlink, a folder, too large, unreadable).
    NotOurs,
    Text(String),
}

/// A box file's text, unless it is absent or cannot be ours. Fails only when the link is gone.
pub async fn read_own_box_file(connection: &dyn BoxConnection, path: &str) -> Result<OwnBoxFile> {
    let read = async {
        let params = BoxFsStatParams { path: path.to_owned(), follow_symlinks: Some(false) };
        let Some(stats) = connection.request(box_methods::FsStat, params, BoxRequestOptions::default()).await? else {
            return Ok(OwnBoxFile::Absent);
        };
        if stats.kind != BoxFsKind::File || stats.size > MAX_OWN_FILE_BYTES {
            return Ok(OwnBoxFile::NotOurs);
        }
        let bytes = connection.read_file(path, BoxReadFileOptions::default()).await?.collect_bytes().await?;
        Ok(OwnBoxFile::Text(rt::buffer::into_utf8(bytes)))
    };
    match read.await {
        Err(_) if connection.connected() => Ok(OwnBoxFile::NotOurs),
        result => result,
    }
}

/// Owned account-home file operations used by the broker and host credential watch.
#[async_trait(?Send)]
pub trait CredentialFiles {
    /// `assert_owned_account_home`: the home is the account's own, not a symlink, marker matches. Fails otherwise, with an
    /// `AgentAccountError`.
    async fn assert_owned_home(&self, agent: BoxAgentId, account_id: &str, home: &str) -> Result<()>;
    /// The file's text, or `None` when it does not exist.
    async fn read(&self, path: &str) -> Result<Option<String>>;
    /// Whole milliseconds (rounded down) since the newest of `paths` was modified; `None` when none exists.
    async fn age_of_newest(&self, paths: &[String]) -> Option<i64>;
    /// Calls `on_change` whenever `path` is created, rewritten or replaced by a rename (the CLIs and the daemon refresher do both),
    /// until the subscription's `off()`; dropping it does not unsubscribe.
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription;
}

/// The [`CredentialFiles`] of the accounts under `accounts_dir`.
pub fn node_credential_files(accounts_dir: &str) -> Rc<dyn CredentialFiles> {
    Rc::new(NodeCredentialFiles { accounts_dir: accounts_dir.to_owned() })
}

struct NodeCredentialFiles {
    accounts_dir: String,
}
#[async_trait(?Send)]
impl CredentialFiles for NodeCredentialFiles {
    async fn assert_owned_home(&self, agent: BoxAgentId, account_id: &str, home: &str) -> Result<()> {
        assert_owned_account_home(&self.accounts_dir, agent.as_str(), account_id, home).await
    }

    async fn read(&self, path: &str) -> Result<Option<String>> {
        match fs::read_file_to_string(path).await {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.code() == Some("ENOENT") => Ok(None),
            Err(error) => Err(error),
        }
    }

    async fn age_of_newest(&self, paths: &[String]) -> Option<i64> {
        let mut newest: Option<f64> = None;
        for path in paths {
            if let Ok(stats) = fs::lstat(path).await
                && newest.is_none_or(|newest| stats.mtime_ms() > newest)
            {
                newest = Some(stats.mtime_ms());
            }
        }
        newest.map(|newest| (rt::time::now_ms() as f64 - newest).max(0.0) as i64)
    }

    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        // The directory, not the file: a rename-replace gives the file a new inode, which a watch on the old one would never report.
        let name = basename(path).to_owned();
        let listener = move |event: &fs::FsEvent| {
            if event.filename == name {
                on_change();
            }
        };
        let Ok(watcher) = fs::watch(&dirname(path), WatchOptions::default(), listener) else { return Subscription::new(|| {}) };
        // A watch that dies (the home was removed) only loses the early wake-up; the caller's deadline still ends the wait.
        let failed = watcher.clone();
        let on_error = watcher.on_error(move |_| failed.close());
        Subscription::new(move || {
            // The listener holds the watcher: left on, it would keep every closed one for good.
            on_error.off();
            watcher.close();
        })
    }
}

#[cfg(test)]
#[path = "credentials_test.rs"]
mod credentials_test;
