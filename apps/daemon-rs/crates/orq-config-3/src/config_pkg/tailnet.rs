//! Port of packages/config/src/tailnet.ts
//!
//! `tailnet.json`: what Orquester itself set up with `tailscale serve` on the daemon host. The daemon removes or repairs only routes recorded
//! here, so this is its proof of ownership. Ports, targets and ids only: nothing here is secret. A record this version cannot read is kept as
//! it was on rewrite, and unknown keys survive.
use orq_config_1::config_pkg::records::{other_version, without_keys};
use indexmap::IndexMap;
use rt::Error;
use rt::json::{self, Value};
use serde::{Deserialize, Serialize};
use zod::{Schema, z};

type Map = json::Map<String, Value>;

pub const TAILNET_STORE_VERSION: i64 = 1;

fn port() -> Schema {
    z::number().int().min(1).max(65535)
}

zod::schema! {
    pub static STORED_TAILNET_HTTPS_SCHEMA = z::object([
        ("enabled", z::boolean()),
        ("port", port()),
        ("target", z::string().min(1).nullable().default(Value::Null)),
        ("updatedAt", z::string()),
    ])
    .passthrough();

    pub static STORED_TAILNET_PREVIEW_SCHEMA = z::object([
        ("port", port()),
        ("target", z::string().min(1)),
        ("threadId", z::string().min(1).nullable().default(Value::Null)),
        ("otherThreadIds", z::array(z::string().min(1)).optional()),
        ("ending", z::boolean().optional()),
        ("projectPort", port().optional()),
        ("url", z::string().min(1).optional()),
        ("createdAt", z::string()),
    ])
    .passthrough();
}

/// The daemon's own HTTPS route.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTailnetHttps {
    /// The owner wants the daemon served on the tailnet: the 30 s check repairs it.
    pub enabled: bool,
    /// The tailnet HTTPS port.
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// The proxy target Orquester created the route with; `None` when it adopted no route yet.
    pub target: Option<String>,
    pub updated_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// One shared dev-server port.
#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredTailnetPreview {
    /// The host port shared; the tailnet HTTPS port is the same number.
    #[serde(with = "rt::serde_ext::int")]
    pub port: i64,
    /// The proxy target the route was created with (`http://127.0.0.1:<port>` or `http://[::1]:<port>`).
    pub target: String,
    /// The chat that shared it (its close ends its share); `None` when shared from the UI.
    pub thread_id: Option<String>,
    /// Chats that shared the same port after `thread_id`: the share goes with the last of them all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_thread_ids: Vec<String>,
    /// Nobody shares it any more, but its route could not be removed yet: the next check that can removes it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ending: bool,
    /// For a box project: the port in the box the agent named (forwarded to `port` on the host).
    #[serde(default, with = "rt::serde_ext::int_opt", skip_serializing_if = "Option::is_none")]
    pub project_port: Option<i64>,
    /// `https://<host>.ts.net:<port>` as it was shared (listed while Tailscale is down).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub created_at: String,
    /// Keys this build does not know, kept on a rewrite.
    #[serde(flatten)]
    pub extra: Map,
}

/// A read `tailnet.json`. Not serialised as is: `serialize_tailnet_file`.
#[derive(Clone, Debug, PartialEq)]
pub struct TailnetFile {
    /// Always `TAILNET_STORE_VERSION`.
    pub version: i64,
    pub https: Option<StoredTailnetHttps>,
    /// Keyed by the port as text. A JS object lists such keys in ascending order, whatever the insertion order.
    pub previews: IndexMap<String, StoredTailnetPreview>,
    /// An `https` record this version cannot read, kept as it was.
    pub rejected_https: Option<Value>,
    /// Preview records this version cannot read, kept as they were.
    pub rejected: Map,
    /// Unknown top-level keys, kept on rewrite.
    pub extra: Map,
}

/// No routes.
pub fn create_default_tailnet_file() -> TailnetFile {
    TailnetFile { version: TAILNET_STORE_VERSION, https: None, previews: IndexMap::new(), rejected_https: None, rejected: Map::new(), extra: Map::new() }
}

/// Parse `tailnet.json`; an error only when the file is not a version-1 tailnet file at all.
pub fn parse_tailnet_file(raw: &Value) -> rt::Result<TailnetFile> {
    let Some(record) = raw.as_object() else {
        return Err(Error::new("Not a tailnet file (the file is not a JSON object)"));
    };
    if let Some(version) = other_version(record, TAILNET_STORE_VERSION) {
        return Err(Error::new(format!("Not a version-{TAILNET_STORE_VERSION} tailnet file (version {version})")));
    }
    let previews = record.get("previews");
    if previews.is_some_and(|previews| !previews.is_object()) {
        return Err(Error::new("Not a tailnet file (previews: expected an object)"));
    }
    let mut file = create_default_tailnet_file();
    if let Some(https) = record.get("https").filter(|https| !https.is_null()) {
        match STORED_TAILNET_HTTPS_SCHEMA.safe_parse_as(https) {
            Ok(https) => file.https = Some(https),
            Err(_) => file.rejected_https = Some(https.clone()),
        }
    }
    // `__proto__` never becomes an own key of the plain object TS fills.
    for (key, entry) in previews.and_then(Value::as_object).into_iter().flatten().filter(|(key, _)| *key != "__proto__") {
        match STORED_TAILNET_PREVIEW_SCHEMA.safe_parse_as::<StoredTailnetPreview>(entry) {
            Ok(preview) if preview.port.to_string() == *key => {
                file.previews.insert(key.clone(), preview);
            }
            _ => {
                file.rejected.insert(key.clone(), entry.clone());
            }
        }
    }
    file.extra = without_keys(record, &["version", "https", "previews"]);
    Ok(file)
}

/// The on-disk JSON. A preview this version wrote replaces an unreadable one under the same port.
pub fn serialize_tailnet_file(file: &TailnetFile) -> Map {
    let https = file.https.as_ref().map(json::to_value).or_else(|| file.rejected_https.clone()).unwrap_or(Value::Null);
    let mut previews = file.rejected.clone();
    previews.extend(file.previews.iter().map(|(port, preview)| (port.clone(), json::to_value(preview))));
    json::order_keys(&mut previews);
    let mut out = file.extra.clone();
    out.insert("version".into(), TAILNET_STORE_VERSION.into());
    out.insert("https".into(), https);
    out.insert("previews".into(), previews.into());
    out
}

#[cfg(test)]
#[path = "tailnet_test.rs"]
mod tailnet_test;
