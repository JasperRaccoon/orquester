//! Port of packages/config/src/index.ts: `agent-accounts.json`, `accounts.json` and `workspaces.json`.
use super::paths::{daemon_config_dir, join_path};
use rt::json::{self, Value};
use rt::{num, re, string_enum};
use serde::{Deserialize, Serialize};
use serde_json::json;
use zod::{Val, z};

// agent-accounts.json (managed per-agent accounts; daemon-side). Unknown keys are kept at every level (`passthrough`), so a newer
// build's survive a rewrite.

type Map = json::Map<String, Value>;

string_enum! {
    /// The agents with managed accounts.
    pub enum AgentAccountAgent {
        Claude = "claude",
        Codex = "codex",
        Grok = "grok",
    }
}

zod::schema! {
    pub static AGENT_ACCOUNT_SCHEMA = z::object([
        ("id", z::string()),
        ("agent", z::enum_(["claude", "codex", "grok"])),
        ("label", z::string()),
        ("email", z::string().nullable().default(Value::Null)),
        ("plan", z::string().nullable().default(Value::Null)),
        ("needsReauth", z::boolean().default(false)),
        ("createdAt", z::string()),
        ("importedAt", z::string()),
    ])
    .passthrough();

    pub static AGENT_ACCOUNTS_SCHEMA = z::object([
        ("accounts", z::array(AGENT_ACCOUNT_SCHEMA.clone()).default(json!([]))),
        (
            "defaults",
            z::object([
                ("claude", z::string().nullable().default(Value::Null)),
                ("codex", z::string().nullable().default(Value::Null)),
                ("grok", z::string().nullable().default(Value::Null)),
            ])
            .passthrough()
            .default(json!({ "claude": null, "codex": null, "grok": null })),
        ),
    ])
    .passthrough();
}

/// One managed agent account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountRecord {
    pub id: String,
    pub agent: AgentAccountAgent,
    pub label: String,
    pub email: Option<String>,
    pub plan: Option<String>,
    pub needs_reauth: bool,
    pub created_at: String,
    pub imported_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `AgentAccountsIndex["defaults"]`: the default account id per agent; `None`: the system login.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountDefaults {
    pub claude: Option<String>,
    pub codex: Option<String>,
    pub grok: Option<String>,
    /// The defaults of agents this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}
impl AgentAccountDefaults {
    /// `defaults[agent]`.
    pub fn get(&self, agent: AgentAccountAgent) -> Option<&str> {
        match agent {
            AgentAccountAgent::Claude => self.claude.as_deref(),
            AgentAccountAgent::Codex => self.codex.as_deref(),
            AgentAccountAgent::Grok => self.grok.as_deref(),
        }
    }
    /// `defaults[agent] = id`.
    pub fn set(&mut self, agent: AgentAccountAgent, id: Option<String>) {
        match agent {
            AgentAccountAgent::Claude => self.claude = id,
            AgentAccountAgent::Codex => self.codex = id,
            AgentAccountAgent::Grok => self.grok = id,
        }
    }
}

/// `agent-accounts.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAccountsIndex {
    pub accounts: Vec<AgentAccountRecord>,
    pub defaults: AgentAccountDefaults,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// `agent-accounts.json`, validated; a `ZodError` otherwise.
pub fn parse_agent_accounts(raw: &Value) -> rt::Result<AgentAccountsIndex> {
    AGENT_ACCOUNTS_SCHEMA.parse_as(raw)
}
/// No accounts, no defaults.
pub fn create_default_agent_accounts() -> AgentAccountsIndex {
    AgentAccountsIndex::default()
}
/// `daemon/agent-accounts.json`.
pub fn agent_accounts_file(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-accounts.json"])
}
/// `daemon/agent-accounts`: the managed accounts' homes.
pub fn agent_accounts_dir(base_dir: &str) -> String {
    join_path(&[&daemon_config_dir(base_dir), "agent-accounts"])
}

// accounts.json (connected git-hosting accounts; daemon-side).
//
// Each account owns a server-side ed25519 key (private key at `keyPath`, never returned by any API) and a git identity. A
// scoped provider token may be persisted too; it is stored at rest (0600) and NEVER returned by any API: clients only see
// `repoAccess`.

string_enum! {
    /// A git forge.
    #[derive(Default)]
    pub enum GitProviderId {
        #[default]
        Github = "github",
        BitbucketCloud = "bitbucket-cloud",
        BitbucketServer = "bitbucket-server",
    }
}

zod::schema! {
    pub static GIT_PROVIDER_ID_SCHEMA = z::enum_(["github", "bitbucket-cloud", "bitbucket-server"]);

    pub static ACCOUNT_SCHEMA = z::object([
        ("id", z::string()),
        ("label", z::string().min(1)),
        ("provider", GIT_PROVIDER_ID_SCHEMA.default("github")),
        ("login", z::string()),
        ("loginRef", z::string().optional()),
        ("email", z::string().optional()),
        ("baseUrl", z::string().optional()),
        ("caCertPath", z::string().optional()),
        ("sshHost", z::string().optional()),
        ("tokenExpiresAt", z::string().optional()),
        ("gitName", z::string()),
        ("gitEmail", z::string()),
        ("publicKey", z::string()),
        ("keyPath", z::string()),
        ("remoteKeyId", z::string().optional()),
        ("keyUploadPending", z::boolean().optional()),
        ("token", z::string().optional()),
        ("createdAt", z::string()),
    ]);

    pub static ACCOUNTS_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("accounts", z::array(z::preprocess(migrate_legacy_account, ACCOUNT_SCHEMA.clone())).default(json!([]))),
    ]);
}

