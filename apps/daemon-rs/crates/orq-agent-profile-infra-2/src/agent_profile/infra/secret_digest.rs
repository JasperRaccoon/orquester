//! Port of apps/daemon/src/agent-profile/infra/secret-digest.ts
//!
//! Keyed digests stand in for secret values in revisions: an edit of a value still moves the revision, but a revision (sent to clients)
//! cannot be brute-forced back into a short secret. The key lives for the process, so revisions of items with secrets move once across a
//! daemon restart.
use rt::crypto::random_bytes;
use rt::json::{Map, Value};

/// Maps whose every VALUE is secret (an MCP server's env and headers, per agent's spelling).
const SECRET_MAPS: &[&str] = &["env", "environment", "headers", "http_headers"];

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
        todo!()
    }

    /// The definition with its top-level `env`/`headers` values replaced by digests.
    pub fn masked(&self, def: &Map<String, Value>) -> Map<String, Value> {
        todo!()
    }

    /// A deep copy with every secret replaced by its digest: the values of any `env` / `environment` / `headers` / `http_headers` map at
    /// any depth, and any `clientSecret` / `bearer_token` / `token` / `password` / `apiKey` / `secret` field. For hashing into a
    /// revision, never for display.
    pub fn deep_masked(&self, value: &Value) -> Value {
        todo!()
    }
}
