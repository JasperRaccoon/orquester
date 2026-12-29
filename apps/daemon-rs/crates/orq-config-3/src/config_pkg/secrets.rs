//! Port of packages/config/src/secrets.ts
//!
//! `secrets.json`: the Secrets management plugin's named secrets (global or per project), each with the commands the owner allowed to receive
//! it. Values are host-only: nothing here is sent to a client as is.
//!
//! A field a newer build added survives this build's rewrite; a record this build cannot read (a hand edit, a newer shape, a repeated id or a
//! second secret of one name in one scope) is kept VERBATIM in `rejected`; an allowed command it cannot read stays in its secret's
//! `allowed_rejected`. A bad outer shape is an error, so the daemon moves the file aside. Any change to an existing field's TYPE or MEANING
//! must bump the file `version`.
use orq_config_1::config_pkg::records::{other_version, read_records, with_unread, without_keys};
use rt::json::{self, Value};
use rt::{Error, Regex, re};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::sync::LazyLock;
use zod::{DatetimeOptions, Schema, z};

type Map = json::Map<String, Value>;

pub const SECRETS_STORE_VERSION: i64 = 1;

/// An environment variable name: what a command receives the value as.
pub static SECRET_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^[A-Z_][A-Z0-9_]{0,127}$").clone());
/// UTF-8 bytes of one value.
pub const SECRET_MAX_VALUE_BYTES: usize = 64 * 1024;
/// Every scope together.
pub const SECRETS_MAX: usize = 500;
/// Allowed commands per secret.
pub const SECRET_ALLOWED_COMMANDS_MAX: usize = 50;
/// Characters (UTF-16 units) of one allowed command (and of a command a run is asked for).
pub const SECRET_COMMAND_MAX_CHARS: usize = 8_000;

pub static SECRET_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^sec_[A-Za-z0-9_-]{8,64}$").clone());
pub static SECRET_ALLOWED_ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| re!(r"^cmd_[A-Za-z0-9_-]{8,64}$").clone());

fn iso_time() -> Schema {
    z::string().datetime_with(DatetimeOptions { offset: true, ..Default::default() })
}

zod::schema! {
    pub static STORED_SECRET_ALLOWED_COMMAND_SCHEMA = z::object([
        ("id", z::string().regex(&SECRET_ALLOWED_ID_PATTERN)),
        ("command", z::string().min(1).max(SECRET_COMMAND_MAX_CHARS)),
        ("machineId", z::string().min(1).max(200).nullable()),
        ("cwd", z::string().min(1).max(4096).nullable().optional()),
        ("envNames", z::array(z::string().min(1).max(128)).max(100).optional()),
        ("exact", z::boolean().optional()),
        ("projectPath", z::string().min(1).optional()),
        ("createdAt", iso_time()),
        ("source", z::string().max(32).optional()),
        ("lastUsedAt", iso_time().optional()),
    ])
    .passthrough();

    /// A secret with its `allowed` list still raw: `parse_secrets_file` reads each item.
    static STORED_SECRET_SHAPE = z::object([
        ("id", z::string().regex(&SECRET_ID_PATTERN)),
        ("name", z::string().regex(&SECRET_NAME_PATTERN)),
        ("projectPath", z::string().min(1).nullable()),
        ("repoKey", z::string().min(1).nullable().optional()),
        ("value", z::string()),
        ("createdAt", iso_time()),
        ("updatedAt", iso_time()),
        ("allowed", z::array(z::unknown()).default(json!([]))),
    ])
    .passthrough();
}

/// One command the owner allowed to receive the secret: run on `machine_id` (`None`: the Orquester host) with exactly this command line, or,
/// with `*` in it, any command the pattern matches (`secretCommandMatches`, `@orquester/api`).
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", remote = "Self")]
pub struct StoredSecretAllowedCommand {
    pub id: String,
    pub command: String,
    pub machine_id: Option<String>,
    /// The directory it runs in; null or absent = the target's default.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub cwd: Option<Option<String>>,
    /// Plain variables a run of it may set; absent = none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_names: Option<Vec<String>>,
    /// `command` and `cwd` are literal (remembered from a card).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact: Option<bool>,
    /// Only from this project folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    pub created_at: String,
    /// `card`: added by "Always allow" on an approval card; `user`: typed in the Secrets panel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    #[serde(skip)]
    pub key_order: rt::KeyOrder,
}
#[rustfmt::skip]
rt::keys_as_set!(StoredSecretAllowedCommand: [
    "id", "command", "machineId", "cwd", "envNames", "exact", "projectPath", "createdAt", "source", "lastUsedAt",
]);

