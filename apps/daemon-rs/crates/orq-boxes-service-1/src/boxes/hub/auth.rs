//! Port of apps/daemon/src/boxes/hub/auth.ts
//!
//! Box secrets the hub mints and checks (spec §5 "Authentication"). Bootstrap tokens and box credentials are both
//! `<boxId>.<32 random bytes, base64url>`: the prefix names the record to check, so a bearer token alone authenticates the agent-binary
//! route. Only SHA-256 hex digests are stored (`StoredBox.bootstrap_token_hash`, `StoredBox.credential_hash`), and they are compared in
//! constant time.
use rt::crypto;
use serde_json::Value;

const SECRET_BYTES: usize = 32;

/// The SHA-256 hex digest stored for a secret.
pub fn hash_secret(secret: &str) -> String {
    crypto::sha256_hex(secret)
}

/// A new secret of the box.
pub fn mint_box_secret(box_id: &str) -> String {
    format!("{box_id}.{}", rt::base64::encode_url(crypto::random_bytes(SECRET_BYTES)))
}

/// The box id a minted secret names; `None` when it is not one.
pub fn box_id_of_secret(secret: &str) -> Option<String> {
    if rt::str16::len(secret) > 512 {
        return None;
    }
    let (box_id, random) = secret.rsplit_once('.')?;
    if !rt::re!(r"^[A-Za-z0-9_-]{43}$").test(random) || !rt::re!(r"^[A-Za-z0-9_-]{1,128}$").test(box_id) {
        return None;
    }
    Some(box_id.to_owned())
}

/// Constant-time check of `secret` against a stored SHA-256 hex digest.
pub fn secret_matches(secret: &str, stored_hash: Option<&str>) -> bool {
    let Some(stored_hash) = stored_hash.filter(|hash| rt::re!(r"^[0-9a-f]{64}$").test(hash)) else { return false };
    // Both are lower-case hex of 32 bytes: comparing the digits compares the bytes.
    crypto::timing_safe_equal(hash_secret(secret).as_bytes(), stored_hash.as_bytes()).unwrap_or(false)
}

/// The `aud` claim of a JWT, read WITHOUT verifying it: only to pick which of the daemon's audiences to verify against. `None` when
/// unreadable.
pub fn unverified_jwt_audience(jwt: &str) -> Option<Vec<String>> {
    let parts: Vec<&str> = jwt.split('.').collect();
    let &[_, payload, _] = parts.as_slice() else { return None };
    if !rt::re!(r"^[A-Za-z0-9_-]+$").test(payload) {
        return None;
    }
    let payload = rt::json::parse(&String::from_utf8_lossy(&rt::base64::decode(payload))).ok()?;
    match payload.get("aud")? {
        Value::String(audience) => Some(vec![audience.clone()]),
        Value::Array(audiences) => audiences.iter().map(|audience| audience.as_str().map(str::to_owned)).collect(),
        _ => None,
    }
}
