//! Port of apps/daemon/src/boxes/hub/auth.ts
//!
//! Box secrets the hub mints and checks (spec §5 "Authentication"). Bootstrap tokens and box credentials are both
//! `<boxId>.<32 random bytes, base64url>`: the prefix names the record to check, so a bearer token alone authenticates the agent-binary
//! route. Only SHA-256 hex digests are stored (`StoredBox.bootstrap_token_hash`, `StoredBox.credential_hash`), and they are compared in
//! constant time.
use rt::crypto;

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
    todo!()
}

/// Constant-time check of `secret` against a stored SHA-256 hex digest.
pub fn secret_matches(secret: &str, stored_hash: Option<&str>) -> bool {
    todo!()
}

/// The `aud` claim of a JWT, read WITHOUT verifying it: only to pick which of the daemon's audiences to verify against. `None` when
/// unreadable.
pub fn unverified_jwt_audience(jwt: &str) -> Option<Vec<String>> {
    todo!()
}