/// One named secret.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSecret {
    pub id: String,
    pub name: String,
    /// `None` = global; else the project directory it was created in.
    pub project_path: Option<String>,
    /// Canonical Git origin identity: the secret also applies to other clones of that repo.
    #[serde(default, with = "rt::serde_ext::double_option", skip_serializing_if = "Option::is_none")]
    pub repo_key: Option<Option<String>>,
    pub value: String,
    pub created_at: String,
    pub updated_at: String,
    pub allowed: Vec<StoredSecretAllowedCommand>,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
    /// Allowed commands this build could not read: `serialize_secrets_file` writes them back verbatim among `allowed`.
    #[serde(skip)]
    pub allowed_rejected: Option<Vec<Value>>,
}

/// A read `secrets.json`. Not serialised as is: `serialize_secrets_file`.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SecretsFile {
    /// Always 1.
    pub version: i64,
    pub secrets: Vec<StoredSecret>,
    /// Records this build could not read, verbatim.
    pub rejected: Vec<Value>,
    /// Unknown top-level keys, verbatim.
    pub extra: Map,
}

/// No secrets.
pub fn create_default_secrets_file() -> SecretsFile {
    SecretsFile { version: 1, secrets: vec![], rejected: vec![], extra: Map::new() }
}

/// The key two secrets of one name may not share: their scope. (`repo_key` null and absent are the same: pass
/// `secret.repo_key.as_ref().and_then(|k| k.as_deref())`.)
pub fn secret_scope_key(project_path: Option<&str>, repo_key: Option<&str>) -> String {
    match (project_path, repo_key) {
        (None, _) => "global".to_owned(),
        (Some(_), Some(repo_key)) if !repo_key.is_empty() => format!("repo:{repo_key}"),
        (Some(project_path), _) => format!("path:{project_path}"),
    }
}

/// One secret, its `allowed` list read item by item; `None` when the record does not read.
fn read_secret(entry: &Value) -> Option<StoredSecret> {
    let mut shape = STORED_SECRET_SHAPE.safe_parse(entry).ok()?;
    let items = shape.as_object_mut()?.insert("allowed".into(), json!([]));
    let mut secret: StoredSecret = json::from_value(shape).ok()?;
    let mut ids = HashSet::new();
    let (allowed, unread) =
        read_records(items.as_ref(), &STORED_SECRET_ALLOWED_COMMAND_SCHEMA, |command: &StoredSecretAllowedCommand| ids.insert(command.id.clone()));
    // A record that itself has an `allowedRejected` list: it is this list, unless there is one of this read.
    let stored = json::delete(&mut secret.extra, "allowedRejected");
    secret.allowed = allowed;
    secret.allowed_rejected = if unread.is_empty() { stored.and_then(|list| list.as_array().cloned()) } else { Some(unread) };
    Some(secret)
}

/// An error on a foreign version or shape (the daemon moves the file aside); tolerant per record.
pub fn parse_secrets_file(raw: &Value) -> rt::Result<SecretsFile> {
    let refused = || Error::new("Not a version-1 secrets file");
    let record = raw.as_object().ok_or_else(refused)?;
    if other_version(record, SECRETS_STORE_VERSION).is_some() || record.get("secrets").is_some_and(|secrets| !secrets.is_array()) {
        return Err(refused());
    }
    let mut ids = HashSet::new();
    let mut scoped = HashSet::new();
    let mut secrets = vec![];
    let mut rejected = vec![];
    for entry in json::get_array(raw, &["secrets"]).into_iter().flatten() {
        let Some(secret) = read_secret(entry).filter(|secret| !ids.contains(&secret.id)) else {
            rejected.push(entry.clone());
            continue;
        };
        let scope = secret_scope_key(secret.project_path.as_deref(), secret.repo_key.as_ref().and_then(|key| key.as_deref()));
        if !scoped.insert(format!("{}\0{scope}", secret.name)) {
            rejected.push(entry.clone());
            continue;
        }
        ids.insert(secret.id.clone());
        secrets.push(secret);
    }
    Ok(SecretsFile { version: 1, secrets, rejected, extra: without_keys(record, &["version", "secrets"]) })
}

/// The file as written: the accepted records, then what this build could not read, verbatim.
pub fn serialize_secrets_file(file: &SecretsFile) -> Map {
    let secret = |secret: &StoredSecret| {
        let mut out = json::to_value(secret);
        out["allowed"] = with_unread(&secret.allowed, secret.allowed_rejected.as_deref().unwrap_or_default());
        out
    };
    let secrets: Vec<Value> = file.secrets.iter().map(secret).chain(file.rejected.iter().cloned()).collect();
    let mut out = file.extra.clone();
    out.insert("version".into(), 1.into());
    out.insert("secrets".into(), secrets.into());
    out
}

#[cfg(test)]
#[path = "secrets_test.rs"]
mod secrets_test;
