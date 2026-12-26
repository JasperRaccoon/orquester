//! Port of apps/daemon/src/agent-profile/infra/secret-digest.ts
//!
//! Keyed digests stand in for secret values in revisions: an edit of a value still moves the revision, but a revision (sent to clients)
//! cannot be brute-forced back into a short secret. The key lives for the process, so revisions of items with secrets move once across a
//! daemon restart.
use rt::crypto::{hmac_sha256, random_bytes};
use rt::json::{self, Map, Value};

/// Maps whose every VALUE is secret (an MCP server's env and headers, per agent's spelling).
const SECRET_MAPS: &[&str] = &["env", "environment", "headers", "http_headers"];

/// Single fields whose value is secret wherever they appear.
fn is_secret_field(key: &str) -> bool {
    rt::re!(r"^(client_?secret|bearer_?token|token|password|api_?key|secret)$", "i").test(key)
}

/// One random key; digests of two digesters do not compare.
pub struct SecretDigester {
    key: Vec<u8>,
}
impl Default for SecretDigester {
    fn default() -> Self {
        Self::new()
    }
}
impl SecretDigester {
    pub fn new() -> Self {
        Self { key: random_bytes(32) }
    }

    /// The first 16 hex characters of the value's keyed sha256.
    pub fn digest(&self, value: &str) -> String {
        let mut hex = hmac_sha256(&self.key).update(value).digest_hex();
        hex.truncate(16);
        hex
    }

    /// Every value of `map`, as `String(value)`, replaced by its digest.
    fn digest_values(&self, map: &Map<String, Value>) -> Value {
        Value::Object(map.iter().map(|(key, value)| (key.clone(), Value::String(self.digest(&json::string(value))))).collect())
    }

    /// The definition with its top-level `env`/`headers` values replaced by digests.
    pub fn masked(&self, def: &Map<String, Value>) -> Map<String, Value> {
        let mut out = def.clone();
        for field in ["env", "headers"] {
            if let Some(Value::Object(map)) = def.get(field) {
                out.insert(field.to_owned(), self.digest_values(map));
            }
        }
        out
    }

    /// A deep copy with every secret replaced by its digest: the values of any `env` / `environment` / `headers` / `http_headers` map at
    /// any depth, and any `clientSecret` / `bearer_token` / `token` / `password` / `apiKey` / `secret` field. For hashing into a
    /// revision, never for display.
    pub fn deep_masked(&self, value: &Value) -> Value {
        let record = match value {
            Value::Array(entries) => return Value::Array(entries.iter().map(|entry| self.deep_masked(entry)).collect()),
            Value::Object(record) => record,
            scalar => return scalar.clone(),
        };
        let masked = |key: &str, entry: &Value| match entry {
            Value::Object(map) if SECRET_MAPS.contains(&key) => self.digest_values(map),
            Value::String(text) if is_secret_field(key) => Value::String(self.digest(text)),
            other => self.deep_masked(other),
        };
        Value::Object(record.iter().map(|(key, entry)| (key.clone(), masked(key, entry))).collect())
    }
}

#[cfg(test)]
#[path = "secret_digest_test.rs"]
mod secret_digest_test;