/// Migrates pre-provider records: `githubLogin` → `login`, `githubKeyId` → `remoteKeyId` (as text).
fn migrate_legacy_account(value: Val) -> Val {
    let mut record = match value.as_ref() {
        Some(Value::Object(record)) => record.clone(),
        // `{ ...value }` of a list: its items under their indexes, so the fields are what is missing.
        Some(Value::Array(items)) => items.iter().enumerate().map(|(i, item)| (i.to_string(), item.clone())).collect(),
        _ => return value,
    };
    if let (Some(Value::String(login)), false) = (record.get("githubLogin").cloned(), record.get("login").is_some_and(Value::is_string)) {
        record.insert("login".into(), login.into());
    }
    json::delete(&mut record, "githubLogin");
    if let (Some(id @ Value::Number(_)), false) = (record.get("githubKeyId").cloned(), record.contains_key("remoteKeyId")) {
        record.insert("remoteKeyId".into(), json::string(&id).into());
    }
    json::delete(&mut record, "githubKeyId");
    record.into()
}

/// A connected git-hosting account.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct Account {
    pub id: String,
    /// User-facing label (e.g. "work", "personal").
    pub label: String,
    /// Which forge this account belongs to. Legacy records default to github.
    pub provider: GitProviderId,
    /// Provider login (GitHub login, Bitbucket nickname, DC username).
    pub login: String,
    /// Secondary id some APIs need: BB Cloud account UUID (braces included), DC user slug.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub login_ref: Option<String>,
    /// BB Cloud only: Atlassian account email (REST Basic auth username).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// bitbucket-server only: instance base URL including any context path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// bitbucket-server only: absolute path to a PEM CA bundle under keys/.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ca_cert_path: Option<String>,
    /// Resolved SSH endpoint, "host" or "host:port".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_host: Option<String>,
    /// ISO expiry of the stored token (Bitbucket tokens always expire; user-entered).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_expires_at: Option<String>,
    /// `git config user.name` for this account (editable in the UI).
    pub git_name: String,
    /// `git config user.email` for this account (editable in the UI).
    pub git_email: String,
    /// OpenSSH public key (safe to expose).
    pub public_key: String,
    /// Absolute path to the private key on the daemon host. NEVER exposed by any API.
    pub key_path: String,
    /// Id of the uploaded key on the provider (GitHub numeric id / BB key UUID), for later removal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_key_id: Option<String>,
    /// True while a DC instance rejected token key-upload and the user must paste the key manually.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_upload_pending: Option<bool>,
    /// Scoped provider token for REST (list/create repos). Persisted at rest (0600); NEVER exposed by any API: only
    /// `AccountSummary.repoAccess` reflects its presence. On a bound workspace it is also written to local 0600 files (a
    /// git-credentials store + gh hosts.yml).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub created_at: String,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(Account: [
    "id", "label", "provider", "login", "loginRef", "email", "baseUrl", "caCertPath", "sshHost", "tokenExpiresAt", "gitName", "gitEmail",
    "publicKey", "keyPath", "remoteKeyId", "keyUploadPending", "token", "createdAt",
]);

/// `accounts.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountsConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub accounts: Vec<Account>,
}

/// No accounts.
pub fn create_default_accounts_config() -> AccountsConfig {
    AccountsConfig { version: 1, accounts: vec![] }
}

/// `accounts.json`, validated (legacy records migrated); a `ZodError` otherwise.
pub fn parse_accounts_config(value: &Value) -> rt::Result<AccountsConfig> {
    ACCOUNTS_CONFIG_SCHEMA.parse_as(value)
}

/// Serialize for persistence. On `github` records, mirrors the legacy `githubLogin`/`githubKeyId` fields so the file stays
/// parseable by PRE-provider daemons: a deploy rollback must not wipe connected GitHub accounts. `githubKeyId` was a number, so
/// it is only mirrored when `remote_key_id` is numeric. `parse_accounts_config` strips the mirrors again. Bitbucket records
/// get none: an old daemon cannot represent them.
pub fn serialize_accounts_config(config: &AccountsConfig) -> Value {
    let accounts = config.accounts.iter().map(|account| {
        let mut record = json::to_value(account);
        if let (GitProviderId::Github, Some(fields)) = (account.provider, record.as_object_mut()) {
            fields.insert("githubLogin".into(), account.login.as_str().into());
            if let Some(key_id) = account.remote_key_id.as_deref().filter(|id| re!(r"^\d+$").test(id)) {
                fields.insert("githubKeyId".into(), json::number(num::number(key_id)));
            }
        }
        record
    });
    json!({ "version": config.version, "accounts": accounts.collect::<Vec<_>>() })
}

// workspaces.json (daemon-side per-workspace metadata; keyed by workspace NAME)
//
// A side-table over the filesystem listing of `workspacesDir`, which stays the source of truth for which workspaces exist.

zod::schema! {
    pub static WORKSPACE_META_SCHEMA = z::object([
        ("name", z::string().min(1)),
        ("gitAccountId", z::string().optional()),
        ("createdAt", z::string()),
        ("isArchived", z::boolean().default(false)),
        ("archivedProjects", z::array(z::string()).default(json!([]))),
    ]);

    pub static WORKSPACES_CONFIG_SCHEMA = z::object([
        ("version", z::literal(1).default(1)),
        ("workspaces", z::array(WORKSPACE_META_SCHEMA.clone()).default(json!([]))),
    ]);
}

/// Extra data of one workspace.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceMeta {
    /// Workspace directory name: the stable identifier (paths contain $vars).
    pub name: String,
    /// Git account this workspace is bound to; `None` = default identity.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_account_id: Option<String>,
    /// ISO timestamp the workspace was created through orquester.
    pub created_at: String,
    /// Hidden from the sidebar lists; purely cosmetic: nothing on disk changes.
    pub is_archived: bool,
    /// Project dir names under this workspace that are archived.
    pub archived_projects: Vec<String>,
}

/// `workspaces.json`.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacesConfig {
    /// Always 1.
    #[serde(with = "rt::serde_ext::int")]
    pub version: i64,
    pub workspaces: Vec<WorkspaceMeta>,
}

/// No workspace data.
pub fn create_default_workspaces_config() -> WorkspacesConfig {
    WorkspacesConfig { version: 1, workspaces: vec![] }
}

/// `workspaces.json`, validated; a `ZodError` otherwise.
pub fn parse_workspaces_config(value: &Value) -> rt::Result<WorkspacesConfig> {
    WORKSPACES_CONFIG_SCHEMA.parse_as(value)
}
